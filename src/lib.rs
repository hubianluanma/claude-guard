mod config;
mod guard;
mod jsonrewrite;
mod log;
mod proxy;

use std::sync::Arc;

use tokio::net::TcpListener;

use crate::config::{bind_addr, parse_cli, usage, Cli};
use crate::guard::WordGuard;
use crate::proxy::Proxy;

pub async fn run() -> Result<(), String> {
    let settings = match parse_cli()? {
        Cli::Help => {
            println!("{}", usage());
            return Ok(());
        }
        Cli::Run(settings) => settings,
    };

    let guard = WordGuard::from_file(
        &settings.words_path,
        settings.case_sensitive,
        settings.word_boundary,
    )?;
    log::info(&format!(
        "loaded {} sensitive words ({}); placeholder format ⟦SGN⟧",
        guard.len(),
        settings.words_path.display()
    ));
    if settings.case_sensitive {
        log::info("case-sensitive matching enabled");
    }
    if !settings.word_boundary {
        log::info("English word-boundary matching disabled");
    }
    if !is_loopback(&settings.host) {
        log::warn(&format!(
            "listen address {} is not loopback; do not expose this to the public internet",
            settings.host
        ));
    }

    let addr = bind_addr(&settings.host, settings.port);
    let listener = TcpListener::bind(&addr)
        .await
        .map_err(|err| format!("failed to listen on {addr}: {err}"))?;
    let local = listener
        .local_addr()
        .map_err(|err| format!("failed to read listen address: {err}"))?;
    log::info(&format!(
        "listening on http://{local}  →  upstream {}",
        settings.upstream
    ));

    let proxy = Proxy::new(settings.upstream, Arc::new(guard))?;
    let app = proxy::router(proxy);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|err| format!("server exited: {err}"))?;
    Ok(())
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
    log::info("shutting down");
}
