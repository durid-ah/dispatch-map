use std::sync::LazyLock;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::DateTime as CivilDateTime;
use jiff::tz::TimeZone;
use regex::Regex;
use reqwest::Client;
use scraper::{ElementRef, Html, Selector};
use thiserror::Error;
use tracing::info;

use crate::models::ActiveCall;

pub const EXPECTED_COLUMNS: usize = 7;
pub const SCRAPER_TIMEOUT: Duration = Duration::from_secs(30);

static AS_OF_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"As of\s+(.+?)\s+-\s+This page will refresh every 45 seconds")
        .expect("valid AS_OF_PATTERN regex")
});

static TABLE_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("table#tblActiveCallsListing").expect("valid table selector"));

static TBODY_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("tbody").expect("valid tbody selector"));

static TR_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("tr").expect("valid tr selector"));

static TD_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("td").expect("valid td selector"));

static HEADER_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("p.fs-6").expect("valid header selector"));

#[derive(Debug, Error)]
pub enum ScrapeError {
    #[error("Active calls table not found in response")]
    TableNotFound,
    #[error("Active calls table body not found in response")]
    TbodyNotFound,
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
}

/// Reusable HTTP client for fetching and parsing Richmond active calls HTML.
#[derive(Debug, Clone)]
pub struct ScraperClient {
    client: Client,
    url: String,
}

impl ScraperClient {
    pub fn new(url: impl Into<String>, user_agent: &str) -> Result<Self, ScrapeError> {
        let client = Client::builder()
            .user_agent(user_agent)
            .timeout(SCRAPER_TIMEOUT)
            .build()?;

        Ok(Self {
            client,
            url: url.into(),
        })
    }

    pub async fn fetch_active_calls(
        &self,
    ) -> Result<(Vec<ActiveCall>, Option<String>), ScrapeError> {
        let response = self
            .client
            .get(&self.url)
            .send()
            .await?
            .error_for_status()?;
        let html = response.text().await?;
        let (calls, as_of) = parse_active_calls_html(&html)?;
        info!(count = calls.len(), as_of = ?as_of, "Fetched active calls");
        Ok((calls, as_of))
    }
}

/// Parses Richmond active calls HTML into flat `ActiveCall` rows and an optional "As of" header.
pub fn parse_active_calls_html(
    html: &str,
) -> Result<(Vec<ActiveCall>, Option<String>), ScrapeError> {
    let document = Html::parse_document(html);
    let as_of = parse_as_of(&document);

    let table = document
        .select(&TABLE_SELECTOR)
        .next()
        .ok_or(ScrapeError::TableNotFound)?;
    let tbody = table
        .select(&TBODY_SELECTOR)
        .next()
        .ok_or(ScrapeError::TbodyNotFound)?;

    let mut calls = Vec::new();
    for row in tbody.select(&TR_SELECTOR) {
        let cells: Vec<String> = row.select(&TD_SELECTOR).map(element_text).collect();

        let Ok(
            [
                time_received,
                agency,
                dispatch_area,
                unit,
                call_type,
                location,
                status,
            ],
        ) = <[String; EXPECTED_COLUMNS]>::try_from(cells)
        else {
            continue;
        };

        calls.push(ActiveCall {
            time_received,
            agency,
            dispatch_area,
            unit,
            call_type,
            location,
            status,
        });
    }

    Ok((calls, as_of))
}

fn element_text(element: ElementRef<'_>) -> String {
    element
        .text()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_as_of(document: &Html) -> Option<String> {
    let header = document.select(&HEADER_SELECTOR).next()?;
    let text = element_text(header);
    AS_OF_PATTERN
        .captures(&text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().trim().to_string())
}

/// Parses a Richmond local timestamp (`"%m/%d/%Y %H:%M"` in `America/New_York`) into UTC.
pub fn parse_time_received(time_received: &str) -> Option<Timestamp> {
    let naive = CivilDateTime::strptime("%m/%d/%Y %H:%M", time_received.trim()).ok()?;
    let tz = TimeZone::get("America/New_York").ok()?;
    let zoned = tz.to_ambiguous_zoned(naive).earlier().ok()?;
    Some(zoned.timestamp())
}
