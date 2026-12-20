// SPDX-License-Identifier: GPL-3.0-only
//! Loopback-only HTTP/1.1 MCP bridge (`127.0.0.1:<port>/mcp`) hosted inside the running
//! AradForge GUI, plus pure-std HTTP client and discovery helpers for `arad-forge mcp`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::core::text::{JsonValue, app_config_dir, parse_json, to_json_compact, to_json_pretty};

pub const DEFAULT_MCP_PORT: u16 = 19527;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// A single JSON-RPC request forwarded from the loopback HTTP thread to the UI/session owner.
pub struct BridgeRequest {
    pub payload: JsonValue,
    pub reply_tx: SyncSender<Option<JsonValue>>,
}

/// Background loopback HTTP server bridging MCP clients into a live `AradForgeApp` session.
pub struct McpBridgeServer {
    port: u16,
    write_discovery: bool,
    shutdown: Arc<AtomicBool>,
    rx: Receiver<BridgeRequest>,
    handle: Option<JoinHandle<()>>,
}

impl McpBridgeServer {
    /// Starts a loopback-only HTTP MCP bridge on `preferred_port` (falling back across a small
    /// nearby range or an ephemeral OS port if `preferred_port == 0` or busy).
    pub fn start(
        preferred_port: u16,
        write_discovery: bool,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        let listener = bind_loopback_port(preferred_port)?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("无法获取 MCP 监听地址: {e}"))?
            .port();

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let (tx, rx) = mpsc::channel::<BridgeRequest>();

        if write_discovery {
            write_discovery_file(port);
        }

        let handle = thread::Builder::new()
            .name(format!("arad-forge-mcp-{port}"))
            .spawn(move || {
                for incoming in listener.incoming() {
                    if shutdown_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let tx_c = tx.clone();
                    let wake_c = Arc::clone(&wake);
                    let _ = thread::Builder::new()
                        .name("arad-forge-mcp-conn".into())
                        .spawn(move || handle_http_connection(stream, port, tx_c, wake_c));
                }
            })
            .map_err(|e| format!("无法启动 MCP 监听线程: {e}"))?;

        Ok(Self {
            port,
            write_discovery,
            shutdown,
            rx,
            handle: Some(handle),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn try_recv(&self) -> Option<BridgeRequest> {
        self.rx.try_recv().ok()
    }

    pub fn stop(&mut self) {
        if self.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }
        // Unblock `listener.incoming()` immediately via a brief loopback connection.
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if self.write_discovery {
            remove_discovery_file_if_owned(self.port);
        }
    }
}

impl Drop for McpBridgeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bind_loopback_port(preferred: u16) -> Result<TcpListener, String> {
    if preferred == 0 {
        return TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("无法绑定本地回环端口: {e}"));
    }
    let end = preferred.saturating_add(12);
    for port in preferred..=end {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            return Ok(listener);
        }
    }
    TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("无法绑定 MCP 本地端口: {e}"))
}

fn handle_http_connection(
    mut stream: TcpStream,
    port: u16,
    tx: mpsc::Sender<BridgeRequest>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req = match read_http_request(&mut stream) {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err((status, msg)) => {
            let _ =
                write_http_response(&mut stream, status, "text/plain; charset=utf-8", &msg, &[]);
            return;
        }
    };

    // Security: block browser cross-origin / DNS-rebinding calls to localhost.
    if req.has_origin {
        let _ = write_http_response(
            &mut stream,
            "403 Forbidden",
            "application/json",
            r#"{"error":"Browser Origin header is forbidden on local MCP bridge"}"#,
            &[],
        );
        return;
    }
    if let Some(ref host) = req.host
        && !is_loopback_host(host)
    {
        let _ = write_http_response(
            &mut stream,
            "403 Forbidden",
            "application/json",
            r#"{"error":"Non-loopback Host header rejected"}"#,
            &[],
        );
        return;
    }

    let path = req.path.split('?').next().unwrap_or(&req.path);
    match (req.method.as_str(), path) {
        ("GET", "/health") => {
            let body = format!(
                r#"{{"status":"ok","app":"arad-forge","port":{port},"protocol":"mcp-http"}}"#
            );
            let _ = write_http_response(&mut stream, "200 OK", "application/json", &body, &[]);
        }
        ("GET", "/mcp") => {
            let _ = write_http_response(
                &mut stream,
                "405 Method Not Allowed",
                "text/plain; charset=utf-8",
                "Use POST /mcp for JSON-RPC 2.0 requests",
                &[("Allow", "POST, DELETE, OPTIONS")],
            );
        }
        ("DELETE" | "OPTIONS", "/mcp") => {
            let _ = write_http_response(
                &mut stream,
                "204 No Content",
                "text/plain; charset=utf-8",
                "",
                &[("Allow", "POST, DELETE, OPTIONS")],
            );
        }
        ("POST", "/mcp") => {
            let body_str = match std::str::from_utf8(&req.body) {
                Ok(s) => s,
                Err(_) => {
                    let _ = write_http_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Invalid UTF-8 body"}}"#,
                        &[],
                    );
                    return;
                }
            };
            let json = match parse_json(body_str) {
                Ok(v) => v,
                Err(err) => {
                    let err_obj = JsonValue::obj(vec![
                        ("jsonrpc", JsonValue::String("2.0".into())),
                        ("id", JsonValue::Null),
                        (
                            "error",
                            JsonValue::obj(vec![
                                ("code", JsonValue::Number(-32700.0)),
                                ("message", JsonValue::String(err)),
                            ]),
                        ),
                    ]);
                    let _ = write_http_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        &to_json_compact(&err_obj),
                        &[],
                    );
                    return;
                }
            };

            // Single JSON-RPC notifications (object with no `id`) receive `202 Accepted`
            // per MCP Streamable HTTP; JSON-RPC batch arrays `[...]` are forwarded as-is.
            if !matches!(json, JsonValue::Array(_)) && json.get("id").is_none() {
                let _ =
                    write_http_response(&mut stream, "202 Accepted", "application/json", "", &[]);
                return;
            }

            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx
                .send(BridgeRequest {
                    payload: json,
                    reply_tx,
                })
                .is_err()
            {
                let _ = write_http_response(
                    &mut stream,
                    "503 Service Unavailable",
                    "application/json",
                    r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"AradForge UI bridge closed"}}"#,
                    &[],
                );
                return;
            }
            (wake)();

            match reply_rx.recv_timeout(Duration::from_secs(15)) {
                Ok(Some(resp)) => {
                    let _ = write_http_response(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        &to_json_compact(&resp),
                        &[],
                    );
                }
                Ok(None) => {
                    let _ = write_http_response(
                        &mut stream,
                        "202 Accepted",
                        "application/json",
                        "",
                        &[],
                    );
                }
                Err(_) => {
                    let _ = write_http_response(
                        &mut stream,
                        "504 Gateway Timeout",
                        "application/json",
                        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"AradForge UI did not respond in time (request may still be applied; check pvf_workspace_status before retrying)"}}"#,
                        &[],
                    );
                }
            }
        }
        _ => {
            let _ = write_http_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                "Not Found",
                &[],
            );
        }
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    host: Option<String>,
    has_origin: bool,
    body: Vec<u8>,
}

fn read_http_request(
    stream: &mut TcpStream,
) -> Result<Option<ParsedHttpRequest>, (&'static str, String)> {
    let mut reader = BufReader::new(stream);
    let mut content_length = 0usize;
    let mut is_chunked = false;
    let mut host = None;
    let mut has_origin = false;
    let method;
    let path;
    {
        let mut head = (&mut reader).take(MAX_HEADER_BYTES as u64);
        let mut request_line = String::new();
        let n = head
            .read_line(&mut request_line)
            .map_err(|_| ("400 Bad Request", "Failed to read request line".to_owned()))?;
        if n == 0 {
            return Ok(None);
        }
        if !request_line.ends_with('\n') && head.limit() == 0 {
            return Err((
                "431 Request Header Fields Too Large",
                "Headers too large".into(),
            ));
        }
        let mut parts = request_line.split_whitespace();
        method = parts
            .next()
            .ok_or(("400 Bad Request", "Missing HTTP method".to_owned()))?
            .to_owned();
        path = parts
            .next()
            .ok_or(("400 Bad Request", "Missing HTTP path".to_owned()))?
            .to_owned();

        loop {
            let mut line = String::new();
            let read_n = head
                .read_line(&mut line)
                .map_err(|_| ("400 Bad Request", "Failed to read header".to_owned()))?;
            if read_n == 0 {
                if head.limit() == 0 {
                    return Err((
                        "431 Request Header Fields Too Large",
                        "Headers too large".into(),
                    ));
                }
                break;
            }
            if !line.ends_with('\n') && head.limit() == 0 {
                return Err((
                    "431 Request Header Fields Too Large",
                    "Headers too large".into(),
                ));
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                match key.as_str() {
                    "content-length" => {
                        content_length = val.parse::<usize>().map_err(|_| {
                            ("400 Bad Request", "Invalid Content-Length".to_owned())
                        })?;
                    }
                    "transfer-encoding" => {
                        if val.to_ascii_lowercase().contains("chunked") {
                            is_chunked = true;
                        }
                    }
                    "host" => host = Some(val.to_owned()),
                    "origin" => has_origin = true,
                    _ => {}
                }
            }
        }
    }

    let body = if is_chunked {
        read_chunked_body(&mut reader)?
    } else {
        if content_length > MAX_BODY_BYTES {
            return Err(("413 Payload Too Large", "Request body too large".into()));
        }
        let mut buf = vec![0u8; content_length];
        if content_length > 0 {
            reader
                .read_exact(&mut buf)
                .map_err(|_| ("400 Bad Request", "Incomplete request body".to_owned()))?;
        }
        buf
    };

    Ok(Some(ParsedHttpRequest {
        method,
        path,
        host,
        has_origin,
        body,
    }))
}

fn read_chunked_body(reader: &mut impl BufRead) -> Result<Vec<u8>, (&'static str, String)> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        {
            let mut limited = (&mut *reader).take(1024);
            let n = limited
                .read_line(&mut size_line)
                .map_err(|_| ("400 Bad Request", "Failed to read chunk size".to_owned()))?;
            if n == 0 {
                return Err((
                    "400 Bad Request",
                    "Unexpected EOF in chunked body".to_owned(),
                ));
            }
            if !size_line.ends_with('\n') && limited.limit() == 0 {
                return Err(("400 Bad Request", "Chunk size line too long".to_owned()));
            }
        }
        let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| ("400 Bad Request", "Invalid chunk size".to_owned()))?;
        if chunk_len == 0 {
            // Drain optional trailer headers until empty line.
            loop {
                let mut trailer = String::new();
                let tn = reader
                    .read_line(&mut trailer)
                    .map_err(|_| ("400 Bad Request", "Failed to read chunk trailer".to_owned()))?;
                if tn == 0 || trailer.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        if body.len().saturating_add(chunk_len) > MAX_BODY_BYTES {
            return Err(("413 Payload Too Large", "Request body too large".into()));
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut body[start..])
            .map_err(|_| ("400 Bad Request", "Incomplete chunk payload".to_owned()))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|_| ("400 Bad Request", "Missing chunk CRLF".to_owned()))?;
    }
    Ok(body)
}

fn is_loopback_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    let bare = lower.split(':').next().unwrap_or(&lower);
    matches!(bare, "127.0.0.1" | "localhost")
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let bytes = body.as_bytes();
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        bytes.len()
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut packet = Vec::with_capacity(head.len() + bytes.len());
    packet.extend_from_slice(head.as_bytes());
    packet.extend_from_slice(bytes);
    stream.write_all(&packet)?;
    stream.flush()
}

/// Sends a JSON-RPC 2.0 request over HTTP/1.1 to `http://127.0.0.1:<port>/mcp`.
pub fn forward_jsonrpc_http(port: u16, req: &JsonValue) -> Result<Option<JsonValue>, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
        .map_err(|e| format!("无法连接本地 AradForge MCP 服务 (127.0.0.1:{port}): {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let body = to_json_compact(req);
    let http = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(http.as_bytes())
        .map_err(|e| format!("写入 MCP 请求失败: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("刷新 MCP 请求失败: {e}"))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("读取 MCP 响应失败: {e}"))?;
    let text = String::from_utf8(raw).map_err(|_| "MCP HTTP 响应非 UTF-8".to_owned())?;
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "MCP HTTP 响应缺少头部边界".to_owned())?;
    let status_line = head.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);
    if status_code == 202 || resp_body.trim().is_empty() {
        return Ok(None);
    }
    if !(200..300).contains(&status_code) {
        return Err(format!(
            "MCP HTTP 返回状态 {status_code}: {}",
            resp_body.trim()
        ));
    }
    let val = parse_json(resp_body)?;
    Ok(Some(val))
}

/// Discovers the port of a currently running AradForge GUI bridge via `%APPDATA%\arad-forge\mcp-bridge.json`
/// or a quick health check on `DEFAULT_MCP_PORT`.
pub fn discover_running_bridge_port() -> Option<u16> {
    if let Some(path) = discovery_file_path()
        && let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(val) = parse_json(&text)
        && let Some(port) = val.get("port").and_then(JsonValue::as_usize)
        && (1..=65535).contains(&port)
        && probe_health(port as u16)
    {
        return Some(port as u16);
    }
    if probe_health(DEFAULT_MCP_PORT) {
        return Some(DEFAULT_MCP_PORT);
    }
    None
}

fn probe_health(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
    let req =
        format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::with_capacity(256);
    if (&mut stream).take(1024).read_to_end(&mut buf).is_err() || buf.is_empty() {
        return false;
    }
    let s = String::from_utf8_lossy(&buf);
    s.contains("200 OK") && s.contains("arad-forge")
}

fn discovery_file_path() -> Option<PathBuf> {
    app_config_dir().map(|d| d.join("mcp-bridge.json"))
}

fn write_discovery_file(port: u16) {
    let Some(path) = discovery_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let obj = JsonValue::obj(vec![
        ("pid", JsonValue::Number(f64::from(std::process::id()))),
        ("port", JsonValue::Number(f64::from(port))),
        (
            "url",
            JsonValue::String(format!("http://127.0.0.1:{port}/mcp")),
        ),
    ]);
    let _ = std::fs::write(path, to_json_pretty(&obj));
}

fn remove_discovery_file_if_owned(port: u16) {
    let Some(path) = discovery_file_path() else {
        return;
    };
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(val) = parse_json(&text)
        && val.get("pid").and_then(JsonValue::as_usize) == Some(std::process::id() as usize)
        && val.get("port").and_then(JsonValue::as_usize) == Some(usize::from(port))
    {
        let _ = std::fs::remove_file(path);
    }
}
