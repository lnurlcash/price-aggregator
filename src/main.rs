//! lnurlcash price aggregator — polls BTC tickers from several exchanges on an
//! interval and serves cached, pre-serialised rates over HTTP.

mod api;
mod config;
mod exchanges;
mod overview;
mod state;

use std::{io::Read, io::Write, net::TcpStream, sync::Arc, time::Duration};

use chrono::Utc;
use tokio::{net::TcpListener, time::MissedTickBehavior};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::{api::AppState, config::Settings, exchanges::Fetcher, state::Snapshot, state::merge};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    // `price-aggregator healthcheck` — used by Docker HEALTHCHECK in a shell-less image.
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        std::process::exit(healthcheck());
    }

    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let settings = match Settings::from_env() {
        Ok(s) => s,
        Err(e) => {
            error!("configuration error: {e}");
            std::process::exit(2);
        }
    };

    // ring keeps the build C-only (no cmake) for static musl images. Its provider is
    // marked deprecated only for lacking post-quantum key exchange, which public
    // ticker data does not need.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    if provider.install_default().is_err() {
        error!("failed to install TLS crypto provider");
        std::process::exit(1);
    }

    // The workload is a handful of sockets; a small runtime keeps memory low.
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .expect("build tokio runtime");

    if let Err(e) = rt.block_on(run(settings)) {
        error!("{e}");
        std::process::exit(1);
    }
}

async fn run(settings: Settings) -> Result<(), Box<dyn std::error::Error>> {
    let currencies: Arc<[String]> = settings.currencies.clone().into();
    let fetcher = Fetcher::new(settings.exchanges.clone(), currencies.clone())?;
    let state = Arc::new(AppState::new(
        settings.currencies.clone(),
        settings.fetch_interval.as_secs(),
    ));

    let poller = tokio::spawn(price_loop(fetcher, state.clone(), settings.fetch_interval));

    let listener = TcpListener::bind(settings.addr).await?;
    info!(
        "listening on http://{} · currencies {} · every {}s",
        settings.addr,
        settings.currencies.join(","),
        settings.fetch_interval.as_secs()
    );
    axum::serve(listener, api::router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    poller.abort();
    info!("shut down");
    Ok(())
}

async fn price_loop(fetcher: Fetcher, state: Arc<AppState>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await; // first tick fires immediately
        let started = std::time::Instant::now();
        let fresh = fetcher.fetch_all().await;
        let prev = state.cache.load();
        let rates = merge(&state.currencies, fresh, prev.as_deref());
        let live = rates.iter().flat_map(|r| r.prices).flatten().count();
        state.cache.store(Snapshot::new(Utc::now(), rates));
        info!("rates updated in {:?} ({live} prices)", started.elapsed());
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

/// Minimal blocking HTTP/1.0 probe of `GET /health`; exit code 0 on 200.
fn healthcheck() -> i32 {
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(8000);
    let probe = || -> std::io::Result<bool> {
        let mut s =
            TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(3))?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
        let mut buf = [0u8; 16];
        let n = s.read(&mut buf)?;
        Ok(buf[..n].starts_with(b"HTTP/1.1 200") || buf[..n].starts_with(b"HTTP/1.0 200"))
    };
    match probe() {
        Ok(true) => 0,
        _ => 1,
    }
}
