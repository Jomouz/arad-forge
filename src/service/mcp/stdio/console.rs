// SPDX-License-Identifier: GPL-3.0-only
//! CLI instructions and human-only status, kept separate from the JSON-RPC writer.

use std::io::{self, IsTerminal};
use std::time::Duration;

use crate::core::text::{JsonValue, parse_json};
use crate::service::WorkspaceSession;
use crate::service::cli_progress::{
    EOF_KEYS, PROGRESS_HELP, Progress, QUIET_HELP, powershell_command,
};
use crate::service::mcp::{Exchange, discover_running_bridge_port};
use crate::service::session::WorkspaceHost;

const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
pub(super) const STATUS: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"pvf_workspace_status","arguments":{}}}"#;

pub(super) fn help(expanded: bool) {
    if !expanded {
        println!(
            r#"用法: arad-forge mcp [--port N | --pvf Script.pvf] [--enc 编码] [--agent 名称]
  [--image-packs 目录] [--output-dir 目录] [--progress | --quiet]
每行 JSON-RPC：{PING}
默认代理桌面，--pvf 独立。EOF 或 Ctrl+C 退出。"#
        );
        return;
    }
    let exe = powershell_command();
    println!(
        r#"用法: arad-forge mcp [--port <端口> | --pvf <封包路径>] [选项]
启动 Stdio MCP 服务，等待客户端从标准输入发来 JSON-RPC，每行一条。
这不是命令行提示符。只想查看封包？请用 arad-forge status Script.pvf。

选择工作方式
  arad-forge mcp                      自动发现本机桌面端，操作其当前工作区
  arad-forge mcp --port 19527         转发到指定的本机桥接端口，不新开监听端口
  arad-forge mcp --pvf Script.pvf     独立打开封包，无需桌面端；修改默认只在内存中
  arad-forge mcp --pvf Script.pvf --image-packs ./ImagePacks2 --output-dir ./out

接入客户端
  将可执行文件设为客户端的 command，参数单独填入 args，例如 ["mcp","--pvf","Script.pvf"]。
  客户端启动服务后，先查 pvf_workspace_status，再用 pvf_search、pvf_read_file。
  未发现桌面端时仍能响应 ping 和 tools/list；要操作封包请先在桌面打开，或用 --pvf。

手动测试（在程序目录打开 PowerShell，收到一条响应后自动退出）
  '{PING}' | {exe} mcp
  返回 id=1、result={{}} 表示通信正常，不代表已打开封包。
  直接运行 mcp 会持续等待；可粘贴上面的 JSON 并回车。{EOF_KEYS}退出，Ctrl+C 可中断。
  手动输入 ping 测试通信，status 看工作区摘要，help 看请求示例，exit 退出。
  这些快捷词只在交互终端有效。管道和 --quiet 模式只接受 JSON-RPC。

选项
  --port <端口>         指定 127.0.0.1 上的桌面桥接，与 --pvf 互斥
  --pvf <封包路径>      独立模式，退出不会自动保存
  --enc <编码>          独立打开时使用 auto（默认）、TW、CN、KR、JP、UTF8 或 Unicode
  --image-packs <目录>  独立模式：挂载已有贴图库
  --output-dir <目录>   独立模式：允许对可编辑封包调用 pvf_save_as，在已有目录另存新文件
  --agent <名称>        标记本次会话的客户端名称
  {PROGRESS_HELP}
  {QUIET_HELP}
  -h, --help
标准输出只传协议响应；终端状态走标准错误，客户端通过管道运行时默认不显示。"#
    );
}

pub(super) fn proxy(progress: &Progress, port: Option<u16>) {
    if !progress.enabled() {
        return;
    }
    if let Some(port) = port {
        progress.note(format_args!(
            "代理模式 · 目标 127.0.0.1:{port}，收到请求后连接"
        ));
    } else if io::stdin().is_terminal() {
        // A status snapshot, not a binding: discover again on the first real request.
        progress.phase("代理模式 · 正在查找桌面端");
        if let Some(port) = discover_running_bridge_port() {
            progress.note(format_args!(
                "已发现桌面桥接 127.0.0.1:{port} · 封包以桌面工作区为准"
            ));
        } else {
            progress.note(
                "未发现桌面端 · 可先测试 ping；请在桌面打开封包，或改用 mcp --pvf Script.pvf",
            );
        }
    } else {
        progress.note("代理模式 · 收到请求后自动查找桌面端");
    }
}

pub(super) fn standalone(progress: &Progress, session: &WorkspaceSession, count: usize) {
    let access = if !session.source_can_edit {
        "只读"
    } else if matches!(
        session.host,
        WorkspaceHost::Standalone {
            output_dir: Some(_),
            ..
        }
    ) {
        "可编辑 · 可调用 pvf_save_as 另存，不自动写入"
    } else {
        "可编辑 · 仅在内存中修改，退出不保存"
    };
    let media = if session.media.packs().is_some() {
        "已挂载"
    } else {
        "未挂载"
    };
    progress.note(format_args!(
        "{} · {count} 个条目 · {access} · 贴图库{media}",
        session.source_kind_label
    ));
}

pub(super) fn ready(progress: &Progress) {
    progress.waiting("Stdio 已就绪 · 正在等待 JSON-RPC 请求，每行一条。客户端调用时无需手动输入。");
    if progress.interactive() {
        progress.note("手动试用：ping 测试通信，status 查工作区，help 看示例，exit 返回命令行。输入后按回车。");
    } else {
        progress.note(format_args!("通信测试：{PING}"));
    }
}

pub(super) enum Input {
    Request(String),
    Status,
    Help,
    Exit,
}

pub(super) fn input(line: String, interactive: bool) -> Input {
    if interactive {
        match line.as_str() {
            "help" | "?" | "--help" => return Input::Help,
            "exit" | "quit" => return Input::Exit,
            "ping" => return Input::Request(PING.into()),
            "status" => return Input::Status,
            _ => {}
        }
    }
    Input::Request(line)
}

/// Only the keyboard shortcut gets a summary. Literal JSON-RPC requests always get the full frame.
pub(super) fn status_summary(route: &str, response: &JsonValue) -> Option<String> {
    match route {
        "local" => {
            return Some(
                "未发现桌面端。请在桌面打开封包后重试，或退出后用 mcp --pvf Script.pvf。".into(),
            );
        }
        "forward_failed" => {
            return Some(
                "无法连接桌面端。请检查桌面端是否运行，以及 --port 是否为桥接端口。".into(),
            );
        }
        _ => {}
    }
    let result = response.get("result")?;
    if result.get_bool("isError", false) {
        return None;
    }
    let text = result
        .get("content")?
        .as_array()?
        .first()?
        .get_str("text")?;
    let status = parse_json(text).ok()?;
    if !status.get("is_open")?.as_bool()? {
        return Some("已连接桌面端，尚未打开封包。请在桌面打开封包，再输入 status。".into());
    }
    let access = if !status.get_bool("can_edit", false) {
        "只读"
    } else {
        match status.get("capabilities")?.get_str("save_mode")? {
            "memory_only" => "可编辑，退出不保存",
            "pvf_save_as" => "可编辑，需用 pvf_save_as 另存",
            "user_save" => "可编辑，在桌面端保存",
            _ => return None,
        }
    };
    Some(format!(
        "当前封包 {:?} · {} · {} 个条目 · 编码 {} · {access}",
        status.get_str("archive_name")?,
        status.get_str("format")?,
        status.get("file_count")?.as_usize()?,
        status.get_str("encoding").unwrap_or("未指定"),
    ))
}

pub(super) fn examples(progress: &Progress) {
    progress
        .note("这里是 MCP 会话，不是 PowerShell。可输入以下快捷词，也可粘贴冒号后的整行 JSON：");
    progress.note(format_args!("ping   测试通信：{PING}"));
    progress.note(format_args!("status 查询当前封包：{STATUS}"));
    progress.note("exit   退出后可运行其他命令。独立会话退出不会自动保存修改。");
}

pub(super) fn invalid(progress: &Progress) {
    progress.note(format_args!(
        "请每行输入一个完整 JSON-RPC 请求，例如 {PING}"
    ));
    if progress.interactive() {
        progress.note("也可直接输入 help 查看示例，或 exit 回到命令行。");
    }
}

pub(super) fn exchange(
    progress: &Progress,
    request: &JsonValue,
    exchange: &Exchange,
    route: &str,
    elapsed: Duration,
) {
    if !progress.enabled() {
        return;
    }
    if request.get("op").is_some() && request.get("method").is_none() {
        progress.waiting("这是 run --jsonl 的操作，不是 MCP 请求。请退出后运行 run Script.pvf --jsonl，或改用 JSON-RPC。");
        return;
    }
    if request.as_object().is_some() && request.get_str("method").is_none() {
        progress.waiting("缺少字符串 method，无法选择操作。");
        invalid(progress);
        return;
    }
    let forward_failed = route == "forward_failed";
    let local = route == "local";
    let route = match route {
        "bridge" => "桌面桥接",
        "forward_failed" => "桌面转发失败",
        "standalone" => "独立工作区",
        _ => "本地响应，未发现桌面端",
    };
    let outcome = if exchange.errors != 0 || exchange.expected_responses != exchange.responses {
        "响应异常"
    } else if exchange.responses == 0 {
        "无需响应"
    } else {
        "已响应"
    };
    progress.waiting(format_args!(
        "{} · {route} · {outcome} · {} ms · 等待下一条请求",
        exchange.method,
        elapsed.as_millis()
    ));
    if forward_failed {
        progress.note("请检查桌面端和桥接端口。即使本地 ping 成功，也不代表已连接桌面工作区。");
    } else if exchange.responses == 0
        && request.as_object().is_some()
        && request.get("id").is_none()
        && !request
            .get_str("method")
            .is_some_and(|s| s.starts_with("notifications/"))
    {
        progress.note(r#"不带 id 的通知不会返回结果。需要响应时请在请求中加入 "id":1。"#);
    } else if local && matches!(exchange.method, "ping" | "tools/call") {
        progress.note("操作封包前，请在桌面端打开封包，或退出后用 mcp --pvf Script.pvf 独立打开。");
    } else if exchange.method == "ping" && progress.interactive() && exchange.errors == 0 {
        progress.note("通信正常。接下来输入 status 查看当前工作区，或输入 exit 退出。");
    } else if exchange.errors > 0 && progress.interactive() {
        progress.note("请检查响应中的 error 或 isError。输入 help 查看请求示例。");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_only_apply_to_manual_console_input() {
        for line in ["?", "help", "ping", "status", "quit", "exit"] {
            assert!(matches!(input(line.into(), false), Input::Request(text) if text == line));
        }
        assert!(matches!(input("?".into(), true), Input::Help));
        assert!(matches!(input("exit".into(), true), Input::Exit));
        assert!(matches!(input("ping".into(), true), Input::Request(text) if text == PING));
        assert!(matches!(input("status".into(), true), Input::Status));
        assert!(matches!(input(STATUS.into(), true), Input::Request(text) if text == STATUS));
        assert_eq!(
            parse_json(STATUS)
                .unwrap()
                .get("params")
                .unwrap()
                .get_str("name"),
            Some("pvf_workspace_status")
        );
    }

    #[test]
    fn manual_status_handles_empty_workspaces_and_preserves_errors() {
        let empty =
            parse_json(r#"{"result":{"content":[{"text":"{\"is_open\":false}"}]}}"#).unwrap();
        assert!(
            status_summary("bridge", &empty)
                .unwrap()
                .contains("尚未打开封包")
        );
        let error =
            parse_json(r#"{"result":{"isError":true,"content":[{"text":"{\"is_open\":false}"}]}}"#)
                .unwrap();
        assert!(status_summary("bridge", &error).is_none());
        assert!(
            status_summary("local", &error)
                .unwrap()
                .contains("未发现桌面端")
        );
        assert!(
            status_summary("forward_failed", &error)
                .unwrap()
                .contains("--port")
        );
    }
}
