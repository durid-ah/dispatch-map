use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use reqwest::StatusCode;
use reqwest::header::CONTENT_TYPE;
use sqlx::PgPool;
use tokio::sync::{Notify, watch};
use tracing::{error, info, warn};

use crate::config::IngestApiKey;
use crate::outbox;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(60);
const DB_ERROR_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_BACKOFF_SECONDS: u64 = 300;
const SLOW_RETRY_BASE_SECONDS: u64 = 300;
const SLOW_RETRY_JITTER_SECONDS: u64 = 30;
const MAX_ERROR_LEN: usize = 200;

/// HTTP client for pushing outbox delta batches to the cloud ingest endpoint.
#[derive(Clone)]
pub struct IngestClient {
    http: reqwest::Client,
    ingest_url: String,
    api_key: IngestApiKey,
}

impl fmt::Debug for IngestClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IngestClient")
            .field("ingest_url", &self.ingest_url)
            .field("api_key", &self.api_key)
            .finish()
    }
}

impl IngestClient {
    pub fn new(
        ingest_url: impl Into<String>,
        api_key: IngestApiKey,
        user_agent: &str,
    ) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(user_agent)
            .build()?;

        Ok(Self {
            http,
            ingest_url: ingest_url.into(),
            api_key,
        })
    }

    pub async fn post_payload(&self, payload_json: &str) -> Result<StatusCode, reqwest::Error> {
        let response = self
            .http
            .post(&self.ingest_url)
            .header(CONTENT_TYPE, "application/json")
            .bearer_auth(self.api_key.expose())
            .body(payload_json.to_string())
            .send()
            .await?;

        Ok(response.status())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Delete,
    DeadLetter,
    AuthRetry,
    MisconfigRetry,
    Transient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainStep {
    Idle,
    NotDue(Timestamp),
    Processed(Outcome),
}

pub fn classify_status(status: StatusCode) -> Outcome {
    let code = status.as_u16();
    if status.is_success() {
        Outcome::Delete
    } else if code == 401 || code == 403 {
        Outcome::AuthRetry
    } else if code == 404 || code == 405 || status.is_redirection() {
        Outcome::MisconfigRetry
    } else if code == 429 || status.is_server_error() {
        Outcome::Transient
    } else if status.is_client_error() {
        Outcome::DeadLetter
    } else {
        Outcome::Transient
    }
}

pub fn classify(result: &Result<StatusCode, reqwest::Error>) -> Outcome {
    match result {
        Ok(status) => classify_status(*status),
        Err(_) => Outcome::Transient,
    }
}

/// Computes capped exponential backoff with jitter in `[delay / 2, delay]`.
pub fn compute_backoff_seconds(attempt: u32) -> u64 {
    let shift = attempt.min(20);
    let base = 2u64.saturating_mul(1u64 << shift).min(MAX_BACKOFF_SECONDS);
    let min_delay = base / 2;
    fastrand::u64(min_delay..=base)
}

/// Computes slow retry delay (`300s` + up to `30s` jitter) for auth/misconfig errors.
pub fn compute_slow_retry_seconds() -> u64 {
    SLOW_RETRY_BASE_SECONDS + fastrand::u64(0..=SLOW_RETRY_JITTER_SECONDS)
}

/// Returns a sanitized, bounded error summary without response bodies, headers, or secrets.
pub fn sanitize_error(result: &Result<StatusCode, reqwest::Error>) -> String {
    let raw = match result {
        Ok(status) => format!("HTTP {}", status.as_u16()),
        Err(err) => {
            if err.is_timeout() {
                "network: timeout".to_string()
            } else if err.is_connect() {
                "network: connect".to_string()
            } else {
                "network: request".to_string()
            }
        }
    };

    raw.chars().take(MAX_ERROR_LEN).collect()
}

/// Drains at most one due head-of-line outbox row in strict FIFO order.
pub async fn drain_once(pool: &PgPool, client: &IngestClient) -> Result<DrainStep, sqlx::Error> {
    let Some(row) = outbox::next_pending(pool).await? else {
        return Ok(DrainStep::Idle);
    };

    let now = Timestamp::now();
    let due = row.next_attempt_at.to_jiff();
    if due > now {
        return Ok(DrainStep::NotDue(due));
    }

    let result = client.post_payload(&row.payload_json).await;
    let outcome = classify(&result);
    let err_msg = sanitize_error(&result);
    let next_attempt = row.attempt_count.saturating_add(1);

    match outcome {
        Outcome::Delete => {
            outbox::delete(pool, row.id).await?;
        }
        Outcome::DeadLetter => {
            warn!(
                outbox_id = row.id,
                error = %err_msg,
                "Dead-lettering sync_outbox row after non-retryable client error"
            );
            outbox::dead_letter(pool, row.id, &err_msg).await?;
        }
        Outcome::AuthRetry => {
            let delay = compute_slow_retry_seconds();
            let next_at = now + SignedDuration::from_secs(delay as i64);
            error!(
                outbox_id = row.id,
                error = %err_msg,
                attempt_count = next_attempt,
                retry_in_secs = delay,
                "Cloud ingest authentication failed; check INGEST_API_KEY"
            );
            outbox::reschedule(pool, row.id, next_attempt, next_at, &err_msg).await?;
        }
        Outcome::MisconfigRetry => {
            let delay = compute_slow_retry_seconds();
            let next_at = now + SignedDuration::from_secs(delay as i64);
            error!(
                outbox_id = row.id,
                error = %err_msg,
                attempt_count = next_attempt,
                retry_in_secs = delay,
                "Cloud ingest endpoint rejected request path/method; check API_INGEST_URL"
            );
            outbox::reschedule(pool, row.id, next_attempt, next_at, &err_msg).await?;
        }
        Outcome::Transient => {
            let delay = compute_backoff_seconds(row.attempt_count.max(0) as u32);
            let next_at = now + SignedDuration::from_secs(delay as i64);
            warn!(
                outbox_id = row.id,
                error = %err_msg,
                attempt_count = next_attempt,
                retry_in_secs = delay,
                "Transient cloud ingest failure; rescheduling outbox row"
            );
            outbox::reschedule(pool, row.id, next_attempt, next_at, &err_msg).await?;
        }
    }

    Ok(DrainStep::Processed(outcome))
}

/// Runs the background outbox drain loop until `shutdown` becomes `true`.
pub async fn run(
    pool: PgPool,
    client: IngestClient,
    notify: Arc<Notify>,
    mut shutdown: watch::Receiver<bool>,
) {
    info!("Started background sync_outbox drain worker");
    loop {
        if *shutdown.borrow() {
            break;
        }

        match drain_once(&pool, &client).await {
            Ok(DrainStep::Processed(_)) => continue,
            Ok(DrainStep::Idle) => {
                tokio::select! {
                    _ = notify.notified() => {}
                    _ = tokio::time::sleep(IDLE_POLL_INTERVAL) => {}
                    _ = shutdown.changed() => break,
                }
            }
            Ok(DrainStep::NotDue(due)) => {
                let diff = due.duration_since(Timestamp::now());
                let wait = if diff.is_positive() {
                    diff.unsigned_abs().max(Duration::from_millis(50))
                } else {
                    Duration::from_millis(50)
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = notify.notified() => {}
                    _ = shutdown.changed() => break,
                }
            }
            Err(err) => {
                error!(error = %err, "Failed to drain sync_outbox");
                tokio::select! {
                    _ = tokio::time::sleep(DB_ERROR_RETRY_DELAY) => {}
                    _ = shutdown.changed() => break,
                }
            }
        }
    }
    info!("Background sync_outbox drain worker stopped");
}
