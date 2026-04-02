use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::backend::{Backend, EventSink, WindowHandle};
use crate::protocol::{
    CloseParams, EventEnvelope, HelloParams, OpenParams, PROTOCOL_VERSION, PromptParams,
    RequestEnvelope, ResponseEnvelope, Source, UpdateParams, WindowOptions,
};

const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_HTML_BYTES: usize = 512 * 1024;
const MAX_JS_BYTES: usize = 128 * 1024;
const MAX_TITLE_BYTES: usize = 1024;
const MAX_WINDOWS_PER_CONNECTION: usize = 16;

#[derive(Debug, Clone)]
pub struct ServiceOptions {
    pub socket_path: PathBuf,
    pub idle_timeout: Duration,
    pub renderer: String,
    pub renderer_bin: Option<PathBuf>,
    pub log_level: String,
}

struct ServiceState {
    backend: Arc<dyn Backend>,
    next_window_id: AtomicU64,
    active_connections: AtomicUsize,
    open_windows: AtomicUsize,
    shutdown: AtomicBool,
}

impl ServiceState {
    fn new(backend: Arc<dyn Backend>) -> Self {
        Self {
            backend,
            next_window_id: AtomicU64::new(1),
            active_connections: AtomicUsize::new(0),
            open_windows: AtomicUsize::new(0),
            shutdown: AtomicBool::new(false),
        }
    }
}

fn idle_shutdown_enabled(idle_timeout: Duration) -> bool {
    !idle_timeout.is_zero()
}

pub fn run(options: ServiceOptions, backend: Arc<dyn Backend>) -> io::Result<()> {
    if let Some(parent) = options.socket_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if options.socket_path.exists() {
        let _ = fs::remove_file(&options.socket_path);
    }

    let listener = UnixListener::bind(&options.socket_path)?;
    listener.set_nonblocking(true)?;
    eprintln!(
        "[glimpse_host_ui] listening on {} (renderer={}, log_level={})",
        options.socket_path.display(),
        options.renderer,
        options.log_level
    );
    if let Some(bin) = &options.renderer_bin {
        eprintln!("[glimpse_host_ui] renderer_bin={}", bin.display());
    }

    let idle_timeout_enabled = idle_shutdown_enabled(options.idle_timeout);
    let state = Arc::new(ServiceState::new(backend));
    let mut had_client = false;
    let mut idle_since = None;

    loop {
        if state.shutdown.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                had_client = true;
                idle_since = None;
                let state = Arc::clone(&state);
                thread::spawn(move || {
                    let _ = handle_client(stream, state);
                });
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if idle_timeout_enabled
                    && had_client
                    && state.active_connections.load(Ordering::SeqCst) == 0
                    && state.open_windows.load(Ordering::SeqCst) == 0
                {
                    let since = idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= options.idle_timeout {
                        break;
                    }
                } else {
                    idle_since = None;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => return Err(err),
        }
    }

    let _ = fs::remove_file(&options.socket_path);
    Ok(())
}

fn handle_client(stream: UnixStream, state: Arc<ServiceState>) -> io::Result<()> {
    state.active_connections.fetch_add(1, Ordering::SeqCst);
    let read_stream = stream.try_clone()?;
    let writer = Arc::new(Mutex::new(stream));
    let mut reader = BufReader::new(read_stream);
    let mut hello_done = false;
    let mut windows: HashMap<String, Box<dyn WindowHandle>> = HashMap::new();

    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            break;
        }
        let req: RequestEnvelope = match serde_json::from_str(line.trim()) {
            Ok(req) => req,
            Err(err) => {
                let resp = ResponseEnvelope::err("invalid", "invalid_request", err.to_string());
                let _ = write_json(&writer, &resp);
                continue;
            }
        };

        if req.v != PROTOCOL_VERSION {
            let resp =
                ResponseEnvelope::err(req.id, "version_mismatch", "protocol version mismatch");
            let _ = write_json(&writer, &resp);
            break;
        }
        if req.kind != "request" {
            let resp = ResponseEnvelope::err(req.id, "invalid_request", "kind must be request");
            let _ = write_json(&writer, &resp);
            continue;
        }
        if !hello_done && req.method != "hello" {
            let resp = ResponseEnvelope::err(req.id, "invalid_request", "hello must be sent first");
            let _ = write_json(&writer, &resp);
            continue;
        }

        let response = match req.method.as_str() {
            "hello" => {
                let params: HelloParams = parse_params(req.params)?;
                if params.protocol_min > PROTOCOL_VERSION || params.protocol_max < PROTOCOL_VERSION
                {
                    ResponseEnvelope::err(req.id, "version_mismatch", "protocol range mismatch")
                } else {
                    hello_done = true;
                    let caps = state.backend.capabilities();
                    ResponseEnvelope::ok(
                        req.id,
                        json!({
                            "protocol_version": PROTOCOL_VERSION,
                            "server_name": "glimpse_host_ui",
                            "server_version": env!("CARGO_PKG_VERSION"),
                            "capabilities": {
                                "prompt": caps.prompt,
                                "follow_cursor": caps.follow_cursor,
                                "platform": caps.platform,
                            }
                        }),
                    )
                }
            }
            "open" => {
                if windows.len() >= MAX_WINDOWS_PER_CONNECTION {
                    ResponseEnvelope::err(
                        req.id,
                        "payload_too_large",
                        "too many open windows on this connection",
                    )
                } else {
                    let params: OpenParams = parse_params(req.params)?;
                    if let Err(resp) =
                        validate_source_and_options(&params.source, &params.options, &req.id)
                    {
                        *resp
                    } else {
                        let window_id = format!(
                            "win_{}",
                            state.next_window_id.fetch_add(1, Ordering::SeqCst)
                        );
                        let sink = Arc::new(ConnectionSink {
                            writer: Arc::clone(&writer),
                            window_id: window_id.clone(),
                        });
                        match state.backend.open(params.source, params.options, sink) {
                            Ok(handle) => {
                                windows.insert(window_id.clone(), handle);
                                state.open_windows.fetch_add(1, Ordering::SeqCst);
                                ResponseEnvelope::ok(req.id, json!({ "window_id": window_id }))
                            }
                            Err(err) => ResponseEnvelope::err(req.id, "renderer_unavailable", err),
                        }
                    }
                }
            }
            "prompt" => {
                let params: PromptParams = parse_params(req.params)?;
                if let Err(resp) =
                    validate_source_and_options(&params.source, &params.options, &req.id)
                {
                    *resp
                } else {
                    match state.backend.prompt(params.source, params.options) {
                        Ok(value) => ResponseEnvelope::ok(req.id, json!({ "value": value })),
                        Err(err) => ResponseEnvelope::err(req.id, "renderer_unavailable", err),
                    }
                }
            }
            "update" => {
                let params: UpdateParams = parse_params(req.params)?;
                if let Some(window) = windows.get_mut(&params.window_id) {
                    if let Some(js) = &params.patch.js
                        && js.len() > MAX_JS_BYTES
                    {
                        ResponseEnvelope::err(req.id, "payload_too_large", "js exceeds limit")
                    } else if let Some(html) = &params.patch.html
                        && html.len() > MAX_HTML_BYTES
                    {
                        ResponseEnvelope::err(req.id, "payload_too_large", "html exceeds limit")
                    } else if let Some(url) = &params.patch.url
                        && url.is_empty()
                    {
                        ResponseEnvelope::err(req.id, "invalid_request", "url must not be empty")
                    } else {
                        match window.update(&params.patch) {
                            Ok(()) => ResponseEnvelope::ok(req.id, json!({ "accepted": true })),
                            Err(err) => ResponseEnvelope::err(req.id, "internal_error", err),
                        }
                    }
                } else {
                    ResponseEnvelope::err(req.id, "window_not_found", "window not found")
                }
            }
            "close" => {
                let params: CloseParams = parse_params(req.params)?;
                if let Some(mut window) = windows.remove(&params.window_id) {
                    let _ = window.close();
                    state.open_windows.fetch_sub(1, Ordering::SeqCst);
                    ResponseEnvelope::ok(req.id, json!({ "accepted": true }))
                } else {
                    ResponseEnvelope::err(req.id, "window_not_found", "window not found")
                }
            }
            _ => ResponseEnvelope::err(req.id, "unknown_method", "unknown method"),
        };
        write_json(&writer, &response)?;
    }

    for (_window_id, mut window) in windows {
        let _ = window.close();
        state.open_windows.fetch_sub(1, Ordering::SeqCst);
    }
    state.active_connections.fetch_sub(1, Ordering::SeqCst);
    Ok(())
}

fn parse_params<T: DeserializeOwned>(value: Value) -> io::Result<T> {
    serde_json::from_value(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn write_json<T: serde::Serialize>(writer: &Arc<Mutex<UnixStream>>, value: &T) -> io::Result<()> {
    let line = serde_json::to_string(value).map_err(io::Error::other)?;
    let mut guard = writer.lock().unwrap();
    guard.write_all(line.as_bytes())?;
    guard.write_all(b"\n")?;
    guard.flush()
}

fn validate_source_and_options(
    source: &Source,
    options: &WindowOptions,
    request_id: &str,
) -> Result<(), Box<ResponseEnvelope>> {
    match source {
        Source::Html { html } if html.len() > MAX_HTML_BYTES => {
            return Err(Box::new(ResponseEnvelope::err(
                request_id,
                "payload_too_large",
                "html exceeds limit",
            )));
        }
        Source::Url { url } if url.is_empty() => {
            return Err(Box::new(ResponseEnvelope::err(
                request_id,
                "invalid_request",
                "url must not be empty",
            )));
        }
        _ => {}
    }
    if let Some(title) = &options.title
        && title.len() > MAX_TITLE_BYTES
    {
        return Err(Box::new(ResponseEnvelope::err(
            request_id,
            "payload_too_large",
            "title exceeds limit",
        )));
    }
    Ok(())
}

struct ConnectionSink {
    writer: Arc<Mutex<UnixStream>>,
    window_id: String,
}

impl EventSink for ConnectionSink {
    fn ready(&self, data: Value) {
        let _ = write_json(
            &self.writer,
            &EventEnvelope::new("window.ready", self.window_id.clone(), data),
        );
    }

    fn message(&self, data: Value) {
        let _ = write_json(
            &self.writer,
            &EventEnvelope::new("window.message", self.window_id.clone(), data),
        );
    }

    fn closed(&self) {
        let _ = write_json(
            &self.writer,
            &EventEnvelope::new("window.closed", self.window_id.clone(), json!({})),
        );
    }

    fn error(&self, code: &str, message: &str) {
        let _ = write_json(
            &self.writer,
            &EventEnvelope::new(
                "window.error",
                self.window_id.clone(),
                json!({ "code": code, "message": message }),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::StubBackend;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::path::Path;

    fn start_test_service(socket_path: &Path) -> thread::JoinHandle<()> {
        let options = ServiceOptions {
            socket_path: socket_path.to_path_buf(),
            idle_timeout: Duration::from_millis(200),
            renderer: "stub".to_owned(),
            renderer_bin: None,
            log_level: "debug".to_owned(),
        };
        let backend = Arc::new(StubBackend::new());
        thread::spawn(move || {
            run(options, backend).unwrap();
        })
    }

    fn wait_for_socket(path: &Path) {
        for _ in 0..50 {
            if path.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("socket was not created: {}", path.display());
    }

    #[test]
    fn zero_idle_timeout_disables_idle_shutdown() {
        assert!(!idle_shutdown_enabled(Duration::ZERO));
        assert!(idle_shutdown_enabled(Duration::from_millis(1)));
    }

    #[test]
    fn hello_open_update_and_close_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("host-ui.sock");
        let handle = start_test_service(&socket_path);
        wait_for_socket(&socket_path);

        let mut stream = UnixStream::connect(&socket_path).unwrap();
        let read_stream = stream.try_clone().unwrap();
        let mut reader = BufReader::new(read_stream);

        writeln!(
            stream,
            "{}",
            serde_json::json!({
                "v": 1,
                "kind": "request",
                "id": "req1",
                "method": "hello",
                "params": {
                    "client_name": "test",
                    "client_version": "0.1.0",
                    "protocol_min": 1,
                    "protocol_max": 1
                }
            })
        )
        .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let hello: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(hello["ok"], true);

        writeln!(
            stream,
            "{}",
            serde_json::json!({
                "v": 1,
                "kind": "request",
                "id": "req2",
                "method": "open",
                "params": {
                    "source": { "kind": "html", "html": "<html></html>" },
                    "options": { "title": "Test" }
                }
            })
        )
        .unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let open: Value = serde_json::from_str(line.trim()).unwrap();
        let window_id = open["result"]["window_id"].as_str().unwrap().to_owned();
        assert!(!window_id.is_empty());

        line.clear();
        reader.read_line(&mut line).unwrap();
        let event: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(event["event"], "window.ready");

        writeln!(
            stream,
            "{}",
            serde_json::json!({
                "v": 1,
                "kind": "request",
                "id": "req3",
                "method": "update",
                "params": {
                    "window_id": window_id,
                    "patch": { "js": "__emit:{\"ok\":true}" }
                }
            })
        )
        .unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let update: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(update["ok"], true);

        line.clear();
        reader.read_line(&mut line).unwrap();
        let message: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(message["event"], "window.message");
        assert_eq!(message["data"]["ok"], true);

        writeln!(
            stream,
            "{}",
            serde_json::json!({
                "v": 1,
                "kind": "request",
                "id": "req4",
                "method": "close",
                "params": {
                    "window_id": open["result"]["window_id"]
                }
            })
        )
        .unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();
        let close: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(close["ok"], true);

        line.clear();
        reader.read_line(&mut line).unwrap();
        let closed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(closed["event"], "window.closed");

        drop(reader);
        drop(stream);
        handle.join().unwrap();
    }
}
