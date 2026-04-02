use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};

use crate::protocol::{Source, UpdatePatch, WindowOptions};

#[derive(Debug, Clone)]
pub struct Capabilities {
    pub prompt: bool,
    pub follow_cursor: bool,
    pub platform: String,
}

pub trait EventSink: Send + Sync {
    fn ready(&self, data: Value);
    fn message(&self, data: Value);
    fn closed(&self);
    fn error(&self, code: &str, message: &str);
}

pub trait WindowHandle: Send {
    fn update(&mut self, patch: &UpdatePatch) -> Result<(), String>;
    fn close(&mut self) -> Result<(), String>;
}

pub trait Backend: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn open(
        &self,
        source: Source,
        options: WindowOptions,
        sink: Arc<dyn EventSink>,
    ) -> Result<Box<dyn WindowHandle>, String>;
    fn prompt(&self, source: Source, options: WindowOptions) -> Result<Option<Value>, String>;
}

pub struct StubBackend;

impl StubBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for StubBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for StubBackend {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            prompt: true,
            follow_cursor: true,
            platform: std::env::consts::OS.to_owned(),
        }
    }

    fn open(
        &self,
        source: Source,
        options: WindowOptions,
        sink: Arc<dyn EventSink>,
    ) -> Result<Box<dyn WindowHandle>, String> {
        let sink_for_thread = Arc::clone(&sink);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            let preview = match source {
                Source::Html { html } => json!({ "source": "html", "bytes": html.len() }),
                Source::Url { url } => json!({ "source": "url", "url": url }),
            };
            sink_for_thread.ready(json!({
                "screen": { "width": options.width.unwrap_or(800), "height": options.height.unwrap_or(600) },
                "screens": [],
                "appearance": { "dark_mode": false },
                "cursor": { "x": 0, "y": 0 },
                "cursor_tip": null,
                "stub": preview,
            }));
        });
        Ok(Box::new(StubWindow {
            sink,
            closed: Arc::new(AtomicBool::new(false)),
        }))
    }

    fn prompt(&self, source: Source, _options: WindowOptions) -> Result<Option<Value>, String> {
        if let Ok(raw) = std::env::var("GLIMPSE_HOST_UI_STUB_PROMPT_JSON") {
            let parsed = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
            return Ok(Some(parsed));
        }
        match source {
            Source::Html { .. } | Source::Url { .. } => Ok(None),
        }
    }
}

struct StubWindow {
    sink: Arc<dyn EventSink>,
    closed: Arc<AtomicBool>,
}

impl WindowHandle for StubWindow {
    fn update(&mut self, patch: &UpdatePatch) -> Result<(), String> {
        if let Some(js) = &patch.js {
            if let Some(payload) = js.strip_prefix("__emit:") {
                let parsed =
                    serde_json::from_str::<Value>(payload).map_err(|err| err.to_string())?;
                let sink = Arc::clone(&self.sink);
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(5));
                    sink.message(parsed);
                });
            }
            if let Some(message) = js.strip_prefix("__error:") {
                let sink = Arc::clone(&self.sink);
                let message = message.to_owned();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(5));
                    sink.error("renderer_error", &message);
                });
            }
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let sink = Arc::clone(&self.sink);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(5));
                sink.closed();
            });
        }
        Ok(())
    }
}

pub struct ProcessBackend {
    binary: PathBuf,
}

impl ProcessBackend {
    pub fn new(binary: impl AsRef<Path>) -> Self {
        Self {
            binary: binary.as_ref().to_path_buf(),
        }
    }

    fn spawn_window(
        &self,
        source: Source,
        options: WindowOptions,
        sink: Arc<dyn EventSink>,
    ) -> Result<ProcessWindow, String> {
        let mut cmd = Command::new(&self.binary);
        for arg in build_args(&options) {
            cmd.arg(arg);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|err| err.to_string())?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "renderer stdin unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "renderer stdout unavailable".to_owned())?;

        let stdin = Arc::new(Mutex::new(stdin));
        let closed = Arc::new(AtomicBool::new(false));
        let pending_source = Arc::new(Mutex::new(Some(source)));

        {
            let stdin = Arc::clone(&stdin);
            let sink = Arc::clone(&sink);
            let closed = Arc::clone(&closed);
            let pending_source = Arc::clone(&pending_source);
            thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    match msg.get("type").and_then(Value::as_str) {
                        Some("ready") => {
                            let mut pending = pending_source.lock().unwrap();
                            if let Some(source) = pending.take() {
                                let _ = write_command(&stdin, &source_command(&source));
                            } else {
                                sink.ready(json!({
                                    "screen": msg.get("screen").cloned().unwrap_or(Value::Null),
                                    "screens": msg.get("screens").cloned().unwrap_or_else(|| json!([])),
                                    "appearance": msg.get("appearance").cloned().unwrap_or(Value::Null),
                                    "cursor": msg.get("cursor").cloned().unwrap_or(Value::Null),
                                    "cursor_tip": msg.get("cursorTip").cloned().unwrap_or(Value::Null),
                                }));
                            }
                        }
                        Some("info") => {
                            sink.ready(json!({
                                "screen": msg.get("screen").cloned().unwrap_or(Value::Null),
                                "screens": msg.get("screens").cloned().unwrap_or_else(|| json!([])),
                                "appearance": msg.get("appearance").cloned().unwrap_or(Value::Null),
                                "cursor": msg.get("cursor").cloned().unwrap_or(Value::Null),
                                "cursor_tip": msg.get("cursorTip").cloned().unwrap_or(Value::Null),
                            }));
                        }
                        Some("message") => {
                            sink.message(msg.get("data").cloned().unwrap_or(Value::Null));
                        }
                        Some("closed") => {
                            if !closed.swap(true, Ordering::SeqCst) {
                                sink.closed();
                            }
                        }
                        _ => {}
                    }
                }
                if !closed.swap(true, Ordering::SeqCst) {
                    sink.closed();
                }
            });
        }

        Ok(ProcessWindow {
            child,
            stdin,
            closed,
        })
    }
}

impl Backend for ProcessBackend {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            prompt: true,
            follow_cursor: true,
            platform: std::env::consts::OS.to_owned(),
        }
    }

    fn open(
        &self,
        source: Source,
        options: WindowOptions,
        sink: Arc<dyn EventSink>,
    ) -> Result<Box<dyn WindowHandle>, String> {
        Ok(Box::new(self.spawn_window(source, options, sink)?))
    }

    fn prompt(&self, source: Source, options: WindowOptions) -> Result<Option<Value>, String> {
        let timeout_ms = options.timeout_ms.unwrap_or(30_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(PromptSink { tx });
        let mut window = self.spawn_window(source, options, sink)?;
        match rx.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(PromptEvent::Message(value)) => {
                let _ = window.close();
                Ok(Some(value))
            }
            Ok(PromptEvent::Closed) => Ok(None),
            Ok(PromptEvent::Error(message)) => Err(message),
            Err(err) => Err(err.to_string()),
        }
    }
}

struct ProcessWindow {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    closed: Arc<AtomicBool>,
}

impl WindowHandle for ProcessWindow {
    fn update(&mut self, patch: &UpdatePatch) -> Result<(), String> {
        if let Some(html) = &patch.html {
            write_command(
                &self.stdin,
                &json!({
                    "type": "html",
                    "html": base64::engine::general_purpose::STANDARD.encode(html.as_bytes()),
                }),
            )?;
        }
        if let Some(url) = &patch.url {
            write_command(&self.stdin, &json!({ "type": "url", "url": url }))?;
        }
        if let Some(js) = &patch.js {
            write_command(&self.stdin, &json!({ "type": "eval", "js": js }))?;
        }
        if let Some(show) = &patch.show {
            let mut payload = json!({ "type": "show" });
            if let Some(title) = &show.title {
                payload["title"] = Value::String(title.clone());
            }
            write_command(&self.stdin, &payload)?;
        }
        if let Some(follow) = &patch.follow_cursor {
            let mut payload = json!({
                "type": "follow-cursor",
                "enabled": follow.enabled,
            });
            if let Some(anchor) = &follow.anchor {
                payload["anchor"] = Value::String(anchor.clone());
            }
            if let Some(mode) = &follow.mode {
                payload["mode"] = Value::String(mode.clone());
            }
            write_command(&self.stdin, &payload)?;
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        if !self.closed.load(Ordering::SeqCst) {
            let _ = write_command(&self.stdin, &json!({ "type": "close" }));
        }
        let _ = self.child.wait();
        Ok(())
    }
}

impl Drop for ProcessWindow {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn build_args(options: &WindowOptions) -> Vec<String> {
    let mut args = Vec::new();
    push_pair(&mut args, "--width", options.width.map(|v| v.to_string()));
    push_pair(&mut args, "--height", options.height.map(|v| v.to_string()));
    push_pair(&mut args, "--title", options.title.clone());
    push_pair(&mut args, "--x", options.x.map(|v| v.to_string()));
    push_pair(&mut args, "--y", options.y.map(|v| v.to_string()));
    push_pair(
        &mut args,
        "--cursor-offset-x",
        options
            .cursor_offset
            .as_ref()
            .and_then(|v| v.x.map(|x| x.to_string())),
    );
    push_pair(
        &mut args,
        "--cursor-offset-y",
        options
            .cursor_offset
            .as_ref()
            .and_then(|v| v.y.map(|y| y.to_string())),
    );
    push_pair(&mut args, "--cursor-anchor", options.cursor_anchor.clone());
    push_pair(&mut args, "--follow-mode", options.follow_mode.clone());
    if options.frameless.unwrap_or(false) {
        args.push("--frameless".to_owned());
    }
    if options.floating.unwrap_or(false) {
        args.push("--floating".to_owned());
    }
    if options.transparent.unwrap_or(false) {
        args.push("--transparent".to_owned());
    }
    if options.click_through.unwrap_or(false) {
        args.push("--click-through".to_owned());
    }
    if options.follow_cursor.unwrap_or(false) {
        args.push("--follow-cursor".to_owned());
    }
    if options.hidden.unwrap_or(false) {
        args.push("--hidden".to_owned());
    }
    if options.auto_close.unwrap_or(false) {
        args.push("--auto-close".to_owned());
    }
    args
}

fn push_pair(args: &mut Vec<String>, flag: &str, value: Option<String>) {
    if let Some(value) = value {
        args.push(flag.to_owned());
        args.push(value);
    }
}

fn source_command(source: &Source) -> Value {
    match source {
        Source::Html { html } => json!({
            "type": "html",
            "html": base64::engine::general_purpose::STANDARD.encode(html.as_bytes()),
        }),
        Source::Url { url } => json!({ "type": "url", "url": url }),
    }
}

fn write_command(stdin: &Arc<Mutex<ChildStdin>>, value: &Value) -> Result<(), String> {
    let line = serde_json::to_string(value).map_err(|err| err.to_string())?;
    let mut stdin = stdin.lock().unwrap();
    stdin
        .write_all(line.as_bytes())
        .map_err(|err| err.to_string())?;
    stdin.write_all(b"\n").map_err(|err| err.to_string())?;
    stdin.flush().map_err(|err| err.to_string())
}

enum PromptEvent {
    Message(Value),
    Closed,
    Error(String),
}

struct PromptSink {
    tx: mpsc::Sender<PromptEvent>,
}

impl EventSink for PromptSink {
    fn ready(&self, _data: Value) {}

    fn message(&self, data: Value) {
        let _ = self.tx.send(PromptEvent::Message(data));
    }

    fn closed(&self) {
        let _ = self.tx.send(PromptEvent::Closed);
    }

    fn error(&self, _code: &str, message: &str) {
        let _ = self.tx.send(PromptEvent::Error(message.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::OnceLock;

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    struct ChannelSink {
        tx: mpsc::Sender<(String, Value)>,
    }

    impl EventSink for ChannelSink {
        fn ready(&self, data: Value) {
            let _ = self.tx.send(("ready".to_owned(), data));
        }
        fn message(&self, data: Value) {
            let _ = self.tx.send(("message".to_owned(), data));
        }
        fn closed(&self) {
            let _ = self.tx.send(("closed".to_owned(), Value::Null));
        }
        fn error(&self, _code: &str, message: &str) {
            let _ = self
                .tx
                .send(("error".to_owned(), Value::String(message.to_owned())));
        }
    }

    fn write_mock_renderer(path: &Path) {
        fs::write(
            path,
            r#"#!/usr/bin/env python3
import base64, json, sys
print(json.dumps({"type":"ready","screen":{"width":800,"height":600},"screens":[],"appearance":{"dark_mode":False},"cursor":{"x":0,"y":0},"cursorTip":None}), flush=True)
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "html":
        html = base64.b64decode(msg["html"]).decode("utf-8")
        print(json.dumps({"type":"ready","screen":{"width":800,"height":600},"screens":[],"appearance":{"dark_mode":False},"cursor":{"x":0,"y":0},"cursorTip":None}), flush=True)
        if "prompt" in html:
            print(json.dumps({"type":"message","data":{"ok":True,"via":"process"}}), flush=True)
    elif msg.get("type") == "url":
        print(json.dumps({"type":"ready","screen":{"width":800,"height":600},"screens":[],"appearance":{"dark_mode":False},"cursor":{"x":0,"y":0},"cursorTip":None}), flush=True)
    elif msg.get("type") == "eval":
        js = msg.get("js", "")
        if js.startswith("__emit:"):
            print(json.dumps({"type":"message","data": json.loads(js[len("__emit:"):])}), flush=True)
    elif msg.get("type") == "close":
        print(json.dumps({"type":"closed"}), flush=True)
        break
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn process_backend_open_update_and_prompt_work() {
        let _guard = env_lock().lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let renderer = dir.path().join("mock-renderer.py");
        write_mock_renderer(&renderer);

        let backend = ProcessBackend::new(&renderer);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink { tx });
        let mut window = backend
            .open(
                Source::Html {
                    html: "<html><body>test</body></html>".to_owned(),
                },
                WindowOptions::default(),
                sink,
            )
            .unwrap();

        let (event, _) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(event, "ready");

        window
            .update(&UpdatePatch {
                js: Some("__emit:{\"ok\":true}".to_owned()),
                ..UpdatePatch::default()
            })
            .unwrap();
        let (event, payload) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(event, "message");
        assert_eq!(payload["ok"], true);

        window.close().unwrap();
        let (event, _) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(event, "closed");

        let value = backend
            .prompt(
                Source::Html {
                    html: "<html><body>prompt</body></html>".to_owned(),
                },
                WindowOptions::default(),
            )
            .unwrap();
        assert_eq!(value.unwrap()["via"], "process");
    }
}
