//! MCP server for hermit: serves the `hermit-agent` tools over the Model
//! Context Protocol, on stdio or on a loopback HTTP endpoint.
//!
//! The crate holds no browser logic. It parses arguments ([`config`]), speaks
//! JSON-RPC ([`rpc`]), carries it over a transport ([`stdio`], [`http`]) and
//! starts or attaches to the browser ([`session`]). See `docs/mcp.md`.

use std::io;
use std::sync::Arc;

pub mod base64;
pub mod config;
pub mod http;
pub mod rpc;
pub mod session;
pub mod stdio;

use config::{Config, Transport};
use hermit_agent::ToolOptions;
use rpc::Server;

/// Serves MCP until the transport ends or SIGINT/SIGTERM arrives, then stops
/// the helper this process started, if any.
///
/// # Errors
///
/// Returns the I/O error when the HTTP port cannot be bound or accepting fails.
pub async fn run(config: Config) -> io::Result<()> {
    let server = Arc::new(Server::configured(
        config.source,
        config.tools,
        ToolOptions {
            download_dir: config.download_dir,
            record_dir: config.record_dir,
            ..ToolOptions::default()
        },
    ));
    let result = tokio::select! {
        result = serve_transport(Arc::clone(&server), config.transport) => result,
        () = termination() => Ok(()),
    };
    server.shutdown().await;
    result
}

/// Runs the chosen transport to its end.
async fn serve_transport(server: Arc<Server>, transport: Transport) -> io::Result<()> {
    match transport {
        Transport::Stdio => {
            stdio::serve(server, io::BufReader::new(io::stdin()), io::stdout()).await;
            Ok(())
        }
        Transport::Http(port) => {
            let listener = http::bind(port).await?;
            eprintln!(
                "hermit-mcp: listening on http://{}{}",
                listener.local_addr()?,
                http::ENDPOINT
            );
            http::serve(server, listener).await
        }
    }
}

/// Completes when the process receives SIGINT or SIGTERM.
#[cfg(unix)]
async fn termination() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

/// Completes when the process receives Ctrl-C.
#[cfg(not(unix))]
async fn termination() {
    let _ = tokio::signal::ctrl_c().await;
}
