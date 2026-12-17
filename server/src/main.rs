use anyhow::Context;
use revit_downgrade_server::cleanup::{spawn_cleanup, wipe_jobs_dir};
use revit_downgrade_server::clock::{Clock, SystemClock};
use revit_downgrade_server::config::Config;
use revit_downgrade_server::desktop_reports::DesktopReportStore;
use revit_downgrade_server::engine::Engine;
use revit_downgrade_server::errors::ErrorLog;
use revit_downgrade_server::jobs::JobStore;
use revit_downgrade_server::reports::Reports;
use revit_downgrade_server::stats::{Stats, engine_build};
use revit_downgrade_server::worker::spawn_workers;
use revit_downgrade_server::{AppState, app};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// After a stop signal, open connections (a slow upload, a download) get this long to finish.
const CONNECTION_GRACE: Duration = Duration::from_secs(10);
/// Cancelled conversions get this long for their engine to exit and their files to go.
const WORKER_GRACE: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_target(false).init();
    if let Err(e) = run().await {
        tracing::error!("revit-downgrade-server: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let (state, listen) = build_app_state(config).await?;
    let store = state.store.clone();
    let listener = bind_listener(listen).await?;

    let stopping = CancellationToken::new();
    spawn_shutdown_listener(stopping.clone(), store.clone());
    serve_with_grace(listener, state, stopping).await?;
    wait_for_cancelled_workers(&store).await;
    tracing::info!("stopped");
    Ok(())
}

async fn bind_listener(listen: SocketAddr) -> anyhow::Result<tokio::net::TcpListener> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("could not listen on {listen}"))?;
    tracing::info!(%listen, "listening");
    Ok(listener)
}

async fn serve_with_grace(
    listener: tokio::net::TcpListener,
    state: AppState,
    stopping: CancellationToken,
) -> anyhow::Result<()> {
    let server = axum::serve(
        listener,
        app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stopping.clone().cancelled_owned());
    tokio::select! {
        r = server => r?,
        () = wait_connection_grace(&stopping) => {
            tracing::warn!("open connections did not finish in time");
        }
    }
    Ok(())
}

async fn wait_connection_grace(stopping: &CancellationToken) {
    stopping.cancelled().await;
    tokio::time::sleep(CONNECTION_GRACE).await;
}

async fn build_app_state(config: Config) -> anyhow::Result<(AppState, SocketAddr)> {
    // Jobs never survive a restart: start from an empty jobs directory.
    wipe_jobs_dir(&config.data).context("could not reset the jobs directory")?;
    std::fs::create_dir_all(config.data.join("reports"))
        .context("could not create the reports directory")?;

    let engine = Arc::new(Engine::new(config.engine.clone()));
    let pairs = engine.capabilities().await.map_err(|e| {
        anyhow::anyhow!("the conversion engine did not report its capabilities: {e:?}")
    })?;
    tracing::info!(pairs = pairs.len(), "engine ready");

    let clock = Arc::new(SystemClock);
    let build = engine_build(&config.engine);
    let stats =
        Arc::new(Stats::open(config.data.join("stats"), clock.now()).with_engine_build(build));
    let store = Arc::new(
        JobStore::new(config.data.clone(), clock.clone()).with_disk_budget(config.disk_budget),
    );
    let reports = Arc::new(Reports::new(config.data.join("reports")));
    let desktop_reports = Arc::new(DesktopReportStore::new(
        config.data.join("desktop-reports-staging"),
    ));
    let errors = Arc::new(ErrorLog::new(config.data.join("errors")));
    let engine_version = Arc::new(engine.version().await);
    spawn_workers(
        config.workers,
        store.clone(),
        engine.clone(),
        stats.clone(),
        reports.clone(),
        errors.clone(),
        engine_version.clone(),
    );
    spawn_cleanup(
        store.clone(),
        reports.clone(),
        desktop_reports.clone(),
        stats.clone(),
        errors.clone(),
        clock.clone(),
    );

    let listen = config.listen;
    let state = AppState {
        store,
        engine,
        config: Arc::new(config),
        pairs: Arc::new(pairs),
        clock,
        reports,
        desktop_reports,
        stats,
        errors,
        engine_version,
    };
    Ok((state, listen))
}

fn spawn_shutdown_listener(stopping: CancellationToken, store: Arc<JobStore>) {
    tokio::spawn(async move {
        stop_signal().await;
        tracing::info!("stopping: cancelling unfinished jobs");
        store.lifecycle().cancel_all();
        stopping.cancel();
    });
}

async fn wait_for_cancelled_workers(store: &JobStore) {
    let deadline = tokio::time::Instant::now() + WORKER_GRACE;
    while store.lifecycle().has_cancelled_running() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Resolves on Ctrl-C, or on SIGTERM on Unix (what `docker stop` sends).
async fn stop_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = term => {}
    }
}
