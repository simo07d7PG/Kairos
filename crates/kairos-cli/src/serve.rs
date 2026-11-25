//! `kairos serve`: runs the web UI and API server.

use std::{future::Future, process::ExitCode};

use anyhow::Context;
use kairos_core::Config;
use kairos_server::{Access, Listen};

pub fn run(
    config: Config,
    config_file: Option<std::path::PathBuf>,
    open: bool,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start async runtime")?;
    runtime.block_on(async {
        kairos_core::catalog::spawn_refresh(&config);
        let server = kairos_server::start_with(
            &config,
            config_file,
            Listen::Address(config.server.bind),
            Access::Persistent,
            None,
        )
        .await?;
        let toolbox = server.state().tasks().toolbox();
        if let Some(connections) = &toolbox.mcp {
            for server in connections.hub().status() {
                match server.result() {
                    Ok(tools) => println!("MCP server {}: {tools} tools", server.name),
                    // Servers that are still starting show up in the window once they are up.
                    Err(error) => println!("MCP server {}: {error}", server.name),
                }
            }
        }
        if toolbox.desktop.is_some() {
            println!("Screen control is on. Press Ctrl+Alt+Esc to stop it at any time.");
        }
        let url = server.url().to_owned();
        println!("Kairos is running. Open this link in your browser (it includes your access token and a guard secret that is never written to disk):\n\n  {url}\n");
        if let Some(addr) = server.state().remote().listening() {
            println!(
                "Remote access is on at {addr}. Pair a phone in Settings > 원격 접속 (the PC's own window)."
            );
        }
        println!("Press Ctrl+C to stop. Running tasks are stopped too.");
        if open {
            open_browser(&url);
        }
        server.run_until(shutdown).await
    })?;
    tracing::info!("server stopped");
    Ok(ExitCode::SUCCESS)
}

fn open_browser(url: &str) {
    let result = if cfg!(windows) {
        // `start` treats the first quoted argument as a window title.
        std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };
    if let Err(error) = result {
        tracing::warn!(%error, "cannot open the browser");
    }
}
