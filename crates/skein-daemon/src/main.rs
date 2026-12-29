//! `skein-daemon` foreground process entrypoint.

use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use skein_daemon::{DaemonConfig, spawn_daemon};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "skein-daemon",
    version,
    about = "Skein local SSH manager daemon (foreground)"
)]
struct Args {
    /// Override the Skein data directory (SQLite, IPC token, runtime files).
    #[arg(long, env = "SKEIN_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Override the IPC endpoint (Unix socket, Windows pipe, or tcp://127.0.0.1:<port>).
    #[arg(long, env = "SKEIN_IPC_ENDPOINT")]
    ipc: Option<String>,
    /// Log filter (default: "info"), e.g. "info" or "skein_daemon=debug".
    #[arg(long, env = "SKEIN_LOG")]
    log: Option<String>,
    /// Log encoding for collectors or humans.
    #[arg(long, value_enum, default_value_t = LogFormat::Text)]
    log_format: LogFormat,
    /// Local Prometheus metrics listen address (default: 127.0.0.1:9187; loopback only; `off` disables).
    #[arg(long, env = "SKEIN_DAEMON_METRICS_LISTEN")]
    metrics_listen: Option<String>,
}

fn legacy_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn init_tracing(filter: &str, format: LogFormat) -> Result<(), String> {
    let env_filter = EnvFilter::try_new(filter)
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new("info"));
    match format {
        LogFormat::Json => tracing_subscriber::registry()
            .with(env_filter)
            .with(skein_daemon::diagnostics::LogCaptureLayer)
            .with(
                tracing_subscriber::fmt::layer()
                    .json()
                    .with_writer(std::io::stderr),
            )
            .try_init()
            .map_err(|error| error.to_string()),
        LogFormat::Text => tracing_subscriber::registry()
            .with(env_filter)
            .with(skein_daemon::diagnostics::LogCaptureLayer)
            .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
            .try_init()
            .map_err(|error| error.to_string()),
    }
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let log = args
        .log
        .filter(|value| !value.trim().is_empty())
        .or_else(|| legacy_env("VELA_LOG"))
        .unwrap_or_else(|| "info".to_owned());
    if let Err(error) = init_tracing(&log, args.log_format) {
        eprintln!("failed to initialize logging: {error}");
        std::process::exit(1);
    }

    let mut config = match DaemonConfig::resolve(args.data_dir.as_deref(), args.ipc.as_deref()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("error[{}]: {}", error.code, error.message);
            std::process::exit(error.code.exit_code());
        }
    };
    let metrics_listen = args
        .metrics_listen
        .filter(|value| !value.trim().is_empty())
        .or_else(|| legacy_env("VELA_DAEMON_METRICS_LISTEN"))
        .unwrap_or_else(|| "127.0.0.1:9187".to_owned());
    config.metrics_listen = match metrics_listen.trim().to_ascii_lowercase().as_str() {
        "" | "off" | "none" | "disabled" => None,
        _ => Some(metrics_listen.trim().to_owned()),
    };

    let daemon = match spawn_daemon(config).await {
        Ok(daemon) => daemon,
        Err(error) => {
            tracing::error!(code = %error.code, message = %error.message, "failed to start daemon");
            eprintln!("error[{}]: {}", error.code, error.message);
            std::process::exit(error.code.exit_code());
        }
    };

    wait_for_shutdown_signal().await;
    tracing::info!("shutdown signal received");
    if let Err(error) = daemon.shutdown().await {
        tracing::error!(code = %error.code, message = %error.message, "daemon shutdown failed");
        std::process::exit(1);
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
