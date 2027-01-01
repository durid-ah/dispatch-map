use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use dispatch_consumer::config::Config;
use dispatch_consumer::db;
use dispatch_consumer::geocoder::NominatimClient;
use dispatch_consumer::outbox;
use dispatch_consumer::parser::parse_active_calls;
use dispatch_consumer::processor::process_grouped_events_with_sync;
use dispatch_consumer::scraper::ScraperClient;
use dispatch_consumer::sync_worker::{self, IngestClient};
use sqlx::PgPool;
use tokio::sync::{Notify, watch};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();

    let config = Config::from_env().context("failed to load consumer configuration")?;
    let poll_interval = Duration::from_secs(config.poll_interval_seconds);

    let sync_enabled = config.sync.is_some();
    let sync_mode = if sync_enabled { "enabled" } else { "disabled" };
    let ingest_url = config
        .sync
        .as_ref()
        .map(|s| s.ingest_url.as_str())
        .unwrap_or("none");

    info!(
        source_url = %config.active_calls_url,
        nominatim_url = %config.nominatim_url,
        geocode_city = %config.geocode_city,
        poll_interval_seconds = config.poll_interval_seconds,
        sync_mode = %sync_mode,
        ingest_url = %ingest_url,
        "Starting Richmond active calls consumer"
    );

    let pool = db::create_pool(&config.db_url)
        .await
        .context("failed to connect to PostgreSQL")?;

    let (sync_notify, shutdown_tx, sync_handle) = if let Some(sync_cfg) = &config.sync {
        outbox::ensure_schema(&pool)
            .await
            .context("failed to initialize sync_outbox schema")?;
        let client = IngestClient::new(
            &sync_cfg.ingest_url,
            sync_cfg.api_key.clone(),
            &config.user_agent,
        )
        .context("failed to build cloud ingest HTTP client")?;
        let notify = Arc::new(Notify::new());
        let (tx, rx) = watch::channel(false);
        let handle = tokio::spawn(sync_worker::run(
            pool.clone(),
            client,
            Arc::clone(&notify),
            rx,
        ));
        (Some(notify), Some(tx), Some(handle))
    } else {
        (None, None, None)
    };

    let scraper = ScraperClient::new(&config.active_calls_url, &config.user_agent)
        .context("failed to build scraper HTTP client")?;
    let geocoder = NominatimClient::new(
        &config.nominatim_url,
        &config.geocode_city,
        &config.user_agent,
    )
    .context("failed to build Nominatim HTTP client")?;

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        poll_once(
            &pool,
            &scraper,
            &geocoder,
            sync_enabled,
            sync_notify.as_deref(),
        )
        .await;

        tokio::select! {
            _ = tokio::time::sleep(poll_interval) => {}
            _ = &mut shutdown => {
                info!("Shutdown signal received, stopping consumer");
                break;
            }
        }
    }

    if let Some(tx) = shutdown_tx {
        let _ = tx.send(true);
    }
    if let Some(handle) = sync_handle
        && tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .is_err()
    {
        warn!("Timed out waiting for sync_outbox drain worker to stop");
    }

    pool.close().await;
    info!("Consumer stopped cleanly");
    Ok(())
}

async fn poll_once(
    pool: &PgPool,
    scraper: &ScraperClient,
    geocoder: &NominatimClient,
    enqueue_outbox: bool,
    sync_notify: Option<&Notify>,
) {
    let (calls, _as_of) = match scraper.fetch_active_calls().await {
        Ok(result) => result,
        Err(err) => {
            error!(error = %err, "Failed to scrape active calls");
            return;
        }
    };

    let grouped = parse_active_calls(&calls);
    match process_grouped_events_with_sync(pool, geocoder, &grouped, enqueue_outbox).await {
        Ok(summary) => {
            if summary.outbox_enqueued
                && let Some(notify) = sync_notify
            {
                notify.notify_one();
            }
            info!(
                grouped_events = grouped.len(),
                events_created = summary.events_created,
                responders_created = summary.responders_created,
                status_events_created = summary.status_events_created,
                locations_geocoded = summary.locations_geocoded,
                outbox_enqueued = summary.outbox_enqueued,
                "Processed active calls poll cycle"
            );
        }
        Err(err) => {
            error!(error = %err, "Failed to process active calls");
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                error!(error = %err, "Failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
