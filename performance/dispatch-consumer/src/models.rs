use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

/// Canonical status progression order for emergency responders.
/// Unrecognized status strings default to `0`.
pub fn status_order(status: &str) -> i32 {
    if status.eq_ignore_ascii_case("DISPATCHED") {
        1
    } else if status.eq_ignore_ascii_case("ENROUTE") {
        2
    } else if status.eq_ignore_ascii_case("ARRIVED") {
        3
    } else {
        0
    }
}

/// Computes the canonical 64-character lowercase hex SHA-256 event identity.
///
/// Mirrors `packages/db/src/db/models.py::compute_external_id`:
/// `sha256(f"{time_received}|{call_type}|{location}".encode()).hexdigest()`
pub fn compute_external_id(time_received: &str, call_type: &str, location: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(time_received.as_bytes());
    hasher.update(b"|");
    hasher.update(call_type.as_bytes());
    hasher.update(b"|");
    hasher.update(location.as_bytes());
    hex::encode(hasher.finalize())
}

/// Flat record parsed from a single row of the Richmond active calls HTML table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCall {
    pub time_received: String,
    pub agency: String,
    pub dispatch_area: String,
    pub unit: String,
    pub call_type: String,
    pub location: String,
    pub status: String,
}

impl ActiveCall {
    pub fn external_id(&self) -> String {
        compute_external_id(&self.time_received, &self.call_type, &self.location)
    }

    pub fn status_order(&self) -> i32 {
        status_order(&self.status)
    }
}

/// A unique responding unit within an event and its deduplicated, sorted statuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedResponder {
    pub unit: String,
    pub agency: String,
    pub dispatch_area: String,
    pub statuses: Vec<String>,
}

/// An incident grouped by `external_id` with all associated responders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedEvent {
    pub external_id: String,
    pub time_received: String,
    pub parsed_time: Option<DateTime<Utc>>,
    pub call_type: String,
    pub location: String,
    pub responders: Vec<GroupedResponder>,
}
