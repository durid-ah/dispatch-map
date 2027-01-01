use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use sqlx::{PgPool, Postgres, Transaction};
use thiserror::Error;
use tracing::{info, warn};

use crate::db::{self, EventRow, LocationRow, ResponderRow};
use crate::geocoder::NominatimClient;
use crate::models::{GroupedEvent, GroupedResponder, status_order};
use crate::outbox::{self, EventContext, SyncDeltaBuilder};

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
    pub outbox_enqueued: bool,
}

/// Persists grouped active calls to PostgreSQL in single-DB mode (no outbox enqueue).
pub async fn process_grouped_events(
    pool: &PgPool,
    geocoder: &NominatimClient,
    grouped: &BTreeMap<String, GroupedEvent>,
) -> Result<ProcessSummary, ProcessError> {
    process_grouped_events_with_sync(pool, geocoder, grouped, false).await
}

/// Persists grouped active calls to PostgreSQL and, when `enqueue_outbox` is true,
/// atomically writes a self-contained delta batch to `sync_outbox` in the same transaction.
pub async fn process_grouped_events_with_sync(
    pool: &PgPool,
    geocoder: &NominatimClient,
    grouped: &BTreeMap<String, GroupedEvent>,
    enqueue_outbox: bool,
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
    let mut delta_builder = SyncDeltaBuilder::new();

    let mut location_rows: HashMap<String, LocationRow> =
        HashMap::with_capacity(unique_locations.len());
    for raw_text in &unique_locations {
        let mut loc = db::get_or_create_location(&mut tx, raw_text).await?;
        if (loc.latitude.is_none() || loc.longitude.is_none())
            && let Some(&(lat, lon)) = resolved_coords.get(raw_text)
        {
            loc = db::update_location_coordinates(&mut tx, loc.id, lat, lon).await?;
            summary.locations_geocoded += 1;
            if enqueue_outbox {
                delta_builder.record_location_coords(&loc.raw_text, lat, lon);
            }
        }
        location_rows.insert(raw_text.clone(), loc);
    }

    for (external_id, grouped_event) in grouped {
        let loc_row = location_rows.get(&grouped_event.location);
        let (lat, lon) = loc_row
            .map(|loc| (loc.latitude, loc.longitude))
            .unwrap_or((None, None));

        if let Some(event) = existing_events.get(external_id) {
            let time_received_iso = event.time_received.to_jiff().to_string();
            let event_ctx = EventContext {
                external_id: event.external_id.trim(),
                time_received: &time_received_iso,
                call_type: &event.call_type,
                location: &event.location,
                latitude: lat,
                longitude: lon,
            };
            handle_existing_event(
                &mut tx,
                event,
                grouped_event,
                &event_ctx,
                enqueue_outbox.then_some(&mut delta_builder),
                &mut summary,
            )
            .await?;
        } else {
            let Some(parsed_time) = grouped_event.parsed_time else {
                warn!(
                    external_id = %external_id,
                    time_received = %grouped_event.time_received,
                    "Skipping event with unparseable time_received"
                );
                continue;
            };

            let location_id = loc_row.map(|loc| loc.id);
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

            let time_received_iso = parsed_time.to_string();
            let event_ctx = EventContext {
                external_id: event.external_id.trim(),
                time_received: &time_received_iso,
                call_type: &event.call_type,
                location: &event.location,
                latitude: lat,
                longitude: lon,
            };
            if enqueue_outbox {
                delta_builder.record_event_created(&event_ctx);
            }

            for responder_group in &grouped_event.responders {
                handle_new_responder(
                    &mut tx,
                    event.id,
                    responder_group,
                    &event_ctx,
                    enqueue_outbox.then_some(&mut delta_builder),
                    &mut summary,
                )
                .await?;
            }
        }
    }

    if enqueue_outbox && delta_builder.is_changed() {
        let delta = delta_builder.build();
        outbox::enqueue(&mut tx, &delta).await?;
        summary.outbox_enqueued = true;
    }

    tx.commit().await?;
    Ok(summary)
}

async fn handle_existing_event(
    tx: &mut Transaction<'_, Postgres>,
    event: &EventRow,
    grouped_event: &GroupedEvent,
    event_ctx: &EventContext<'_>,
    mut delta_builder: Option<&mut SyncDeltaBuilder>,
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
            update_existing_responder(
                tx,
                grouped_event,
                responder,
                responder_group,
                event_ctx,
                delta_builder.as_deref_mut(),
                summary,
            )
            .await?;
        } else {
            handle_new_responder(
                tx,
                event.id,
                responder_group,
                event_ctx,
                delta_builder.as_deref_mut(),
                summary,
            )
            .await?;
        }
    }

    Ok(())
}

async fn update_existing_responder(
    tx: &mut Transaction<'_, Postgres>,
    grouped_event: &GroupedEvent,
    responder: &ResponderRow,
    responder_group: &GroupedResponder,
    event_ctx: &EventContext<'_>,
    mut delta_builder: Option<&mut SyncDeltaBuilder>,
    summary: &mut ProcessSummary,
) -> Result<(), sqlx::Error> {
    let mut current_max_order = db::latest_status(tx, responder.id)
        .await?
        .map(|row| row.status_order);

    let responder_created_at_iso = responder.created_at.to_jiff().to_string();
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
            let status_row = db::create_status_event(tx, responder.id, status, order).await?;
            current_max_order = Some(order);
            summary.status_events_created += 1;

            if let Some(builder) = delta_builder.as_deref_mut() {
                let status_created_at_iso = status_row.created_at.to_jiff().to_string();
                builder.record_status_event_created(
                    event_ctx,
                    Some(&responder_created_at_iso),
                    &responder_group.unit,
                    &responder_group.agency,
                    &responder_group.dispatch_area,
                    status,
                    &status_created_at_iso,
                );
            }
        }
    }

    Ok(())
}

async fn handle_new_responder(
    tx: &mut Transaction<'_, Postgres>,
    event_id: i64,
    responder_group: &GroupedResponder,
    event_ctx: &EventContext<'_>,
    mut delta_builder: Option<&mut SyncDeltaBuilder>,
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

    let responder_created_at_iso = responder.created_at.to_jiff().to_string();
    if let Some(builder) = delta_builder.as_deref_mut() {
        builder.record_responder_created(
            event_ctx,
            &responder_group.unit,
            &responder_group.agency,
            &responder_group.dispatch_area,
            &responder_created_at_iso,
        );
    }

    for status in &responder_group.statuses {
        let order = status_order(status);
        let status_row = db::create_status_event(tx, responder.id, status, order).await?;
        summary.status_events_created += 1;

        if let Some(builder) = delta_builder.as_deref_mut() {
            let status_created_at_iso = status_row.created_at.to_jiff().to_string();
            builder.record_status_event_created(
                event_ctx,
                Some(&responder_created_at_iso),
                &responder_group.unit,
                &responder_group.agency,
                &responder_group.dispatch_area,
                status,
                &status_created_at_iso,
            );
        }
    }

    Ok(())
}
