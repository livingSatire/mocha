//! LSP client for rust-analyzer over stdio JSON-RPC.
//!
//! No async runtime: one writer thread owns stdin, one reader thread owns
//! stdout and forwards typed events over an mpsc channel; the UI polls
//! events each tick. The server's stderr goes to a log file in the state
//! directory. Spawn failure returns `Err`; a later server exit arrives
//! as `LspEvent::ServerExited` and editing continues without LSP.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use ropey::Rope;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspPosition {
    pub line: u32,      // 0-based
    pub character: u32, // UTF-16 code units within the line (per LSP spec)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspSeverity {
    Error,
    Warning,
    Information,
    Hint,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub range: LspRange,
    pub severity: LspSeverity,
    pub message: String,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    pub uri: String,
    pub range: LspRange,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionItem {
    pub label: String,
    pub insert_text: Option<String>,
    pub new_text: Option<String>,
    pub range: Option<LspRange>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextEdit {
    pub range: LspRange,
    pub new_text: String,
}

pub enum LspEvent {
    Initialized,
    Diagnostics {
        uri: String,
        diagnostics: Vec<Diagnostic>,
    },
    Hover {
        text: Option<String>,
    },
    Definition {
        locations: Vec<Location>,
    },
    Completion {
        items: Vec<CompletionItem>,
    },
    RenameEdits {
        edits: Vec<(String, Vec<TextEdit>)>,
    },
    ServerExited(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Initialize,
    Hover,
    Definition,
    Completion,
    Rename,
    Shutdown,
}

enum OutMsg {
    Raw(String),
}

pub struct LspClient {
    tx: Sender<OutMsg>,
    events: Receiver<LspEvent>,
    next_id: AtomicI64,
    pending: Arc<Mutex<HashMap<i64, PendingKind>>>,
    child: Arc<Mutex<Option<Child>>>,
}

impl LspClient {
    pub fn spawn(server_path: &str, log_path: &Path) -> Result<LspClient, String> {
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .map_err(|e| format!("cannot open LSP log {}: {e}", log_path.display()))?;
        let mut child = Command::new(server_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|e| {
                format!(
                    "failed to start {server_path}: {e} \
                     (install rust-analyzer or set lsp.server_path in config)"
                )
            })?;
        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");

        let (tx, rx) = channel::<OutMsg>();
        let (ev_tx, ev_rx) = channel::<LspEvent>();
        let pending: Arc<Mutex<HashMap<i64, PendingKind>>> = Arc::new(Mutex::new(HashMap::new()));

        // Writer thread: owns stdin exclusively.
        let writer_tx = tx.clone();
        thread::spawn(move || {
            let mut stdin = stdin;
            for OutMsg::Raw(payload) in rx {
                if write_message(&mut stdin, &payload).is_err() {
                    break;
                }
            }
            let _ = writer_tx;
        });

        // Reader thread: owns stdout, dispatches responses/notifications.
        {
            let pending = pending.clone();
            let ev_tx2 = ev_tx.clone();
            let writer_for_replies = tx.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_message(&mut reader) {
                        Ok(Some(value)) => {
                            dispatch(&value, &pending, &ev_tx2, &writer_for_replies);
                        }
                        Ok(None) => {
                            let _ = ev_tx2.send(LspEvent::ServerExited(
                                "language server closed its output".to_string(),
                            ));
                            break;
                        }
                        Err(e) => {
                            let _ = ev_tx2.send(LspEvent::ServerExited(format!(
                                "language server read error: {e}"
                            )));
                            break;
                        }
                    }
                }
            });
        }

        Ok(Self {
            tx,
            events: ev_rx,
            next_id: AtomicI64::new(1),
            pending,
            child: Arc::new(Mutex::new(Some(child))),
        })
    }

    pub fn poll(&self) -> Vec<LspEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.events.try_recv() {
            out.push(ev);
        }
        out
    }

    fn send_raw(&self, value: Value) {
        let _ = self.tx.send(OutMsg::Raw(value.to_string()));
    }

    fn send_notification(&self, method: &str, params: Value) {
        self.send_raw(json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    fn send_request(&self, kind: PendingKind, method: &str, params: Value) -> Option<i64> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, kind);
        self.send_raw(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        Some(id)
    }

    pub fn initialize(&self, root_uri: &str) {
        let params = json!({
            "processId": null,
            "rootUri": root_uri,
            "capabilities": {
                "textDocument": {
                    "synchronization": {
                        "didOpen": true, "didChange": true, "didSave": true,
                        "didClose": true, "willSave": false
                    },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "definition": { "linkSupport": true },
                    "completion": { "completionItem": { "snippetSupport": false } },
                    "rename": { "dynamicRegistration": false },
                    "publishDiagnostics": { "relatedInformation": false }
                },
                "workspace": { "applyEdit": false }
            },
            "initializationOptions": null
        });
        self.send_request(PendingKind::Initialize, "initialize", params);
    }

    pub fn did_open(&self, uri: &str, version: i64, text: &str) {
        self.send_notification(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri, "languageId": "rust",
                    "version": version, "text": text
                }
            }),
        );
    }

    pub fn did_change(&self, uri: &str, version: i64, text: &str) {
        self.send_notification(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": text }]
            }),
        );
    }

    pub fn did_save(&self, uri: &str) {
        self.send_notification(
            "textDocument/didSave",
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    pub fn did_close(&self, uri: &str) {
        self.send_notification(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": uri } }),
        );
    }

    pub fn hover(&self, uri: &str, pos: LspPosition) {
        self.send_request(
            PendingKind::Hover,
            "textDocument/hover",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": pos.line, "character": pos.character }
            }),
        );
    }

    pub fn definition(&self, uri: &str, pos: LspPosition) {
        self.send_request(
            PendingKind::Definition,
            "textDocument/definition",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": pos.line, "character": pos.character }
            }),
        );
    }

    pub fn completion(&self, uri: &str, pos: LspPosition) {
        self.send_request(
            PendingKind::Completion,
            "textDocument/completion",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": pos.line, "character": pos.character },
                "context": { "triggerKind": 1 }
            }),
        );
    }

    pub fn rename(&self, uri: &str, pos: LspPosition, new_name: &str) {
        self.send_request(
            PendingKind::Rename,
            "textDocument/rename",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": pos.line, "character": pos.character },
                "newName": new_name
            }),
        );
    }

    pub fn shutdown(&self) {
        self.send_request(PendingKind::Shutdown, "shutdown", Value::Null);
        self.send_notification("exit", Value::Null);
        thread::sleep(std::time::Duration::from_millis(150));
        self.kill_child();
    }

    fn kill_child(&self) {
        let mut slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = slot.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.kill_child();
    }
}

fn dispatch(
    value: &Value,
    pending: &Arc<Mutex<HashMap<i64, PendingKind>>>,
    events: &Sender<LspEvent>,
    writer: &Sender<OutMsg>,
) {
    let _ = events;
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        if let Some(id) = value.get("id") {
            // Server -> client request: reply with null result, keep going.
            let reply = json!({
                "jsonrpc": "2.0", "id": id.clone(), "result": Value::Null
            });
            let _ = writer.send(OutMsg::Raw(reply.to_string()));
            return;
        }
        if method == "textDocument/publishDiagnostics" {
            if let Some(params) = value.get("params") {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let diagnostics = params
                    .get("diagnostics")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(parse_diagnostic).collect())
                    .unwrap_or_default();
                let _ = events.send(LspEvent::Diagnostics { uri, diagnostics });
            }
        }
        return;
    }
    // Response: match by id to a pending request kind.
    let Some(id) = value.get("id").and_then(Value::as_i64) else {
        return;
    };
    let Some(kind) = pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id)
    else {
        return;
    };
    let result = value.get("result").cloned().unwrap_or(Value::Null);
    match kind {
        PendingKind::Initialize => {
            let _ = writer.send(OutMsg::Raw(
                json!({"jsonrpc":"2.0","method":"initialized","params":{}}).to_string(),
            ));
            let _ = events.send(LspEvent::Initialized);
        }
        PendingKind::Hover => {
            let _ = events.send(LspEvent::Hover {
                text: extract_hover_text(&result),
            });
        }
        PendingKind::Definition => {
            let _ = events.send(LspEvent::Definition {
                locations: parse_locations(&result),
            });
        }
        PendingKind::Completion => {
            let _ = events.send(LspEvent::Completion {
                items: parse_completion_items(&result),
            });
        }
        PendingKind::Rename => {
            let _ = events.send(LspEvent::RenameEdits {
                edits: parse_workspace_edit(&result),
            });
        }
        PendingKind::Shutdown => {}
    }
}

fn parse_position(v: &Value) -> LspPosition {
    LspPosition {
        line: v.get("line").and_then(Value::as_u64).unwrap_or(0) as u32,
        character: v.get("character").and_then(Value::as_u64).unwrap_or(0) as u32,
    }
}

fn parse_range(v: &Value) -> LspRange {
    let start = v.get("start").map(parse_position).unwrap_or(LspPosition {
        line: 0,
        character: 0,
    });
    let end = v.get("end").map(parse_position).unwrap_or(start);
    LspRange { start, end }
}

fn parse_diagnostic(v: &Value) -> Option<Diagnostic> {
    Some(Diagnostic {
        range: parse_range(v.get("range")?),
        severity: match v.get("severity").and_then(Value::as_u64).unwrap_or(2) {
            1 => LspSeverity::Error,
            3 => LspSeverity::Information,
            4 => LspSeverity::Hint,
            _ => LspSeverity::Warning,
        },
        message: v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        source: v.get("source").and_then(Value::as_str).map(str::to_string),
    })
}

fn extract_hover_text(v: &Value) -> Option<String> {
    if v.is_null() {
        return None;
    }
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    let contents = v.get("contents")?;
    fn from_value(c: &Value) -> Option<String> {
        if let Some(s) = c.as_str() {
            return Some(s.to_string());
        }
        if let Some(arr) = c.as_array() {
            let parts: Vec<String> = arr.iter().filter_map(from_value).collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n\n"))
            }
        } else {
            c.get("value").and_then(Value::as_str).map(str::to_string)
        }
    }
    from_value(contents)
}

fn parse_locations(v: &Value) -> Vec<Location> {
    if v.is_null() {
        return Vec::new();
    }
    let arr: Vec<Value> = if let Some(a) = v.as_array() {
        a.clone()
    } else {
        vec![v.clone()]
    };
    arr.iter()
        .filter_map(|item| {
            if let Some(uri) = item.get("uri").and_then(Value::as_str) {
                let range = item.get("range").map(parse_range)?;
                Some(Location {
                    uri: uri.to_string(),
                    range,
                })
            } else if let Some(uri) = item.get("targetUri").and_then(Value::as_str) {
                let range_v = item
                    .get("targetSelectionRange")
                    .or_else(|| item.get("targetRange"))?;
                Some(Location {
                    uri: uri.to_string(),
                    range: parse_range(range_v),
                })
            } else {
                None
            }
        })
        .collect()
}

fn parse_completion_items(v: &Value) -> Vec<CompletionItem> {
    let arr: &[Value] = match v {
        Value::Array(a) => a,
        Value::Object(_) => v
            .get("items")
            .and_then(Value::as_array)
            .map(|a| a.as_slice())
            .unwrap_or(&[]),
        _ => &[],
    };
    arr.iter()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?.to_string();
            let text_edit = item.get("textEdit");
            Some(CompletionItem {
                label,
                insert_text: item
                    .get("insertText")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                new_text: text_edit
                    .and_then(|t| t.get("newText"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                range: text_edit.and_then(|t| t.get("range")).map(parse_range),
            })
        })
        .collect()
}

fn parse_workspace_edit(v: &Value) -> Vec<(String, Vec<TextEdit>)> {
    let mut out: Vec<(String, Vec<TextEdit>)> = Vec::new();
    let parse_edits = |arr: &[Value]| -> Vec<TextEdit> {
        arr.iter()
            .filter_map(|e| {
                Some(TextEdit {
                    range: parse_range(e.get("range")?),
                    new_text: e.get("newText")?.as_str()?.to_string(),
                })
            })
            .collect()
    };
    if let Some(changes) = v.get("changes").and_then(Value::as_object) {
        for (uri, arr) in changes {
            if let Some(arr) = arr.as_array() {
                out.push((uri.clone(), parse_edits(arr)));
            }
        }
    }
    if let Some(docs) = v.get("documentChanges").and_then(Value::as_array) {
        for doc in docs {
            let uri = doc
                .get("textDocument")
                .and_then(|t| t.get("uri"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(edits) = doc.get("edits").and_then(Value::as_array) {
                out.push((uri, parse_edits(edits)));
            }
        }
    }
    out
}

// ----- framing -----

pub fn write_message<W: Write>(w: &mut W, payload: &str) -> io::Result<()> {
    write!(w, "Content-Length: {}\r\n\r\n{}", payload.len(), payload)?;
    w.flush()
}

pub fn read_message<R: BufRead>(r: &mut R) -> io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line)?;
        if n == 0 {
            return Ok(None); // EOF
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("Content-Length") {
                content_length = value.trim().parse().ok();
            }
        }
    }
    let len = content_length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length"))?;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    let value: Value = serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(Some(value))
}

/// `file://` URI for a path (absolute, percent-encoded specials).
pub fn uri_from_path(path: &Path) -> String {
    let abs = crate::backup::absolute_lexical(path);
    let s = abs.to_string_lossy();
    let mut out = String::from("file://");
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn path_from_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16) {
                decoded.push(v);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    Some(PathBuf::from(
        String::from_utf8_lossy(&decoded).into_owned(),
    ))
}

/// Rope char offset -> LSP position (line, UTF-16 units in line).
pub fn offset_to_position(rope: &Rope, offset: usize) -> LspPosition {
    let offset = offset.min(rope.len_chars());
    let line = rope.char_to_line(offset);
    let line_start = rope.line_to_char(line);
    let units: u32 = (line_start..offset)
        .map(|i| rope.char(i).len_utf16() as u32)
        .sum();
    LspPosition {
        line: line as u32,
        character: units,
    }
}

/// LSP position -> rope char offset; clamps to line end, and a position
/// inside a surrogate pair clamps to that char's start.
pub fn position_to_offset(rope: &Rope, pos: LspPosition) -> usize {
    let total_lines = rope.len_lines().max(1);
    let line = (pos.line as usize).min(total_lines - 1);
    let start = rope.line_to_char(line);
    let mut end_excl = if line + 1 < rope.len_lines() {
        rope.line_to_char(line + 1)
    } else {
        rope.len_chars()
    };
    while end_excl > start {
        let c = rope.char(end_excl - 1);
        if c == '\n' || c == '\r' {
            end_excl -= 1;
        } else {
            break;
        }
    }
    let mut units: u32 = 0;
    let mut off = start;
    while off < end_excl {
        let len = rope.char(off).len_utf16() as u32;
        if pos.character < units + len {
            return off;
        }
        units += len;
        off += 1;
    }
    end_excl
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn framing_round_trip() {
        let mut buf: Vec<u8> = Vec::new();
        write_message(&mut buf, "{\"a\":1}").unwrap();
        write_message(&mut buf, "{\"b\":2}").unwrap();
        let mut cur = Cursor::new(buf);
        assert_eq!(read_message(&mut cur).unwrap().unwrap()["a"], 1);
        assert_eq!(read_message(&mut cur).unwrap().unwrap()["b"], 2);
        assert!(read_message(&mut cur).unwrap().is_none());
    }

    #[test]
    fn framing_header_case_insensitive() {
        let raw = b"content-type: application/vscode-jsonrpc; charset=utf-8\r\nContent-length: 7\r\n\r\n{\"x\":9}";
        let mut cur = Cursor::new(raw.to_vec());
        let v = read_message(&mut cur).unwrap().unwrap();
        assert_eq!(v["x"], 9);
    }

    #[test]
    fn position_conversion_wide_and_astral() {
        // 'a'(1) 'あ'(1 UTF-16 unit, 2 cells) '🦀'(2 UTF-16 units) '\n' 'b'
        let rope = Rope::from_str("aあ🦀\nb");
        assert_eq!(offset_to_position(&rope, 0).character, 0);
        assert_eq!(offset_to_position(&rope, 1).character, 1);
        assert_eq!(offset_to_position(&rope, 2).character, 2);
        assert_eq!(offset_to_position(&rope, 3).character, 4);
        assert_eq!(offset_to_position(&rope, 4).line, 1);
        assert_eq!(
            position_to_offset(
                &rope,
                LspPosition {
                    line: 0,
                    character: 4
                }
            ),
            3
        );
        assert_eq!(
            position_to_offset(
                &rope,
                LspPosition {
                    line: 0,
                    character: 2
                }
            ),
            2
        );
    }

    #[test]
    fn uri_round_trip() {
        let p = Path::new("/tmp/some dir/with #hash.rs");
        let uri = uri_from_path(p);
        assert!(uri.starts_with("file://"), "{uri}");
        assert!(!uri.contains(' '), "space must be encoded: {uri}");
        assert_eq!(path_from_uri(&uri), Some(p.to_path_buf()));
    }

    #[test]
    fn spawn_missing_server_errors_cleanly() {
        let r = LspClient::spawn(
            "/definitely/not/a/real/server-binary-xyz",
            &std::env::temp_dir().join("mocha-lsp-test.log"),
        );
        assert!(r.is_err());
    }
}
