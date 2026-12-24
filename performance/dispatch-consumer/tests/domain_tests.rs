use std::path::PathBuf;
use std::time::{Duration, Instant};

use dispatch_consumer::geocoder::{NegativeCache, normalize_location_query};
use dispatch_consumer::models::{ActiveCall, compute_external_id, status_order};
use dispatch_consumer::parser::{group_by_external_id, parse_active_calls};
use dispatch_consumer::scraper::{ScrapeError, parse_active_calls_html, parse_time_received};
use jiff::Timestamp;

fn sample_call(status: &str) -> ActiveCall {
    ActiveCall {
        time_received: "07/04/2026 14:50".to_string(),
        agency: "RPD".to_string(),
        dispatch_area: "Precinct 2".to_string(),
        unit: "250".to_string(),
        call_type: "TEST CALL".to_string(),
        location: "100 MAIN ST".to_string(),
        status: status.to_string(),
    }
}

#[test]
fn compute_external_id_matches_python_sha256() {
    let hash = compute_external_id("07/04/2026 14:50", "TEST CALL", "100 MAIN ST");
    assert_eq!(
        hash,
        "d768a81a945ebbf0249a9eb03945a5af0144eb9bcd164c6517e9ce43ca1fed36"
    );
}

#[test]
fn status_order_is_case_insensitive_with_zero_default() {
    assert_eq!(status_order("DISPATCHED"), 1);
    assert_eq!(status_order("Dispatched"), 1);
    assert_eq!(status_order("enroute"), 2);
    assert_eq!(status_order("Arrived"), 3);
    assert_eq!(status_order("UNKNOWN"), 0);
}

#[test]
fn parse_time_received_handles_edt_est_and_invalid() {
    // Summer (EDT, UTC-4)
    assert_eq!(
        parse_time_received("07/04/2026 14:50"),
        Some("2026-07-04T18:50:00Z".parse::<Timestamp>().unwrap())
    );

    // Winter (EST, UTC-5)
    assert_eq!(
        parse_time_received("12/20/2026 17:42"),
        Some("2026-12-20T22:42:00Z".parse::<Timestamp>().unwrap())
    );

    assert_eq!(parse_time_received("invalid-date-string"), None);
}

#[test]
fn group_by_external_id_deduplicates_exact_calls() {
    let calls = vec![sample_call("Enroute"), sample_call("Enroute")];
    let grouped = group_by_external_id(&calls);
    let ext_id = calls[0].external_id();
    assert_eq!(grouped[&ext_id].len(), 1);
}

#[test]
fn parse_active_calls_sorts_responder_statuses_by_order() {
    let calls = vec![
        sample_call("Arrived"),
        sample_call("Dispatched"),
        sample_call("Enroute"),
        sample_call("Enroute"),
    ];
    let grouped = parse_active_calls(&calls);
    let ext_id = calls[0].external_id();
    let event = &grouped[&ext_id];
    assert_eq!(event.responders.len(), 1);
    assert_eq!(
        event.responders[0].statuses,
        vec!["Dispatched", "Enroute", "Arrived"]
    );
}

#[test]
fn parse_active_calls_matches_python_csv_fixture() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let csv_path = manifest_dir
        .join("..")
        .join("..")
        .join("test_data")
        .join("active_calls_2026-07-04_21-58-29.csv");

    assert!(
        csv_path.exists(),
        "Fixture not found: {}",
        csv_path.display()
    );

    let mut reader = csv::Reader::from_path(&csv_path).expect("open CSV fixture");
    let mut calls = Vec::new();
    for record in reader.records() {
        let row = record.expect("read CSV row");
        calls.push(ActiveCall {
            time_received: row[0].to_string(),
            agency: row[1].to_string(),
            dispatch_area: row[2].to_string(),
            unit: row[3].to_string(),
            call_type: row[4].to_string(),
            location: row[5].to_string(),
            status: row[6].to_string(),
        });
    }

    assert_eq!(calls.len(), 30);

    let grouped = parse_active_calls(&calls);
    assert_eq!(grouped.len(), 29);

    let total_responders: usize = grouped.values().map(|e| e.responders.len()).sum();
    let total_statuses: usize = grouped
        .values()
        .flat_map(|e| &e.responders)
        .map(|r| r.statuses.len())
        .sum();
    assert_eq!(total_responders, 29);
    assert_eq!(total_statuses, 30);

    for (ext_id, event) in &grouped {
        assert_eq!(ext_id, &event.external_id);
        assert!(event.parsed_time.is_some());
        assert!(!event.responders.is_empty());
        for resp in &event.responders {
            assert!(!resp.statuses.is_empty());
        }
    }

    let browns_id = compute_external_id(
        "07/04/2026 21:39",
        "ASSIST - OTHER AGENCY OR CALLER , OTHER AGENCY OR DEPARTMENT",
        "BROWNS ISLAND WAY/TREDEGAR ST RICH",
    );
    let browns = &grouped[&browns_id];
    assert_eq!(browns.responders[0].unit, "C3063");
    assert_eq!(browns.responders[0].statuses, vec!["Dispatched", "Arrived"]);
}

#[test]
fn parse_active_calls_html_extracts_rows_and_as_of_and_skips_bad_rows() {
    let html = r#"
    <html>
      <body>
        <p class="fs-6">As of 07/04/2026 21:58:29 - This page will refresh every 45 seconds</p>
        <table id="tblActiveCallsListing">
          <tbody>
            <tr>
              <td>07/04/2026 14:50</td>
              <td>RPD</td>
              <td>Precinct 2</td>
              <td>250</td>
              <td>TEST CALL</td>
              <td>100 MAIN ST</td>
              <td>Enroute</td>
            </tr>
            <tr>
              <td colspan="7">Only one cell</td>
            </tr>
          </tbody>
        </table>
      </body>
    </html>
    "#;

    let (calls, as_of) = parse_active_calls_html(html).expect("parse HTML");
    assert_eq!(as_of.as_deref(), Some("07/04/2026 21:58:29"));
    assert_eq!(calls, vec![sample_call("Enroute")]);
}

#[test]
fn parse_active_calls_html_errors_when_table_or_tbody_missing() {
    assert!(matches!(
        parse_active_calls_html("<html><body><p>Empty</p></body></html>"),
        Err(ScrapeError::TableNotFound)
    ));
    assert!(matches!(
        parse_active_calls_html(r#"<table id="tblActiveCallsListing"></table>"#),
        Err(ScrapeError::TbodyNotFound)
    ));
}

#[test]
fn normalize_location_query_expands_cad_notation() {
    assert_eq!(
        normalize_location_query("1300-BLK E MARSHALL ST", "Richmond, VA"),
        "1300 East MARSHALL Street, Richmond, VA"
    );
    assert_eq!(
        normalize_location_query("W 42ND ST/RIVERSIDE DR RICH", "Richmond, VA"),
        "West 42nd Street and RIVERSIDE Drive, Richmond, VA"
    );
    assert_eq!(
        normalize_location_query("2600 BLK N. BLVD.", "Richmond, VA"),
        "2600 North Boulevard, Richmond, VA"
    );
    assert_eq!(
        normalize_location_query("100 MAIN ST, Richmond, VA", "Richmond, VA"),
        "100 MAIN ST, Richmond, VA"
    );
}

#[test]
fn negative_cache_respects_ttl_and_capacity() {
    let base = Instant::now();
    let mut cache = NegativeCache::new(Duration::from_secs(60), 2);

    cache.insert_at("addr-1".to_string(), base);
    cache.insert_at("addr-2".to_string(), base + Duration::from_secs(10));

    assert!(cache.contains_at("addr-1", base + Duration::from_secs(59)));
    assert!(!cache.contains_at("addr-1", base + Duration::from_secs(60)));
    assert_eq!(cache.len(), 1);

    // Inserting at capacity evicts the oldest non-expired entry.
    cache.insert_at("addr-3".to_string(), base + Duration::from_secs(20));
    cache.insert_at("addr-4".to_string(), base + Duration::from_secs(30));
    assert_eq!(cache.len(), 2);
    assert!(!cache.contains_at("addr-2", base + Duration::from_secs(31)));
    assert!(cache.contains_at("addr-3", base + Duration::from_secs(31)));
    assert!(cache.contains_at("addr-4", base + Duration::from_secs(31)));

    // Zero-capacity cache stores nothing.
    let mut disabled = NegativeCache::new(Duration::from_secs(60), 0);
    disabled.insert_at("addr-x".to_string(), base);
    assert!(disabled.is_empty());
    assert!(!disabled.contains_at("addr-x", base));
}
