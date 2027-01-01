use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};

const OUTBOX_SCHEMA_SQL: &str = include_str!("../migrations/0001_sync_outbox.sql");

#[derive(Debug, Clone, FromRow)]
pub struct OutboxRow {
    pub id: i64,
    pub payload_json: String,
    pub attempt_count: i32,
    pub next_attempt_at: jiff_sqlx::Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocationDelta {
    pub raw_text: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventDelta {
    pub external_id: String,
    pub time_received: String,
    pub call_type: String,
    pub location: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponderDelta {
    pub external_id: String,
    pub unit: String,
    pub agency: String,
    pub dispatch_area: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEventDelta {
    pub external_id: String,
    pub unit: String,
    pub agency: String,
    pub dispatch_area: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncDelta {
    pub locations: Vec<LocationDelta>,
    pub events: Vec<EventDelta>,
    pub responders: Vec<ResponderDelta>,
    pub status_events: Vec<StatusEventDelta>,
}

#[derive(Debug, Clone)]
pub struct EventContext<'a> {
    pub external_id: &'a str,
    pub time_received: &'a str,
    pub call_type: &'a str,
    pub location: &'a str,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

/// Accumulates self-contained poll-cycle deltas for `sync_outbox`.
///
/// Every `status_event` has its `responder` in `responders`, every `responder` and
/// `status_event` has its `event` in `events`, and every `event.location` appears
/// in `locations`. Context-only additions do not mark `changed = true`.
#[derive(Debug, Default)]
pub struct SyncDeltaBuilder {
    locations: BTreeMap<String, LocationDelta>,
    events: BTreeMap<String, EventDelta>,
    responders: BTreeMap<(String, String, String, String), ResponderDelta>,
    status_events: Vec<StatusEventDelta>,
    changed: bool,
}

impl SyncDeltaBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_changed(&self) -> bool {
        self.changed
    }

    pub fn add_context_location(
        &mut self,
        raw_text: &str,
        latitude: Option<f64>,
        longitude: Option<f64>,
    ) {
        match self.locations.get_mut(raw_text) {
            Some(existing) => {
                if existing.latitude.is_none()
                    && existing.longitude.is_none()
                    && latitude.is_some()
                    && longitude.is_some()
                {
                    existing.latitude = latitude;
                    existing.longitude = longitude;
                }
            }
            None => {
                self.locations.insert(
                    raw_text.to_string(),
                    LocationDelta {
                        raw_text: raw_text.to_string(),
                        latitude,
                        longitude,
                    },
                );
            }
        }
    }

    pub fn record_location_coords(&mut self, raw_text: &str, latitude: f64, longitude: f64) {
        self.locations.insert(
            raw_text.to_string(),
            LocationDelta {
                raw_text: raw_text.to_string(),
                latitude: Some(latitude),
                longitude: Some(longitude),
            },
        );
        self.changed = true;
    }

    pub fn add_context_event(&mut self, ctx: &EventContext<'_>) {
        self.add_context_location(ctx.location, ctx.latitude, ctx.longitude);
        self.events
            .entry(ctx.external_id.to_string())
            .or_insert_with(|| EventDelta {
                external_id: ctx.external_id.to_string(),
                time_received: ctx.time_received.to_string(),
                call_type: ctx.call_type.to_string(),
                location: ctx.location.to_string(),
            });
    }

    pub fn record_event_created(&mut self, ctx: &EventContext<'_>) {
        self.add_context_event(ctx);
        self.changed = true;
    }

    pub fn add_context_responder(
        &mut self,
        ctx: &EventContext<'_>,
        unit: &str,
        agency: &str,
        dispatch_area: &str,
        created_at: Option<&str>,
    ) {
        self.add_context_event(ctx);
        let key = (
            ctx.external_id.to_string(),
            unit.to_string(),
            agency.to_string(),
            dispatch_area.to_string(),
        );
        self.responders
            .entry(key)
            .or_insert_with(|| ResponderDelta {
                external_id: ctx.external_id.to_string(),
                unit: unit.to_string(),
                agency: agency.to_string(),
                dispatch_area: dispatch_area.to_string(),
                created_at: created_at.map(str::to_string),
            });
    }

    pub fn record_responder_created(
        &mut self,
        ctx: &EventContext<'_>,
        unit: &str,
        agency: &str,
        dispatch_area: &str,
        created_at: &str,
    ) {
        self.add_context_responder(ctx, unit, agency, dispatch_area, Some(created_at));
        self.changed = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_status_event_created(
        &mut self,
        ctx: &EventContext<'_>,
        responder_created_at: Option<&str>,
        unit: &str,
        agency: &str,
        dispatch_area: &str,
        status: &str,
        status_created_at: &str,
    ) {
        self.add_context_responder(ctx, unit, agency, dispatch_area, responder_created_at);
        self.status_events.push(StatusEventDelta {
            external_id: ctx.external_id.to_string(),
            unit: unit.to_string(),
            agency: agency.to_string(),
            dispatch_area: dispatch_area.to_string(),
            status: status.to_string(),
            created_at: Some(status_created_at.to_string()),
        });
        self.changed = true;
    }

    pub fn build(self) -> SyncDelta {
        SyncDelta {
            locations: self.locations.into_values().collect(),
            events: self.events.into_values().collect(),
            responders: self.responders.into_values().collect(),
            status_events: self.status_events,
        }
    }
}

/// Ensures the consumer-only `sync_outbox` table and index exist.
///
/// Only called when sync mode is enabled so single-DB setups and Alembic
/// autogenerate never see `sync_outbox`.
pub async fn ensure_schema(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(OUTBOX_SCHEMA_SQL).execute(pool).await?;
    Ok(())
}

/// Enqueues a serialized delta batch into `sync_outbox` inside the caller's transaction.
pub async fn enqueue(
    tx: &mut Transaction<'_, Postgres>,
    delta: &SyncDelta,
) -> Result<i64, sqlx::Error> {
    let payload_json = serde_json::to_string(delta).map_err(|err| {
        sqlx::Error::Protocol(format!("failed to serialize sync_outbox delta: {err}"))
    })?;

    sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO sync_outbox (payload)
        VALUES ($1::jsonb)
        RETURNING id
        "#,
    )
    .bind(payload_json)
    .fetch_one(&mut **tx)
    .await
}

/// Fetches the head-of-line pending outbox row in strict FIFO order.
pub async fn next_pending(pool: &PgPool) -> Result<Option<OutboxRow>, sqlx::Error> {
    sqlx::query_as::<_, OutboxRow>(
        r#"
        SELECT id, payload::text AS payload_json, attempt_count, next_attempt_at
        FROM sync_outbox
        WHERE status = 'pending'
        ORDER BY id ASC
        LIMIT 1
        "#,
    )
    .fetch_optional(pool)
    .await
}

/// Deletes a successfully synced outbox row.
pub async fn delete(pool: &PgPool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM sync_outbox WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Reschedules a pending outbox row after a retryable failure.
pub async fn reschedule(
    pool: &PgPool,
    id: i64,
    attempt_count: i32,
    next_attempt_at: Timestamp,
    last_error: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE sync_outbox
        SET attempt_count = $2, next_attempt_at = $3, last_error = $4
        WHERE id = $1
        "#,
    )
    .bind(id)
    .bind(attempt_count)
    .bind(next_attempt_at.to_sqlx())
    .bind(last_error)
    .execute(pool)
    .await?;
    Ok(())
}

/// Marks an outbox row as failed (dead-lettered) so newer rows can continue draining.
pub async fn dead_letter(pool: &PgPool, id: i64, last_error: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE sync_outbox
        SET status = 'failed', last_error = $2
        WHERE id = $1
        "#,
    )
    .bind(id)
    .bind(last_error)
    .execute(pool)
    .await?;
    Ok(())
}
