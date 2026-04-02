use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use glimpse_host_ui::backend::{ProcessBackend, StubBackend};
use glimpse_host_ui::service::{ServiceOptions, run};

#[derive(Debug, Parser)]
#[command(name = "glimpse-host-ui")]
#[command(about = "Session-scoped Glimpse host UI service")]
struct Args {
    #[arg(long)]
    socket: PathBuf,
    #[arg(
        long,
        default_value_t = 30000,
        help = "Idle shutdown timeout in ms (0 disables idle shutdown)"
    )]
    idle_timeout_ms: u64,
    #[arg(long, default_value = "stub")]
    renderer: String,
    #[arg(long)]
    renderer_bin: Option<PathBuf>,
    #[arg(long, default_value = "info")]
    log_level: String,
}

fn main() {
    let args = Args::parse();
    let renderer = args.renderer.clone();
    let renderer_bin = args.renderer_bin.clone();
    let options = ServiceOptions {
        socket_path: args.socket,
        idle_timeout: Duration::from_millis(args.idle_timeout_ms),
        renderer: renderer.clone(),
        renderer_bin: renderer_bin.clone(),
        log_level: args.log_level,
    };

    let backend: Arc<dyn glimpse_host_ui::backend::Backend> = match renderer.as_str() {
        "process" | "glimpse" => {
            let Some(binary) = renderer_bin.or_else(|| {
                std::env::var("GLIMPSE_RENDERER_BIN")
                    .ok()
                    .map(PathBuf::from)
            }) else {
                eprintln!("glimpse-host-ui: --renderer-bin is required for renderer=process");
                std::process::exit(2);
            };
            Arc::new(ProcessBackend::new(binary))
        }
        _ => Arc::new(StubBackend::new()),
    };

    if let Err(err) = run(options, backend) {
        eprintln!("glimpse-host-ui: {err}");
        std::process::exit(1);
    }
}
