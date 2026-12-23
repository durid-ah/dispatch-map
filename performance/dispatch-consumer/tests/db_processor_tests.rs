use std::env;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dispatch_consumer::db;
use dispatch_consumer::geocoder::NominatimClient;
use dispatch_consumer::models::ActiveCall;
use dispatch_consumer::parser::parse_active_calls;
use dispatch_consumer::processor::process_grouped_events;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_geocoder_stub(body: &'static str) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind geocoder stub");
    let addr = listener.local_addr().expect("stub local addr");
    let url = format!("http://{addr}/search");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            hits_clone.fetch_add(1, Ordering::SeqCst);

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        }
    });

    (url, hits)
}

fn call(unit: &str, status: &str) -> ActiveCall {
    ActiveCall {
        time_received: "07/04/2026 14:50".to_string(),
        agency: "RPD".to_string(),
        dispatch_area: "Precinct 2".to_string(),
        unit: unit.to_string(),
        call_type: "TEST CALL".to_string(),
        location: "100 MAIN ST".to_string(),
        status: status.to_string(),
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL pointing at a running PostgreSQL instance"]
async fn processor_inserts_is_idempotent_and_advances_status_monotonically() {
    let db_url = env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL must be set");
    let pool = db::create_pool(&db_url).await.expect("connect to Postgres");

    let (nominatim_url, geocode_hits) =
        spawn_geocoder_stub(r#"[{"lat":"37.5407","lon":"-77.4360"}]"#).await;
    let geocoder =
        NominatimClient::new(nominatim_url, "Richmond, VA", "Test/1.0").expect("build geocoder");

    // 1. Initial insert
    let first_batch = parse_active_calls(&[call("250", "Dispatched")]);
    let s1 = process_grouped_events(&pool, &geocoder, &first_batch)
        .await
        .expect("first process");
    assert_eq!(s1.events_created, 1);
    assert_eq!(s1.responders_created, 1);
    assert_eq!(s1.status_events_created, 1);
    assert_eq!(s1.locations_geocoded, 1);
    assert_eq!(geocode_hits.load(Ordering::SeqCst), 1);

    // 2. Re-running identical payload is idempotent and does not re-geocode.
    let s2 = process_grouped_events(&pool, &geocoder, &first_batch)
        .await
        .expect("second process");
    assert_eq!(s2.events_created, 0);
    assert_eq!(s2.responders_created, 0);
    assert_eq!(s2.status_events_created, 0);
    assert_eq!(s2.locations_geocoded, 0);
    assert_eq!(geocode_hits.load(Ordering::SeqCst), 1);

    // 3. Advancing status appends a row; adding a second unit inserts it.
    let third_batch = parse_active_calls(&[call("250", "Enroute"), call("251", "Arrived")]);
    let s3 = process_grouped_events(&pool, &geocoder, &third_batch)
        .await
        .expect("third process");
    assert_eq!(s3.events_created, 0);
    assert_eq!(s3.responders_created, 1);
    assert_eq!(s3.status_events_created, 2);

    // 4. Regressing status on unit 251 (Arrived -> Dispatched) does not append.
    let fourth_batch = parse_active_calls(&[call("251", "Dispatched")]);
    let s4 = process_grouped_events(&pool, &geocoder, &fourth_batch)
        .await
        .expect("fourth process");
    assert_eq!(s4.events_created, 0);
    assert_eq!(s4.responders_created, 0);
    assert_eq!(s4.status_events_created, 0);
}
