use dispatch_consumer::config::IngestApiKey;
use dispatch_consumer::sync_worker::{
    IngestClient, Outcome, classify, classify_status, compute_backoff_seconds,
    compute_slow_retry_seconds, sanitize_error,
};
use reqwest::StatusCode;

#[test]
fn classify_status_covers_all_response_classes() {
    assert_eq!(classify_status(StatusCode::OK), Outcome::Delete);
    assert_eq!(classify_status(StatusCode::CREATED), Outcome::Delete);
    assert_eq!(classify_status(StatusCode::NO_CONTENT), Outcome::Delete);

    assert_eq!(
        classify_status(StatusCode::UNAUTHORIZED),
        Outcome::AuthRetry
    );
    assert_eq!(classify_status(StatusCode::FORBIDDEN), Outcome::AuthRetry);

    assert_eq!(
        classify_status(StatusCode::NOT_FOUND),
        Outcome::MisconfigRetry
    );
    assert_eq!(
        classify_status(StatusCode::METHOD_NOT_ALLOWED),
        Outcome::MisconfigRetry
    );
    assert_eq!(
        classify_status(StatusCode::MOVED_PERMANENTLY),
        Outcome::MisconfigRetry
    );

    assert_eq!(
        classify_status(StatusCode::TOO_MANY_REQUESTS),
        Outcome::Transient
    );
    assert_eq!(
        classify_status(StatusCode::INTERNAL_SERVER_ERROR),
        Outcome::Transient
    );
    assert_eq!(
        classify_status(StatusCode::SERVICE_UNAVAILABLE),
        Outcome::Transient
    );

    assert_eq!(
        classify_status(StatusCode::BAD_REQUEST),
        Outcome::DeadLetter
    );
    assert_eq!(
        classify_status(StatusCode::PAYLOAD_TOO_LARGE),
        Outcome::DeadLetter
    );
    assert_eq!(
        classify_status(StatusCode::UNPROCESSABLE_ENTITY),
        Outcome::DeadLetter
    );
}

#[test]
fn backoff_respects_bounds_and_cap() {
    for _ in 0..50 {
        let d0 = compute_backoff_seconds(0);
        assert!((1..=2).contains(&d0), "attempt 0 delay {d0} out of [1, 2]");

        let d3 = compute_backoff_seconds(3);
        assert!(
            (8..=16).contains(&d3),
            "attempt 3 delay {d3} out of [8, 16]"
        );

        let dcapped = compute_backoff_seconds(25);
        assert!(
            (150..=300).contains(&dcapped),
            "capped delay {dcapped} out of [150, 300]"
        );

        let slow = compute_slow_retry_seconds();
        assert!(
            (300..=330).contains(&slow),
            "slow delay {slow} out of [300, 330]"
        );
    }
}

#[test]
fn sanitize_error_and_client_debug_never_leak_secret() {
    let secret = "super-secret-ingest-key-value-123456";
    let client = IngestClient::new(
        "https://cloud.example.com/ingest/events",
        IngestApiKey::new(secret),
        "TestAgent/1.0",
    )
    .expect("build ingest client");

    let debug_str = format!("{client:?}");
    assert!(!debug_str.contains(secret));
    assert!(debug_str.contains("[REDACTED]"));

    let err_401 = sanitize_error(&Ok(StatusCode::UNAUTHORIZED));
    assert_eq!(err_401, "HTTP 401");
    assert_eq!(classify(&Ok(StatusCode::UNAUTHORIZED)), Outcome::AuthRetry);
}
