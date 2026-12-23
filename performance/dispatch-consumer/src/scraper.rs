use std::sync::LazyLock;

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::America::New_York;
use regex::Regex;
use scraper::{Html, Selector};
use thiserror::Error;

use crate::models::ActiveCall;

pub const EXPECTED_COLUMNS: usize = 7;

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

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScrapeError {
    #[error("Active calls table not found in response")]
    TableNotFound,
    #[error("Active calls table body not found in response")]
    TbodyNotFound,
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
        let cells: Vec<String> = row
            .select(&TD_SELECTOR)
            .map(|cell| {
                cell.text()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();

        if cells.len() != EXPECTED_COLUMNS {
            continue;
        }

        let mut iter = cells.into_iter();
        calls.push(ActiveCall {
            time_received: iter.next().unwrap_or_default(),
            agency: iter.next().unwrap_or_default(),
            dispatch_area: iter.next().unwrap_or_default(),
            unit: iter.next().unwrap_or_default(),
            call_type: iter.next().unwrap_or_default(),
            location: iter.next().unwrap_or_default(),
            status: iter.next().unwrap_or_default(),
        });
    }

    Ok((calls, as_of))
}

fn parse_as_of(document: &Html) -> Option<String> {
    let header = document.select(&HEADER_SELECTOR).next()?;
    let text = header
        .text()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    AS_OF_PATTERN
        .captures(&text)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().trim().to_string())
}

/// Parses a Richmond local timestamp (`"%m/%d/%Y %H:%M"` in `America/New_York`) into UTC.
pub fn parse_time_received(time_received: &str) -> Option<DateTime<Utc>> {
    let naive = NaiveDateTime::parse_from_str(time_received.trim(), "%m/%d/%Y %H:%M").ok()?;
    let local = New_York.from_local_datetime(&naive).earliest()?;
    Some(local.to_utc())
}
