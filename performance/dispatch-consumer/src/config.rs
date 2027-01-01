use std::env;
use std::fmt;

use reqwest::Url;
use thiserror::Error;

use crate::geocoder::DEFAULT_USER_AGENT;

pub const DEFAULT_NOMINATIM_URL: &str = "http://localhost:8091/search";
pub const DEFAULT_GEOCODE_CITY: &str = "Richmond, VA";
pub const DEFAULT_POLL_INTERVAL_SECONDS: u64 = 45;

/// Redacted wrapper for `INGEST_API_KEY` so secrets are never printed in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct IngestApiKey(String);

impl IngestApiKey {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for IngestApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IngestApiKey([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncConfig {
    pub ingest_url: String,
    pub api_key: IngestApiKey,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("Missing required environment variable: {0}")]
    MissingVar(&'static str),
    #[error("Invalid POLL_INTERVAL_SECONDS value '{0}': expected a positive integer")]
    InvalidPollInterval(String),
    #[error(
        "Partial sync configuration: both API_INGEST_URL and INGEST_API_KEY must be set together (missing {missing})"
    )]
    PartialSyncConfig { missing: &'static str },
    #[error("Invalid API_INGEST_URL '{0}': expected a valid http:// or https:// URL")]
    InvalidIngestUrl(String),
    #[error("Insecure API_INGEST_URL '{0}': https:// is required when ENV=PROD")]
    InsecureIngestUrl(String),
}

/// Runtime configuration loaded from environment variables (and `.env` locally).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub db_url: String,
    pub active_calls_url: String,
    pub user_agent: String,
    pub nominatim_url: String,
    pub geocode_city: String,
    pub poll_interval_seconds: u64,
    pub env: Option<String>,
    pub sync: Option<SyncConfig>,
}

impl Config {
    /// Loads `.env` if present, then reads configuration from process environment variables.
    pub fn from_env() -> Result<Self, ConfigError> {
        let _ = dotenvy::dotenv();
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Parses configuration using an arbitrary key lookup function (for unit testing).
    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let non_empty = |key: &str| {
            lookup(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let db_url = non_empty("DB_URL").ok_or(ConfigError::MissingVar("DB_URL"))?;
        let active_calls_url =
            non_empty("ACTIVE_CALLS_URL").ok_or(ConfigError::MissingVar("ACTIVE_CALLS_URL"))?;
        let user_agent = non_empty("USER_AGENT").unwrap_or_else(|| DEFAULT_USER_AGENT.to_string());
        let nominatim_url =
            non_empty("NOMINATIM_URL").unwrap_or_else(|| DEFAULT_NOMINATIM_URL.to_string());
        let geocode_city =
            non_empty("GEOCODE_CITY").unwrap_or_else(|| DEFAULT_GEOCODE_CITY.to_string());

        let poll_interval_seconds = match non_empty("POLL_INTERVAL_SECONDS") {
            None => DEFAULT_POLL_INTERVAL_SECONDS,
            Some(raw) => match raw.parse::<u64>() {
                Ok(n) if n > 0 => n,
                _ => return Err(ConfigError::InvalidPollInterval(raw)),
            },
        };

        let env = non_empty("ENV");
        let is_prod = env
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("PROD"));

        let sync = match (non_empty("API_INGEST_URL"), non_empty("INGEST_API_KEY")) {
            (None, None) => None,
            (Some(_), None) => {
                return Err(ConfigError::PartialSyncConfig {
                    missing: "INGEST_API_KEY",
                });
            }
            (None, Some(_)) => {
                return Err(ConfigError::PartialSyncConfig {
                    missing: "API_INGEST_URL",
                });
            }
            (Some(raw_url), Some(api_key)) => {
                let parsed = Url::parse(&raw_url)
                    .map_err(|_| ConfigError::InvalidIngestUrl(raw_url.clone()))?;
                match parsed.scheme() {
                    "https" => {}
                    "http" if !is_prod => {}
                    "http" => return Err(ConfigError::InsecureIngestUrl(raw_url)),
                    _ => return Err(ConfigError::InvalidIngestUrl(raw_url)),
                }
                if parsed.host_str().is_none() {
                    return Err(ConfigError::InvalidIngestUrl(raw_url));
                }
                Some(SyncConfig {
                    ingest_url: raw_url,
                    api_key: IngestApiKey::new(api_key),
                })
            }
        };

        Ok(Self {
            db_url,
            active_calls_url,
            user_agent,
            nominatim_url,
            geocode_city,
            poll_interval_seconds,
            env,
            sync,
        })
    }
}
