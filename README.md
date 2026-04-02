# glimpse_host_ui

`glimpse_host_ui` is a small host-side service for opening Glimpse windows on behalf of sandboxed clients.

It speaks a simple JSON-lines protocol over a Unix socket and delegates rendering to either:

- a real Glimpse renderer process (`renderer=process`)
- a stub backend for tests

This repo is intended to pair with [agent-sandbox](https://github.com/thomaspeklak/agent-sandbox), where AGS starts one host UI service per session, mounts the socket into the sandbox, and lets sandboxed code talk to the host-owned renderer through a shim.

## What it does

- accepts sandbox/client connections over a Unix socket
- supports `hello`, `open`, `prompt`, `update`, and `close`
- forwards window events like `window.ready`, `window.message`, and `window.closed`
- launches the native Glimpse renderer as a subprocess when using the process backend
- optionally shuts down after an idle timeout
- treats `--idle-timeout-ms 0` as **disabled** (keep the service alive for the session)

## Build

```bash
cargo build --release
```

## Run

```bash
target/release/glimpse_host_ui \
  --socket /tmp/host-ui.sock \
  --renderer process \
  --renderer-bin /path/to/glimpse \
  --idle-timeout-ms 0
```

Key flags:

- `--socket`: Unix socket path to listen on
- `--renderer`: `process` or `stub`
- `--renderer-bin`: path to the Glimpse renderer binary when using `process`
- `--idle-timeout-ms`: idle shutdown timeout in milliseconds; `0` disables idle shutdown
- `--log-level`: log verbosity label passed through for diagnostics

## agent-sandbox integration

In [agent-sandbox](https://github.com/thomaspeklak/agent-sandbox), this service is used as the host-side bridge for sandboxed Glimpse usage:

- AGS starts `glimpse_host_ui` on the host
- AGS mounts the per-session socket into the container, typically at `/run/ags-host-ui/host-ui.sock`
- sandboxed Glimpse calls are redirected to that socket-backed bridge
- the actual window is still owned and rendered on the host

That lets sandboxed agents open UI without giving the sandbox direct control over the host renderer process.

## Protocol sketch

Requests are JSON lines sent over the Unix socket:

```json
{"v":1,"kind":"request","id":"req_1","method":"hello","params":{"client_name":"demo","client_version":"0.1.0","protocol_min":1,"protocol_max":1}}
```

Typical flow:

1. `hello`
2. `open` or `prompt`
3. receive events such as `window.ready` / `window.message`
4. `update` or `close`

See `src/protocol.rs` and `src/service.rs` for the protocol types and server behavior.

## Development

Run tests with:

```bash
cargo test
```

## License

MIT. See [LICENSE](./LICENSE).
