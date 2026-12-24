use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use tracing::{info, warn};

use crate::db::{self, EventRow, ResponderRow};
use crate::geocoder::NominatimClient;
use crate::models::{GroupedEvent, GroupedResponder, status_order};

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("Database error: {0}")]
    Db(#[from] sqlx::Error),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProcessSummary {
    pub events_created: usize,
    pub responders_created: usize,
    pub status_events_created: usize,
    pub locations_geocoded: usize,
}

/// Persists grouped active calls to PostgreSQL.
///
/// Missing location coordinates are resolved via Nominatim **outside** any open
/// database transaction, and all DB writes for the poll cycle execute in a single
/// atomic transaction.
pub async fn process_grouped_events(
    pool: &PgPool,
    geocoder: &NominatimClient,
    grouped: &BTreeMap<String, GroupedEvent>,
) -> Result<ProcessSummary, ProcessError> {
    let mut summary = ProcessSummary::default();
    if grouped.is_empty() {
        return Ok(summary);
    }

    let external_ids: Vec<String> = grouped.keys().cloned().collect();
    let unique_locations: Vec<String> = grouped
        .values()
        .map(|e| e.location.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // 1. Batch-fetch existing events and locations outside a transaction.
    let existing_events: HashMap<String, EventRow> =
        db::get_events_by_external_ids(pool, &external_ids)
            .await?
            .into_iter()
            .map(|row| (row.external_id.trim().to_string(), row))
            .collect();

    let geocoded_locations: HashSet<String> =
        db::get_locations_by_raw_text(pool, &unique_locations)
            .await?
            .into_iter()
            .filter(|loc| loc.latitude.is_some() && loc.longitude.is_some())
            .map(|loc| loc.raw_text)
            .collect();

    // 2. Geocode locations missing coordinates outside any DB transaction.
    let mut resolved_coords: HashMap<String, (f64, f64)> = HashMap::new();
    for raw_text in &unique_locations {
        if geocoded_locations.contains(raw_text) {
            continue;
        }

        if let Some(coords) = geocoder.geocode_location(raw_text).await {
            resolved_coords.insert(raw_text.clone(), coords);
        }
    }

    // 3. Apply all upserts/inserts inside a single atomic transaction.
    let mut tx = pool.begin().await?;

    let mut location_ids: HashMap<String, i64> = HashMap::with_capacity(unique_locations.len());
    for raw_text in &unique_locations {
        let mut loc = db::get_or_create_location(&mut tx, raw_text).await?;
        if (loc.latitude.is_none() || loc.longitude.is_none())
            && let Some(&(lat, lon)) = resolved_coords.get(raw_text)
        {
            loc = db::update_location_coordinates(&mut tx, loc.id, lat, lon).await?;
            summary.locations_geocoded += 1;
        }
        location_ids.insert(raw_text.clone(), loc.id);
    }

    for (external_id, grouped_event) in grouped {
        if let Some(event) = existing_events.get(external_id) {
            handle_existing_event(&mut tx, event, grouped_event, &mut summary).await?;
        } else {
            let Some(parsed_time) = grouped_event.parsed_time else {
                warn!(
                    external_id = %external_id,
                    time_received = %grouped_event.time_received,
                    "Skipping event with unparseable time_received"
                );
                continue;
            };

            let location_id = location_ids.get(&grouped_event.location).copied();
            let event = db::create_event(
                &mut tx,
                external_id,
                parsed_time,
                &grouped_event.call_type,
                &grouped_event.location,
                location_id,
            )
            .await?;
            summary.events_created += 1;

            for responder_group in &grouped_event.responders {
                handle_new_responder(&mut tx, event.id, responder_group, &mut summary).await?;
            }
        }
    }

    tx.commit().await?;
    Ok(summary)
}

async fn handle_existing_event(
    tx: &mut Transaction<'_, Postgres>,
    event: &EventRow,
    grouped_event: &GroupedEvent,
    summary: &mut ProcessSummary,
) -> Result<(), sqlx::Error> {
    let responders = db::get_responders_for_event(tx, event.id).await?;
    let by_key: HashMap<(&str, &str, &str), &ResponderRow> = responders
        .iter()
        .map(|r| {
            (
                (r.unit.as_str(), r.agency.as_str(), r.dispatch_area.as_str()),
                r,
            )
        })
        .collect();

    for responder_group in &grouped_event.responders {
        let key = (
            responder_group.unit.as_str(),
            responder_group.agency.as_str(),
            responder_group.dispatch_area.as_str(),
        );
        if let Some(responder) = by_key.get(&key) {
            update_existing_responder(tx, grouped_event, responder, responder_group, summary)
                .await?;
        } else {
            handle_new_responder(tx, event.id, responder_group, summary).await?;
        }
    }

    Ok(())
}

async fn update_existing_responder(
    tx: &mut Transaction<'_, Postgres>,
    grouped_event: &GroupedEvent,
    responder: &ResponderRow,
    responder_group: &GroupedResponder,
    summary: &mut ProcessSummary,
) -> Result<(), sqlx::Error> {
    let mut current_max_order = db::latest_status(tx, responder.id)
        .await?
        .map(|row| row.status_order);

    for status in &responder_group.statuses {
        let order = status_order(status);
        if current_max_order.is_none_or(|max| max < order) {
            info!(
                call_type = %grouped_event.call_type,
                unit = %responder_group.unit,
                agency = %responder_group.agency,
                status = %status,
                "Appending responder status event"
            );
            db::create_status_event(tx, responder.id, status, order).await?;
            current_max_order = Some(order);
            summary.status_events_created += 1;
        }
    }

    Ok(())
}

async fn handle_new_responder(
    tx: &mut Transaction<'_, Postgres>,
    event_id: i64,
    responder_group: &GroupedResponder,
    summary: &mut ProcessSummary,
) -> Result<(), sqlx::Error> {
    let responder = db::create_responder(
        tx,
        event_id,
        &responder_group.unit,
        &responder_group.dispatch_area,
        &responder_group.agency,
    )
    .await?;
    summary.responders_created += 1;

    for status in &responder_group.statuses {
        let order = status_order(status);
        db::create_status_event(tx, responder.id, status, order).await?;
        summary.status_events_created += 1;
    }

    Ok(())
}
