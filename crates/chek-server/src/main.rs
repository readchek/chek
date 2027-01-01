//! The Chek library server.

mod admin;
mod annotations;
mod api;
mod app;
mod auth;
mod browse;
mod commands;
mod comments;
mod config;
mod content_ratings;
mod edits;
mod extensions;
mod installs;
mod kept;
mod limit;
mod mcp;
mod oauth;
mod oidc;
mod opds;
mod progress;
mod rejections;
mod releases;
mod remote;
mod restore;
mod source_libraries;
mod telemetry;
mod upload;
mod verification;
mod web;

#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use axum::serve::ListenerExt;
use chek_catalog::{Catalog, LibraryKind};
use chek_library::ScanOptions;
use tracing::{error, info, warn};

use crate::config::Config;

fn main() -> ExitCode {
    if let Some(result) = extension_worker() {
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    commands::run(&args).unwrap_or_else(server_main)
}

/// The extension host starts this same binary again for work it keeps out of
/// the server's process.
fn extension_worker() -> Option<Result<(), Box<dyn std::error::Error>>> {
    match std::env::args_os().nth(1)?.to_str()? {
        "--extension-image-worker" => Some(chek_sources::image_worker().map_err(Into::into)),
        "--extension-browser-worker" => Some(match std::env::args_os().nth(2) {
            Some(executable) => {
                chek_sources::browser_worker(Path::new(&executable)).map_err(Into::into)
            }
            None => Err("browser executable is missing".into()),
        }),
        _ => None,
    }
}

#[tokio::main]
async fn server_main() -> ExitCode {
    let telemetry = match telemetry::init() {
        Ok(telemetry) => telemetry,
        Err(e) => {
            eprintln!("could not set up logging: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = run().await;
    if let Err(e) = &result {
        error!("server stopped: {e}");
    }
    telemetry.shutdown();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::from_env()?;
    config::warn_about_unknown_settings(&config.oidc_providers);
    prepare_data_dir(&config.data_dir)?;
    let catalog = Arc::new(Catalog::open(&config.data_dir.join("chek.db"))?);
    let interrupted = catalog.reset_interrupted_scans()?;
    if interrupted > 0 {
        warn!(
            interrupted,
            "marked scans interrupted by the last shutdown as failed"
        );
    }

    let state = api::AppState {
        catalog,
        scan: ScanOptions {
            workers: config.scan_workers,
            covers_dir: config.data_dir.join("covers"),
            http: chek_library::http_client()?,
        },
        setup_token: Arc::default(),
        basic_auth_cache: Arc::default(),
        password_limiter: Arc::default(),
        trusted_proxies: Arc::new(config.trusted_proxies),
        client_ip_header: config.client_ip_header,
        max_upload_bytes: config.max_upload_bytes,
        restores: Arc::default(),
        extensions: Arc::new(chek_sources::Extensions::new(
            config.data_dir.join("extensions"),
            &chek_sources::Options {
                outbound_proxy: config.outbound_proxy,
                image_cache_bytes: config.extension_image_cache_mb.saturating_mul(1 << 20),
                browser_solver: config.browser_solver,
                browser_executable: config.browser_executable,
                browser_args: config.browser_args,
                browser_native: config.browser_native,
                worker_executable: Some(std::env::current_exe()?),
            },
        )?),
        progress_writes: remote::progress_writer(chek_library::http_client()?),
        oidc: Arc::new(oidc::Oidc::new(
            config.public_url.clone(),
            config.oidc_providers,
            config.oidc_redirects,
        )),
        demo_users: Arc::new(config.demo_users),
        chapter_lists: Arc::default(),
        comment_pages: Arc::default(),
        web_origins: Arc::new(config.web_origins),
        web_links: Arc::default(),
        web_dir: config.web_dir,
        public_url: config.public_url,
        oauth: Arc::default(),
    };
    if let Some(callback) = state.oidc.callback_url() {
        info!(%callback, "sign-in providers send people back to this address; register it with each provider");
    }
    let address = match &state.public_url {
        Some(url) => url.as_str().trim_end_matches('/').to_owned(),
        None if config.bind.ip().is_loopback() || config.bind.ip().is_unspecified() => {
            format!("http://localhost:{}", config.bind.port())
        }
        None => format!("http://{}", config.bind),
    };
    auth::prepare_setup(&state, config.setup_token, &address).await?;
    // Unchanged files are skipped by size and modification time, so this is
    // cheap, and it catches whatever changed while the server was down.
    // Sources are synced the same way, and then on a timer, since nothing
    // tells Chek when a source changes.
    api::scan_all_libraries(&state).await?;
    if config.source_sync_minutes > 0 {
        api::scan_every(
            state.clone(),
            LibraryKind::Source,
            std::time::Duration::from_secs(config.source_sync_minutes * 60),
        );
    }
    // Folders are walked again on a timer too, so files added while the
    // server runs show up without a restart or a click.
    if config.folder_scan_minutes > 0 {
        api::scan_every(
            state.clone(),
            LibraryKind::Folder,
            std::time::Duration::from_secs(config.folder_scan_minutes * 60),
        );
    }
    extensions::refresh_repositories_every(state.clone(), extensions::REFRESH_EVERY);
    let app = api::router(state);

    // Without TCP_NODELAY, small responses wait on Nagle's algorithm and
    // delayed ACKs; the latency spike measured p99 at 84 ms instead of 50.
    let listener = tokio::net::TcpListener::bind(config.bind)
        .await
        .map_err(|e| {
            format!(
                "can't listen on {}: {e}; set CHEK_BIND to a free address and port",
                config.bind
            )
        })?
        .tap_io(|tcp| {
            if let Err(e) = tcp.set_nodelay(true) {
                warn!(error = %e, "could not set TCP_NODELAY");
            }
        });
    info!(address = %config.bind, data_dir = %config.data_dir.display(), "listening");
    // Connection addresses let sign-in limit password guesses per client.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

/// Makes the data folder and checks it can be written to, since SQLite only
/// says it can't open the file.
fn prepare_data_dir(dir: &Path) -> Result<(), String> {
    let probe = dir.join(".chek-write-test");
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&probe, []))
        .and_then(|()| std::fs::remove_file(&probe))
        .map_err(|e| {
            format!(
                "can't write to the data folder {}: {e}; give the user the server runs as \
                 write access to it (uid 10001 in the Docker image), or set CHEK_DATA_DIR \
                 to another folder",
                dir.display()
            )
        })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}
