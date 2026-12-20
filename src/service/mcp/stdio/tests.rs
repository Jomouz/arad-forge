// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use std::io::Read;
use std::path::Path;

fn next(reader: &mut impl BufRead) -> Result<String, String> {
    read_next_message(reader).expect("read").expect("message")
}

// Stream the padding so the test itself doesn't need an oversized allocation.
fn padded(bytes: usize, tail: impl Read) -> impl BufRead {
    BufReader::with_capacity(8191, io::repeat(b' ').take(bytes as u64).chain(tail))
}

#[test]
fn frame_storage_is_bounded_even_without_a_newline() {
    let mut reader = padded(2 * MAX_JSON_FRAME_BYTES, io::empty());
    let mut buf = Vec::new();
    read_json_frame(&mut reader, &mut buf).unwrap();
    assert!(
        buf.capacity() <= MAX_JSON_FRAME_BYTES + 2,
        "{}",
        buf.capacity()
    );
    assert!(buf.len() > MAX_JSON_FRAME_BYTES);
    assert!(reader.fill_buf().unwrap().is_empty());
}

#[test]
fn body_limit_excludes_lf_and_split_crlf_and_allows_eof() {
    for (body, end) in [("{}", "\n"), ("{}\r", "\n"), ("{}", "")] {
        let mut reader = padded(
            MAX_JSON_FRAME_BYTES - 2,
            body.as_bytes().chain(end.as_bytes()),
        );
        assert_eq!(next(&mut reader).as_deref(), Ok("{}"), "{body:?}{end:?}");
        assert!(read_next_message(&mut reader).unwrap().is_none());
    }
}

#[test]
fn oversized_record_discards_the_whole_tail_but_not_the_next_call() {
    // LF at the last buffered byte needs no drain. A longer record must drain
    // through LF without treating a valid-looking suffix as a second request.
    for tail in [" \n", "  {\"id\":1}\r\n"] {
        let wire = format!("{tail}{{\"id\":2}}\n");
        let mut reader = padded(MAX_JSON_FRAME_BYTES, wire.as_bytes());
        assert!(next(&mut reader).unwrap_err().contains("超出上限"));
        assert_eq!(next(&mut reader).unwrap(), r#"{"id":2}"#);
        assert!(read_next_message(&mut reader).unwrap().is_none());
    }
}

#[test]
fn io_failure_while_reading_or_draining_is_not_a_recoverable_frame_error() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }
    for bytes in [10, MAX_JSON_FRAME_BYTES + 2] {
        let mut reader = padded(bytes, Broken);
        assert!(read_next_message(&mut reader).is_err());
    }
}

#[test]
fn one_byte_over_limit_is_not_trimmed_even_at_eof() {
    for tail in [b"\xff".as_slice(), b" \r\n", b"\r"] {
        let mut reader = padded(MAX_JSON_FRAME_BYTES, tail);
        assert!(next(&mut reader).unwrap_err().contains("超出上限"));
        assert!(read_next_message(&mut reader).unwrap().is_none());
    }
}

#[test]
fn split_utf8_blank_lines_and_final_unterminated_message() {
    let input = "\r\n \t\n  {\"id\":\"中文\"} \r\n\t{}\t";
    let mut reader = BufReader::with_capacity(1, input.as_bytes());
    assert_eq!(next(&mut reader).unwrap(), r#"{"id":"中文"}"#);
    assert_eq!(next(&mut reader).unwrap(), "{}");
    assert!(read_next_message(&mut reader).unwrap().is_none());
}

#[test]
fn truncated_utf8_at_eof_is_one_frame_error() {
    let mut reader = &b"\n{\"id\":\"\xe4\xb8"[..];
    assert!(next(&mut reader).unwrap_err().contains("UTF-8"));
    assert!(read_next_message(&mut reader).unwrap().is_none());
}

#[test]
fn read_next_message_recovers_after_invalid_utf8_line() {
    let mut reader = &b"\xff\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"[..];
    assert!(next(&mut reader).unwrap_err().contains("UTF-8"));
    assert_eq!(
        next(&mut reader).unwrap(),
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#
    );
    assert!(read_next_message(&mut reader).unwrap().is_none());
}

fn args(raw: &[&str]) -> Result<Option<StdioArgs>, String> {
    parse_stdio_args(&raw.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
}

#[test]
fn proxy_and_standalone_cannot_be_combined_in_either_order() {
    for raw in [
        &["--port", "19527", "--pvf", "input.pvf"][..],
        &["--pvf", "input.pvf", "--output-dir", ".", "--port", "0"],
        &["--output-dir", ".", "--port", "19527", "--pvf", "input.pvf"],
    ] {
        assert!(args(raw).is_err(), "{raw:?}");
    }
}

#[test]
fn duplicate_or_missing_targets_cannot_redirect_calls() {
    for raw in [
        &["--port", "0", "--port", "19527"][..],
        &["--pvf", "a", "--pvf", "b", "--output-dir", "."],
        &["--pvf", "  ", "--output-dir", "."],
        &["--pvf", "--port", "--output-dir", "."],
        &["--agent", "--pvf", "--port", "0"],
        &["--port", "65536"],
        &["--port"],
        &["--pvf"],
    ] {
        assert!(args(raw).is_err(), "{raw:?}");
    }
}

#[test]
fn output_requires_explicit_unique_existing_directory_in_standalone_mode() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("missing");
    let file = temp.path().join("file");
    std::fs::write(&file, b"").unwrap();
    for raw in [
        &["--output-dir", "."][..],
        &["--port", "0", "--output-dir", "."],
        &["--pvf", "a", "--output-dir", ".", "--output-dir", "."],
        &["--pvf", "a", "--output-dir"],
        &["--pvf", "a", "--output-dir", " "],
        &["--pvf", "a", "--output-dir", missing.to_str().unwrap()],
        &["--pvf", "a", "--output-dir", file.to_str().unwrap()],
    ] {
        assert!(args(raw).is_err(), "{raw:?}");
    }
    assert!(!missing.exists());
    let standalone = args(&["--pvf", "a", "--image-packs", "."])
        .unwrap()
        .unwrap();
    assert!(standalone.output_dir.is_none());
    let allowed = args(&["--output-dir", ".", "--pvf", "a"]).unwrap().unwrap();
    assert_eq!(
        allowed.output_dir,
        Some(Path::new(".").canonicalize().unwrap())
    );
}

#[test]
fn standard_proxy_arguments_keep_local_fallback_and_agent_label() {
    let default = args(&[]).unwrap().unwrap();
    assert!(default.explicit_port.is_none() && default.standalone_pvf.is_none());
    let proxy = args(&["--port", "0", "--agent=client"]).unwrap().unwrap();
    assert_eq!(proxy.explicit_port, Some(0));
    assert_eq!(proxy.agent_label.as_deref(), Some("client"));
    assert!(proxy.output_dir.is_none());
}
