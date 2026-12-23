use std::env;

use thiserror::Error;

use crate::geocoder::DEFAULT_USER_AGENT;

pub const DEFAULT_NOMINATIM_URL: &str = "http://localhost:8091/search";
pub const DEFAULT_GEOCODE_CITY: &str = "Richmond, VA";
pub const DEFAULT_POLL_INTERVAL_SECONDS: u64 = 45;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("Missing required environment variable: {0}")]
    MissingVar(&'static str),
    #[error("Invalid POLL_INTERVAL_SECONDS value '{0}': expected a positive integer")]
    InvalidPollInterval(String),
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

        Ok(Self {
            db_url,
            active_calls_url,
            user_agent,
            nominatim_url,
            geocode_city,
            poll_interval_seconds,
            env,
        })
    }
}
