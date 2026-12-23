use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::{Captures, Regex};

pub const DEFAULT_USER_AGENT: &str = "dispatch-map/0.1";

/// Richmond, VA metro bounding box: west, north, east, south.
pub const RICHMOND_VIEWBOX: &str = "-77.65,37.65,-77.25,37.40";

/// Default TTL for caching empty HTTP 200 Nominatim responses.
pub const DEFAULT_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Default maximum number of entries retained in the negative geocoding cache.
pub const DEFAULT_NEGATIVE_CACHE_CAPACITY: usize = 10_000;

/// Captures the street number and removes CAD block markers such as "2600-BLK".
static BLK_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\d+)-?\s*BLK\b").expect("valid BLK regex"));

/// Removes the trailing Richmond jurisdiction code from intersection locations.
static TRAILING_CITY_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s+RICH\s*$").expect("valid RICH regex"));

/// Captures numeric ordinals so their suffix can be normalized to lowercase.
static ORDINAL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d+)(ST|ND|RD|TH)\b").expect("valid ordinal regex"));

/// Converts Richmond CAD notation into an address Nominatim can search.
pub fn normalize_location_query(raw_text: &str, geocode_city: &str) -> String {
    let text = raw_text.trim();
    let text = TRAILING_CITY_CODE.replace(text, "");
    let text = BLK_PATTERN.replace_all(&text, "$1");
    let text = text.replace('/', " and ");
    let text = ORDINAL_PATTERN.replace_all(&text, |caps: &Captures<'_>| {
        format!("{}{}", &caps[1], caps[2].to_ascii_lowercase())
    });

    let mut normalized = text
        .split_whitespace()
        .map(expand_token)
        .collect::<Vec<_>>()
        .join(" ");

    let city = geocode_city.trim();
    if !city.is_empty()
        && !normalized
            .to_ascii_lowercase()
            .contains(&city.to_ascii_lowercase())
    {
        if !normalized.is_empty() {
            normalized.push_str(", ");
        }
        normalized.push_str(city);
    }

    normalized
}

fn expand_token(token: &str) -> Cow<'_, str> {
    let key = token.trim_end_matches('.').to_ascii_uppercase();
    let expanded = match key.as_str() {
        // Directionals
        "N" => Some("North"),
        "S" => Some("South"),
        "E" => Some("East"),
        "W" => Some("West"),
        "NE" => Some("Northeast"),
        "NW" => Some("Northwest"),
        "SE" => Some("Southeast"),
        "SW" => Some("Southwest"),
        // Street suffixes
        "ST" => Some("Street"),
        "AVE" => Some("Avenue"),
        "RD" => Some("Road"),
        "BLVD" => Some("Boulevard"),
        "DR" => Some("Drive"),
        "LN" => Some("Lane"),
        "CT" => Some("Court"),
        "PL" => Some("Place"),
        "CIR" => Some("Circle"),
        "TER" => Some("Terrace"),
        "PKWY" => Some("Parkway"),
        "HWY" => Some("Highway"),
        "TPKE" | "TP" => Some("Turnpike"),
        "EXPY" => Some("Expressway"),
        "ALY" => Some("Alley"),
        _ => None,
    };

    match expanded {
        Some(value) => Cow::Borrowed(value),
        None => Cow::Borrowed(token),
    }
}

/// Bounded, TTL-expiring in-memory negative cache for unmatched Nominatim queries.
///
/// Prevents re-querying known-unresolvable addresses on every poll cycle while
/// allowing retries after `ttl` expires and capping memory usage at `capacity`.
#[derive(Debug)]
pub struct NegativeCache {
    entries: HashMap<String, Instant>,
    ttl: Duration,
    capacity: usize,
}

impl Default for NegativeCache {
    fn default() -> Self {
        Self::new(DEFAULT_NEGATIVE_CACHE_TTL, DEFAULT_NEGATIVE_CACHE_CAPACITY)
    }
}

impl NegativeCache {
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            ttl,
            capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&mut self, query: &str) -> bool {
        self.contains_at(query, Instant::now())
    }

    pub fn contains_at(&mut self, query: &str, now: Instant) -> bool {
        let Some(&inserted_at) = self.entries.get(query) else {
            return false;
        };

        if now.saturating_duration_since(inserted_at) >= self.ttl {
            self.entries.remove(query);
            return false;
        }

        true
    }

    pub fn insert(&mut self, query: String) {
        self.insert_at(query, Instant::now());
    }

    pub fn insert_at(&mut self, query: String, now: Instant) {
        if self.capacity == 0 {
            return;
        }

        if let Some(inserted_at) = self.entries.get_mut(&query) {
            *inserted_at = now;
            return;
        }

        if self.entries.len() >= self.capacity {
            let ttl = self.ttl;
            self.entries
                .retain(|_, &mut inserted_at| now.saturating_duration_since(inserted_at) < ttl);
        }

        if self.entries.len() >= self.capacity
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, inserted_at)| *inserted_at)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest_key);
        }

        self.entries.insert(query, now);
    }
}
