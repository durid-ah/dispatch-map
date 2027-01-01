use dispatch_consumer::outbox::{EventContext, SyncDelta, SyncDeltaBuilder};

const FIXTURE_JSON: &str = include_str!("../../../test_data/ingest_batch_example.json");

#[test]
fn ingest_fixture_round_trips_through_sync_delta() {
    let parsed: SyncDelta =
        serde_json::from_str(FIXTURE_JSON).expect("deserialize shared ingest fixture");
    assert_eq!(parsed.locations.len(), 1);
    assert_eq!(parsed.events.len(), 1);
    assert_eq!(parsed.responders.len(), 2);
    assert_eq!(parsed.status_events.len(), 3);

    let reserialized = serde_json::to_string(&parsed).expect("reserialize SyncDelta");
    let round_tripped: SyncDelta =
        serde_json::from_str(&reserialized).expect("re-deserialize SyncDelta");
    assert_eq!(parsed, round_tripped);
}

#[test]
fn context_only_additions_do_not_mark_builder_changed() {
    let mut builder = SyncDeltaBuilder::new();
    let ctx = EventContext {
        external_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        time_received: "2026-07-04T18:50:00Z",
        call_type: "TEST CALL",
        location: "100 MAIN ST",
        latitude: Some(37.5407),
        longitude: Some(-77.436),
    };

    builder.add_context_responder(
        &ctx,
        "250",
        "RPD",
        "Precinct 2",
        Some("2026-07-04T18:50:05Z"),
    );

    assert!(!builder.is_changed());
    let delta = builder.build();
    assert_eq!(delta.locations.len(), 1);
    assert_eq!(delta.events.len(), 1);
    assert_eq!(delta.responders.len(), 1);
    assert!(delta.status_events.is_empty());
}

#[test]
fn recording_status_event_populates_self_contained_delta_and_json_keys() {
    let mut builder = SyncDeltaBuilder::new();
    let ctx = EventContext {
        external_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        time_received: "2026-07-04T18:50:00Z",
        call_type: "TEST CALL",
        location: "100 MAIN ST",
        latitude: None,
        longitude: None,
    };

    builder.record_status_event_created(
        &ctx,
        Some("2026-07-04T18:50:05Z"),
        "250",
        "RPD",
        "Precinct 2",
        "DISPATCHED",
        "2026-07-04T18:50:05Z",
    );

    assert!(builder.is_changed());
    let value = serde_json::to_value(builder.build()).expect("serialize delta to Value");
    let obj = value.as_object().expect("top-level JSON object");
    assert!(obj.contains_key("locations"));
    assert!(obj.contains_key("events"));
    assert!(obj.contains_key("responders"));
    assert!(obj.contains_key("status_events"));
    assert_eq!(obj["locations"].as_array().unwrap().len(), 1);
    assert_eq!(obj["events"].as_array().unwrap().len(), 1);
    assert_eq!(obj["responders"].as_array().unwrap().len(), 1);
    assert_eq!(obj["status_events"].as_array().unwrap().len(), 1);
}
