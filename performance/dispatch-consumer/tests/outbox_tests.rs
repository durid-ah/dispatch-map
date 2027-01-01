use std::collections::VecDeque;
use std::env;
use std::sync::Arc;

use dispatch_consumer::config::IngestApiKey;
use dispatch_consumer::db;
use dispatch_consumer::geocoder::NominatimClient;
use dispatch_consumer::models::ActiveCall;
use dispatch_consumer::outbox::{self, SyncDelta};
use dispatch_consumer::parser::parse_active_calls;
use dispatch_consumer::processor::process_grouped_events_with_sync;
use dispatch_consumer::sync_worker::{DrainStep, IngestClient, Outcome, drain_once};
use jiff::Timestamp;
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

static LOCK: Mutex<()> = Mutex::const_new(());

async fn spawn_geocoder_stub(body: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind geocoder stub");
    let addr = listener.local_addr().expect("stub local addr");
    let url = format!("http://{addr}/search");

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        }
    });

    url
}

async fn setup_pool() -> PgPool {
    let db_url = env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be set");
    let pool = db::create_pool(&db_url).await.expect("connect to Postgres");
    outbox::ensure_schema(&pool)
        .await
        .expect("ensure sync_outbox schema");
    sqlx::query("TRUNCATE TABLE sync_outbox RESTART IDENTITY")
        .execute(&pool)
        .await
        .expect("truncate sync_outbox");
    pool
}

fn call(call_type: &str, location: &str, unit: &str, status: &str) -> ActiveCall {
    ActiveCall {
        time_received: "07/04/2026 14:50".to_string(),
        agency: "RPD".to_string(),
        dispatch_area: "Precinct 2".to_string(),
        unit: unit.to_string(),
        call_type: call_type.to_string(),
        location: location.to_string(),
        status: status.to_string(),
    }
}

async fn outbox_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sync_outbox")
        .fetch_one(pool)
        .await
        .expect("count sync_outbox")
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL pointing at a running PostgreSQL instance"]
async fn outbox_enqueues_once_skips_noop_and_disabled_modes() {
    let _guard = LOCK.lock().await;
    let pool = setup_pool().await;
    let geocoder_url = spawn_geocoder_stub(r#"[{"lat":"37.5407","lon":"-77.4360"}]"#).await;
    let geocoder =
        NominatimClient::new(geocoder_url, "Richmond, VA", "Test/1.0").expect("build geocoder");

    let tag = format!("OUTBOX_SYNC_{}", std::process::id());
    let batch = parse_active_calls(&[call(&tag, &format!("{tag} ST"), "250", "Dispatched")]);

    let s1 = process_grouped_events_with_sync(&pool, &geocoder, &batch, true)
        .await
        .expect("first sync process");
    assert!(s1.outbox_enqueued);
    assert_eq!(outbox_count(&pool).await, 1);

    let payload_text: String =
        sqlx::query_scalar("SELECT payload::text FROM sync_outbox ORDER BY id ASC LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("fetch payload");
    let delta: SyncDelta = serde_json::from_str(&payload_text).expect("parse outbox payload");
    assert_eq!(delta.locations.len(), 1);
    assert_eq!(delta.events.len(), 1);
    assert_eq!(delta.responders.len(), 1);
    assert_eq!(delta.status_events.len(), 1);

    // Identical rerun produces no changes and no new outbox row.
    let s2 = process_grouped_events_with_sync(&pool, &geocoder, &batch, true)
        .await
        .expect("noop sync process");
    assert!(!s2.outbox_enqueued);
    assert_eq!(outbox_count(&pool).await, 1);

    // Sync disabled skips outbox enqueueing even for new events.
    let disabled_batch = parse_active_calls(&[call(
        &format!("{tag}_DIS"),
        &format!("{tag} DIS ST"),
        "251",
        "Dispatched",
    )]);
    let s3 = process_grouped_events_with_sync(&pool, &geocoder, &disabled_batch, false)
        .await
        .expect("disabled sync process");
    assert!(!s3.outbox_enqueued);
    assert_eq!(outbox_count(&pool).await, 1);
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL pointing at a running PostgreSQL instance"]
async fn outbox_captures_later_coordinate_updates() {
    let _guard = LOCK.lock().await;
    let pool = setup_pool().await;

    let empty_url = spawn_geocoder_stub("[]").await;
    let empty_geocoder =
        NominatimClient::new(empty_url, "Richmond, VA", "Test/1.0").expect("empty geocoder");

    let tag = format!("OUTBOX_GEO_{}", std::process::id());
    let location = format!("{tag} AVE");
    let batch = parse_active_calls(&[call(&tag, &location, "250", "Dispatched")]);

    process_grouped_events_with_sync(&pool, &empty_geocoder, &batch, true)
        .await
        .expect("initial run without coords");
    assert_eq!(outbox_count(&pool).await, 1);

    sqlx::query("TRUNCATE TABLE sync_outbox RESTART IDENTITY")
        .execute(&pool)
        .await
        .expect("clear first outbox row");

    let resolved_url = spawn_geocoder_stub(r#"[{"lat":"37.5512","lon":"-77.4411"}]"#).await;
    let resolved_geocoder =
        NominatimClient::new(resolved_url, "Richmond, VA", "Test/1.0").expect("resolved geocoder");

    let s2 = process_grouped_events_with_sync(&pool, &resolved_geocoder, &batch, true)
        .await
        .expect("second run with coords");
    assert_eq!(s2.locations_geocoded, 1);
    assert!(s2.outbox_enqueued);
    assert_eq!(outbox_count(&pool).await, 1);

    let payload_text: String =
        sqlx::query_scalar("SELECT payload::text FROM sync_outbox ORDER BY id ASC LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("fetch payload");
    let delta: SyncDelta = serde_json::from_str(&payload_text).expect("parse outbox payload");
    assert_eq!(delta.locations.len(), 1);
    assert_eq!(delta.locations[0].latitude, Some(37.5512));
    assert_eq!(delta.locations[0].longitude, Some(-77.4411));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL pointing at a running PostgreSQL instance"]
async fn outbox_enqueue_rolls_back_with_transaction() {
    let _guard = LOCK.lock().await;
    let pool = setup_pool().await;

    let mut tx = pool.begin().await.expect("begin tx");
    let delta = SyncDelta::default();
    let id = outbox::enqueue(&mut tx, &delta)
        .await
        .expect("enqueue inside tx");
    assert!(id > 0);
    tx.rollback().await.expect("rollback tx");

    assert_eq!(outbox_count(&pool).await, 0);
}

async fn spawn_ingest_mock(statuses: Vec<&'static str>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ingest mock");
    let addr = listener.local_addr().expect("mock local addr");
    let url = format!("http://{addr}/ingest/events");
    let queue = Arc::new(Mutex::new(VecDeque::from(statuses)));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_clone = Arc::clone(&requests);

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 8192];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            requests_clone
                .lock()
                .await
                .push(String::from_utf8_lossy(&buf[..n]).to_string());

            let status_line = queue.lock().await.pop_front().unwrap_or("200 OK");
            let body = if status_line.starts_with("200") {
                r#"{"locations_created":0,"locations_updated":0,"events_created":0,"responders_created":0,"status_events_created":0}"#
            } else {
                r#"{"detail":"mock error"}"#
            };
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        }
    });

    (url, requests)
}

async fn insert_dummy_outbox_row(pool: &PgPool) -> i64 {
    let mut tx = pool.begin().await.expect("begin tx");
    let id = outbox::enqueue(&mut tx, &SyncDelta::default())
        .await
        .expect("enqueue dummy row");
    tx.commit().await.expect("commit tx");
    id
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL pointing at a running PostgreSQL instance"]
async fn drain_once_handles_200_503_401_and_422_preserving_fifo_and_hiding_secret() {
    let _guard = LOCK.lock().await;
    let pool = setup_pool().await;
    let secret = "secret-bearer-token-for-outbox-drain-test";

    let (mock_url, requests) = spawn_ingest_mock(vec![
        "200 OK",
        "503 Service Unavailable",
        "200 OK",
        "200 OK",
        "401 Unauthorized",
        "422 Unprocessable Entity",
        "200 OK",
    ])
    .await;
    let client = IngestClient::new(mock_url, IngestApiKey::new(secret), "TestWorker/1.0")
        .expect("build ingest client");

    // 1. 200 deletes immediately.
    insert_dummy_outbox_row(&pool).await;
    assert_eq!(
        drain_once(&pool, &client).await.expect("drain 200"),
        DrainStep::Processed(Outcome::Delete)
    );
    assert_eq!(outbox_count(&pool).await, 0);

    // 2. 503 reschedules head row and blocks newer row in FIFO order until due.
    let head_id = insert_dummy_outbox_row(&pool).await;
    let second_id = insert_dummy_outbox_row(&pool).await;
    assert_eq!(
        drain_once(&pool, &client).await.expect("drain 503"),
        DrainStep::Processed(Outcome::Transient)
    );
    let (attempt_count, last_error): (i32, Option<String>) =
        sqlx::query_as("SELECT attempt_count, last_error FROM sync_outbox WHERE id = $1")
            .bind(head_id)
            .fetch_one(&pool)
            .await
            .expect("fetch rescheduled row");
    assert_eq!(attempt_count, 1);
    assert_eq!(last_error.as_deref(), Some("HTTP 503"));

    assert!(matches!(
        drain_once(&pool, &client).await.expect("head not due"),
        DrainStep::NotDue(_)
    ));

    // Fast-forward head_id and drain both in order.
    sqlx::query("UPDATE sync_outbox SET next_attempt_at = now() WHERE id = $1")
        .bind(head_id)
        .execute(&pool)
        .await
        .expect("fast-forward head");
    assert_eq!(
        drain_once(&pool, &client).await.expect("drain head"),
        DrainStep::Processed(Outcome::Delete)
    );
    assert_eq!(
        drain_once(&pool, &client).await.expect("drain second"),
        DrainStep::Processed(Outcome::Delete)
    );
    let _ = second_id;
    assert_eq!(outbox_count(&pool).await, 0);

    // 3. 401 reschedules slowly (>= 150s ahead) and never leaks secret in last_error.
    let auth_id = insert_dummy_outbox_row(&pool).await;
    let before = Timestamp::now();
    assert_eq!(
        drain_once(&pool, &client).await.expect("drain 401"),
        DrainStep::Processed(Outcome::AuthRetry)
    );
    let (next_at, auth_err): (jiff_sqlx::Timestamp, Option<String>) =
        sqlx::query_as("SELECT next_attempt_at, last_error FROM sync_outbox WHERE id = $1")
            .bind(auth_id)
            .fetch_one(&pool)
            .await
            .expect("fetch auth row");
    assert!(
        next_at.to_jiff().duration_since(before).as_secs() >= 150,
        "expected slow retry delay for 401"
    );
    assert_eq!(auth_err.as_deref(), Some("HTTP 401"));
    assert!(!auth_err.unwrap().contains(secret));
    sqlx::query("DELETE FROM sync_outbox WHERE id = $1")
        .bind(auth_id)
        .execute(&pool)
        .await
        .expect("cleanup auth row");

    // 4. 422 dead-letters the bad row so subsequent rows drain.
    let bad_id = insert_dummy_outbox_row(&pool).await;
    let good_id = insert_dummy_outbox_row(&pool).await;
    assert_eq!(
        drain_once(&pool, &client).await.expect("drain 422"),
        DrainStep::Processed(Outcome::DeadLetter)
    );
    let bad_status: String = sqlx::query_scalar("SELECT status FROM sync_outbox WHERE id = $1")
        .bind(bad_id)
        .fetch_one(&pool)
        .await
        .expect("fetch dead-letter status");
    assert_eq!(bad_status, "failed");

    assert_eq!(
        drain_once(&pool, &client)
            .await
            .expect("drain good after 422"),
        DrainStep::Processed(Outcome::Delete)
    );
    let remaining_good: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sync_outbox WHERE id = $1")
            .bind(good_id)
            .fetch_optional(&pool)
            .await
            .expect("check good deleted");
    assert!(remaining_good.is_none());

    // Verify captured HTTP requests included the Bearer token.
    let captured = requests.lock().await;
    assert!(!captured.is_empty());
    assert!(captured.iter().all(
        |req| req.contains(&format!("authorization: Bearer {secret}"))
            || req.contains(&format!("Authorization: Bearer {secret}"))
    ));
}
