use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::{Captures, Regex};
use reqwest::Client;
use reqwest::header::{ACCEPT_LANGUAGE, HeaderMap, HeaderValue};
use serde::Deserialize;
use thiserror::Error;
use tracing::{error, info, warn};

pub const DEFAULT_USER_AGENT: &str = "dispatch-map/0.1";

/// Default timeout for Nominatim HTTP requests.
pub const NOMINATIM_TIMEOUT: Duration = Duration::from_secs(15);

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

const TOKEN_EXPANSIONS: &[(&str, &str)] = &[
    // Directionals
    ("N", "North"),
    ("S", "South"),
    ("E", "East"),
    ("W", "West"),
    ("NE", "Northeast"),
    ("NW", "Northwest"),
    ("SE", "Southeast"),
    ("SW", "Southwest"),
    // Street suffixes
    ("ST", "Street"),
    ("AVE", "Avenue"),
    ("RD", "Road"),
    ("BLVD", "Boulevard"),
    ("DR", "Drive"),
    ("LN", "Lane"),
    ("CT", "Court"),
    ("PL", "Place"),
    ("CIR", "Circle"),
    ("TER", "Terrace"),
    ("PKWY", "Parkway"),
    ("HWY", "Highway"),
    ("TPKE", "Turnpike"),
    ("TP", "Turnpike"),
    ("EXPY", "Expressway"),
    ("ALY", "Alley"),
];

fn expand_token(token: &str) -> &str {
    let key = token.trim_end_matches('.');
    TOKEN_EXPANSIONS
        .iter()
        .find(|(abbr, _)| key.eq_ignore_ascii_case(abbr))
        .map_or(token, |&(_, full)| full)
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

#[derive(Debug, Error)]
pub enum GeocodeError {
    #[error("Failed to build Nominatim HTTP client: {0}")]
    ClientBuild(#[from] reqwest::Error),
}

#[derive(Debug, Deserialize)]
struct NominatimResult {
    lat: String,
    lon: String,
}

/// Reusable async Nominatim client with a bounded 24h TTL negative cache.
#[derive(Debug)]
pub struct NominatimClient {
    client: Client,
    nominatim_url: String,
    geocode_city: String,
    negative_cache: Mutex<NegativeCache>,
}

impl NominatimClient {
    pub fn new(
        nominatim_url: impl Into<String>,
        geocode_city: impl Into<String>,
        user_agent: &str,
    ) -> Result<Self, GeocodeError> {
        Self::with_options(
            nominatim_url,
            geocode_city,
            user_agent,
            NOMINATIM_TIMEOUT,
            NegativeCache::default(),
        )
    }

    pub fn with_options(
        nominatim_url: impl Into<String>,
        geocode_city: impl Into<String>,
        user_agent: &str,
        timeout: Duration,
        negative_cache: NegativeCache,
    ) -> Result<Self, GeocodeError> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en"));

        let ua = if user_agent.trim().is_empty() {
            DEFAULT_USER_AGENT
        } else {
            user_agent
        };

        let client = Client::builder()
            .user_agent(ua)
            .default_headers(headers)
            .timeout(timeout)
            .build()?;

        Ok(Self {
            client,
            nominatim_url: nominatim_url.into(),
            geocode_city: geocode_city.into(),
            negative_cache: Mutex::new(negative_cache),
        })
    }

    pub fn is_negatively_cached(&self, raw_text: &str) -> bool {
        let query = normalize_location_query(raw_text, &self.geocode_city);
        if query.is_empty() {
            return false;
        }
        self.negative_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&query)
    }

    /// Geocodes a raw CAD location string via Nominatim.
    ///
    /// Empty HTTP `200 OK` responses are stored in the negative cache.
    /// Transient HTTP errors, timeouts, and invalid JSON are never cached.
    pub async fn geocode_location(&self, raw_text: &str) -> Option<(f64, f64)> {
        let query = normalize_location_query(raw_text, &self.geocode_city);
        if query.is_empty() {
            return None;
        }

        if self
            .negative_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&query)
        {
            return None;
        }

        let response = match self
            .client
            .get(&self.nominatim_url)
            .query(&[
                ("q", query.as_str()),
                ("format", "json"),
                ("limit", "1"),
                ("countrycodes", "us"),
                ("viewbox", RICHMOND_VIEWBOX),
                ("bounded", "1"),
            ])
            .send()
            .await
            .and_then(|r| r.error_for_status())
        {
            Ok(resp) => resp,
            Err(err) => {
                error!(query = %query, error = %err, "Nominatim request failed");
                return None;
            }
        };

        let results: Vec<NominatimResult> = match response.json().await {
            Ok(parsed) => parsed,
            Err(err) => {
                error!(query = %query, error = %err, "Invalid Nominatim JSON response");
                return None;
            }
        };

        let Some(first) = results.first() else {
            self.negative_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(query.clone());
            warn!(raw_text = %raw_text, query = %query, "No Nominatim match");
            return None;
        };

        let (Ok(lat), Ok(lon)) = (first.lat.parse::<f64>(), first.lon.parse::<f64>()) else {
            error!(raw_text = %raw_text, lat = %first.lat, lon = %first.lon, "Invalid Nominatim coordinates");
            return None;
        };

        info!(raw_text = %raw_text, lat, lon, "Geocoded location");
        Some((lat, lon))
    }
}
