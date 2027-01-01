use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dispatch_consumer::config::{
    Config, ConfigError, DEFAULT_GEOCODE_CITY, DEFAULT_NOMINATIM_URL, DEFAULT_POLL_INTERVAL_SECONDS,
};
use dispatch_consumer::geocoder::{DEFAULT_USER_AGENT, NominatimClient};
use dispatch_consumer::scraper::ScraperClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

async fn spawn_mock_server(
    status_line: &'static str,
    content_type: &'static str,
    body: &'static str,
) -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock listener");
    let addr = listener.local_addr().expect("mock local addr");
    let url = format!("http://{addr}/endpoint");
    let hits = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));

    let hits_clone = Arc::clone(&hits);
    let requests_clone = Arc::clone(&requests);

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let raw_req = String::from_utf8_lossy(&buf[..n]).to_string();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            requests_clone.lock().await.push(raw_req);

            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });

    (url, hits, requests)
}

#[test]
fn config_applies_defaults_and_empty_user_agent_fallback() {
    let map = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost:5430/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("USER_AGENT", "   "),
    ]);

    let cfg = Config::from_lookup(|k| map.get(k).map(|v| (*v).to_string())).expect("valid config");
    assert_eq!(cfg.user_agent, DEFAULT_USER_AGENT);
    assert_eq!(cfg.nominatim_url, DEFAULT_NOMINATIM_URL);
    assert_eq!(cfg.geocode_city, DEFAULT_GEOCODE_CITY);
    assert_eq!(cfg.poll_interval_seconds, DEFAULT_POLL_INTERVAL_SECONDS);
    assert_eq!(cfg.env, None);
    assert_eq!(cfg.sync, None);
}

#[test]
fn config_validates_required_and_poll_interval() {
    assert_eq!(
        Config::from_lookup(|_| None),
        Err(ConfigError::MissingVar("DB_URL"))
    );

    let missing_calls = HashMap::from([("DB_URL", "postgresql://u:p@localhost/db")]);
    assert_eq!(
        Config::from_lookup(|k| missing_calls.get(k).map(|v| (*v).to_string())),
        Err(ConfigError::MissingVar("ACTIVE_CALLS_URL"))
    );

    let bad_interval = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("POLL_INTERVAL_SECONDS", "0"),
    ]);
    assert_eq!(
        Config::from_lookup(|k| bad_interval.get(k).map(|v| (*v).to_string())),
        Err(ConfigError::InvalidPollInterval("0".to_string()))
    );

    let non_numeric = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("POLL_INTERVAL_SECONDS", "abc"),
    ]);
    assert_eq!(
        Config::from_lookup(|k| non_numeric.get(k).map(|v| (*v).to_string())),
        Err(ConfigError::InvalidPollInterval("abc".to_string()))
    );
}

#[test]
fn config_accepts_explicit_overrides() {
    let map = HashMap::from([
        ("DB_URL", "postgresql://u:p@db:5432/dispatch_map"),
        ("ACTIVE_CALLS_URL", "https://example.com/active"),
        ("USER_AGENT", "CustomAgent/1.0"),
        ("NOMINATIM_URL", "http://nominatim:8091/search"),
        ("GEOCODE_CITY", "Norfolk, VA"),
        ("POLL_INTERVAL_SECONDS", "60"),
        ("ENV", "PROD"),
    ]);

    let cfg = Config::from_lookup(|k| map.get(k).map(|v| (*v).to_string())).expect("valid config");
    assert_eq!(cfg.user_agent, "CustomAgent/1.0");
    assert_eq!(cfg.nominatim_url, "http://nominatim:8091/search");
    assert_eq!(cfg.geocode_city, "Norfolk, VA");
    assert_eq!(cfg.poll_interval_seconds, 60);
    assert_eq!(cfg.env.as_deref(), Some("PROD"));
    assert_eq!(cfg.sync, None);
}

#[test]
fn config_validates_sync_settings_and_redacts_api_key() {
    let only_url = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("API_INGEST_URL", "https://api.example.com/ingest/events"),
    ]);
    assert_eq!(
        Config::from_lookup(|k| only_url.get(k).map(|v| (*v).to_string())),
        Err(ConfigError::PartialSyncConfig {
            missing: "INGEST_API_KEY",
        })
    );

    let only_key = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("INGEST_API_KEY", "super-secret-token-value"),
    ]);
    assert_eq!(
        Config::from_lookup(|k| only_key.get(k).map(|v| (*v).to_string())),
        Err(ConfigError::PartialSyncConfig {
            missing: "API_INGEST_URL",
        })
    );

    let prod_http = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("ENV", "PROD"),
        ("API_INGEST_URL", "http://api.example.com/ingest/events"),
        ("INGEST_API_KEY", "super-secret-token-value"),
    ]);
    assert_eq!(
        Config::from_lookup(|k| prod_http.get(k).map(|v| (*v).to_string())),
        Err(ConfigError::InsecureIngestUrl(
            "http://api.example.com/ingest/events".to_string()
        ))
    );

    let invalid_url = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("API_INGEST_URL", "ftp://api.example.com/ingest/events"),
        ("INGEST_API_KEY", "super-secret-token-value"),
    ]);
    assert_eq!(
        Config::from_lookup(|k| invalid_url.get(k).map(|v| (*v).to_string())),
        Err(ConfigError::InvalidIngestUrl(
            "ftp://api.example.com/ingest/events".to_string()
        ))
    );

    let dev_http = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("ENV", "DEV"),
        ("API_INGEST_URL", "http://localhost:8000/ingest/events"),
        ("INGEST_API_KEY", "super-secret-token-value"),
    ]);
    let dev_cfg =
        Config::from_lookup(|k| dev_http.get(k).map(|v| (*v).to_string())).expect("dev http ok");
    let sync = dev_cfg.sync.as_ref().expect("sync config present");
    assert_eq!(sync.ingest_url, "http://localhost:8000/ingest/events");
    assert_eq!(sync.api_key.expose(), "super-secret-token-value");
    let debug_output = format!("{dev_cfg:?}");
    assert!(!debug_output.contains("super-secret-token-value"));
    assert!(debug_output.contains("[REDACTED]"));

    let prod_https = HashMap::from([
        ("DB_URL", "postgresql://u:p@localhost/db"),
        ("ACTIVE_CALLS_URL", "https://example.com/calls"),
        ("ENV", "PROD"),
        ("API_INGEST_URL", "https://api.example.com/ingest/events"),
        ("INGEST_API_KEY", "super-secret-token-value"),
    ]);
    let prod_cfg = Config::from_lookup(|k| prod_https.get(k).map(|v| (*v).to_string()))
        .expect("prod https ok");
    assert!(prod_cfg.sync.is_some());
}

#[tokio::test]
async fn scraper_client_sends_user_agent_and_parses_html() {
    let html = r#"
    <html><body>
      <p class="fs-6">As of 07/04/2026 21:58:29 - This page will refresh every 45 seconds</p>
      <table id="tblActiveCallsListing"><tbody>
        <tr>
          <td>07/04/2026 14:50</td><td>RPD</td><td>Precinct 2</td>
          <td>250</td><td>TEST CALL</td><td>100 MAIN ST</td><td>Enroute</td>
        </tr>
      </tbody></table>
    </body></html>"#;

    let (url, hits, requests) = spawn_mock_server("200 OK", "text/html", html).await;
    let client = ScraperClient::new(url, "TestScraper/1.0").expect("build scraper client");
    let (calls, as_of) = client.fetch_active_calls().await.expect("fetch calls");

    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(calls.len(), 1);
    assert_eq!(as_of.as_deref(), Some("07/04/2026 21:58:29"));

    let reqs = requests.lock().await;
    let lower = reqs[0].to_ascii_lowercase();
    assert!(lower.contains("user-agent: testscraper/1.0"));
}

#[tokio::test]
async fn nominatim_client_sends_expected_params_and_parses_coordinates() {
    let body = r#"[{"lat":"37.5407","lon":"-77.4360"}]"#;
    let (url, _hits, requests) = spawn_mock_server("200 OK", "application/json", body).await;

    let client =
        NominatimClient::new(url, "Richmond, VA", "TestGeocoder/1.0").expect("build client");
    let coords = client.geocode_location("1300-BLK E MARSHALL ST").await;
    assert_eq!(coords, Some((37.5407, -77.4360)));

    let reqs = requests.lock().await;
    let req = &reqs[0];
    let lower = req.to_ascii_lowercase();
    assert!(lower.contains("user-agent: testgeocoder/1.0"));
    assert!(lower.contains("accept-language: en"));
    assert!(req.contains("format=json"));
    assert!(req.contains("limit=1"));
    assert!(req.contains("countrycodes=us"));
    assert!(req.contains("viewbox=-77.65%2C37.65%2C-77.25%2C37.40"));
    assert!(req.contains("bounded=1"));
    assert!(req.contains("1300+East+MARSHALL+Street"));
}

#[tokio::test]
async fn nominatim_client_caches_empty_200_only() {
    // Empty 200 OK -> cached; second lookup makes no HTTP call.
    let (empty_url, empty_hits, _) = spawn_mock_server("200 OK", "application/json", "[]").await;
    let empty_client =
        NominatimClient::new(empty_url, "Richmond, VA", "").expect("build empty client");
    assert_eq!(empty_client.geocode_location("999 NOWHERE ST").await, None);
    assert!(empty_client.is_negatively_cached("999 NOWHERE ST"));
    assert_eq!(empty_client.geocode_location("999 NOWHERE ST").await, None);
    assert_eq!(empty_hits.load(Ordering::SeqCst), 1);

    // 500 Internal Server Error -> NOT cached.
    let (err_url, err_hits, _) =
        spawn_mock_server("500 Internal Server Error", "text/plain", "boom").await;
    let err_client = NominatimClient::new(err_url, "Richmond, VA", "").expect("build err client");
    assert_eq!(err_client.geocode_location("100 MAIN ST").await, None);
    assert!(!err_client.is_negatively_cached("100 MAIN ST"));
    assert_eq!(err_client.geocode_location("100 MAIN ST").await, None);
    assert_eq!(err_hits.load(Ordering::SeqCst), 2);

    // Invalid JSON -> NOT cached.
    let (bad_url, bad_hits, _) = spawn_mock_server("200 OK", "application/json", "{not-json").await;
    let bad_client = NominatimClient::new(bad_url, "Richmond, VA", "").expect("build bad client");
    assert_eq!(bad_client.geocode_location("200 MAIN ST").await, None);
    assert!(!bad_client.is_negatively_cached("200 MAIN ST"));
    assert_eq!(bad_client.geocode_location("200 MAIN ST").await, None);
    assert_eq!(bad_hits.load(Ordering::SeqCst), 2);
}
