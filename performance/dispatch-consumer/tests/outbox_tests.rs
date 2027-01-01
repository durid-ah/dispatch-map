use std::env;

use dispatch_consumer::db;
use dispatch_consumer::geocoder::NominatimClient;
use dispatch_consumer::models::ActiveCall;
use dispatch_consumer::outbox::{self, SyncDelta};
use dispatch_consumer::parser::parse_active_calls;
use dispatch_consumer::processor::process_grouped_events_with_sync;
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
