use jiff::Timestamp;
use jiff_sqlx::ToSqlx;
use sqlx::postgres::PgPoolOptions;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

#[derive(Debug, Clone, FromRow)]
pub struct LocationRow {
    pub id: i64,
    pub raw_text: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

#[derive(Debug, Clone, FromRow)]
pub struct EventRow {
    pub id: i64,
    pub external_id: String,
    pub time_received: jiff_sqlx::Timestamp,
    pub call_type: String,
    pub location: String,
    pub location_id: Option<i64>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ResponderRow {
    pub id: i64,
    pub event_id: i64,
    pub unit: String,
    pub dispatch_area: String,
    pub agency: String,
    pub created_at: jiff_sqlx::Timestamp,
}

#[derive(Debug, Clone, FromRow)]
pub struct StatusEventRow {
    pub id: i64,
    pub responder_id: i64,
    pub status: String,
    pub status_order: i32,
    pub created_at: jiff_sqlx::Timestamp,
}

/// Creates a reusable PostgreSQL connection pool.
pub async fn create_pool(db_url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(5)
        .connect(db_url)
        .await
}

pub async fn get_events_by_external_ids(
    pool: &PgPool,
    external_ids: &[String],
) -> Result<Vec<EventRow>, sqlx::Error> {
    if external_ids.is_empty() {
        return Ok(Vec::new());
    }

    sqlx::query_as::<_, EventRow>(
        r#"
        SELECT id, external_id, time_received, call_type, location, location_id
        FROM events
        WHERE external_id = ANY($1)
        "#,
    )
    .bind(external_ids)
    .fetch_all(pool)
    .await
}

pub async fn get_locations_by_raw_text(
    pool: &PgPool,
    raw_texts: &[String],
) -> Result<Vec<LocationRow>, sqlx::Error> {
    if raw_texts.is_empty() {
        return Ok(Vec::new());
    }

    sqlx::query_as::<_, LocationRow>(
        r#"
        SELECT id, raw_text, latitude, longitude
        FROM locations
        WHERE raw_text = ANY($1)
        "#,
    )
    .bind(raw_texts)
    .fetch_all(pool)
    .await
}

pub async fn get_or_create_location(
    tx: &mut Transaction<'_, Postgres>,
    raw_text: &str,
) -> Result<LocationRow, sqlx::Error> {
    sqlx::query_as::<_, LocationRow>(
        r#"
        INSERT INTO locations (raw_text)
        VALUES ($1)
        ON CONFLICT (raw_text) DO UPDATE SET raw_text = EXCLUDED.raw_text
        RETURNING id, raw_text, latitude, longitude
        "#,
    )
    .bind(raw_text)
    .fetch_one(&mut **tx)
    .await
}

pub async fn update_location_coordinates(
    tx: &mut Transaction<'_, Postgres>,
    location_id: i64,
    latitude: f64,
    longitude: f64,
) -> Result<LocationRow, sqlx::Error> {
    sqlx::query_as::<_, LocationRow>(
        r#"
        UPDATE locations
        SET latitude = $1, longitude = $2, updated_at = now()
        WHERE id = $3
        RETURNING id, raw_text, latitude, longitude
        "#,
    )
    .bind(latitude)
    .bind(longitude)
    .bind(location_id)
    .fetch_one(&mut **tx)
    .await
}

pub async fn create_event(
    tx: &mut Transaction<'_, Postgres>,
    external_id: &str,
    time_received: Timestamp,
    call_type: &str,
    location: &str,
    location_id: Option<i64>,
) -> Result<EventRow, sqlx::Error> {
    sqlx::query_as::<_, EventRow>(
        r#"
        INSERT INTO events (external_id, time_received, call_type, location, location_id)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id, external_id, time_received, call_type, location, location_id
        "#,
    )
    .bind(external_id)
    .bind(time_received.to_sqlx())
    .bind(call_type)
    .bind(location)
    .bind(location_id)
    .fetch_one(&mut **tx)
    .await
}

pub async fn get_responders_for_event(
    tx: &mut Transaction<'_, Postgres>,
    event_id: i64,
) -> Result<Vec<ResponderRow>, sqlx::Error> {
    sqlx::query_as::<_, ResponderRow>(
        r#"
        SELECT id, event_id, unit, dispatch_area, agency, created_at
        FROM responders
        WHERE event_id = $1
        "#,
    )
    .bind(event_id)
    .fetch_all(&mut **tx)
    .await
}

pub async fn create_responder(
    tx: &mut Transaction<'_, Postgres>,
    event_id: i64,
    unit: &str,
    dispatch_area: &str,
    agency: &str,
) -> Result<ResponderRow, sqlx::Error> {
    sqlx::query_as::<_, ResponderRow>(
        r#"
        INSERT INTO responders (event_id, unit, dispatch_area, agency)
        VALUES ($1, $2, $3, $4)
        RETURNING id, event_id, unit, dispatch_area, agency, created_at
        "#,
    )
    .bind(event_id)
    .bind(unit)
    .bind(dispatch_area)
    .bind(agency)
    .fetch_one(&mut **tx)
    .await
}

pub async fn latest_status(
    tx: &mut Transaction<'_, Postgres>,
    responder_id: i64,
) -> Result<Option<StatusEventRow>, sqlx::Error> {
    sqlx::query_as::<_, StatusEventRow>(
        r#"
        SELECT id, responder_id, status, status_order, created_at
        FROM responder_status_events
        WHERE responder_id = $1
        ORDER BY status_order DESC
        LIMIT 1
        "#,
    )
    .bind(responder_id)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn create_status_event(
    tx: &mut Transaction<'_, Postgres>,
    responder_id: i64,
    status: &str,
    status_order: i32,
) -> Result<StatusEventRow, sqlx::Error> {
    sqlx::query_as::<_, StatusEventRow>(
        r#"
        INSERT INTO responder_status_events (responder_id, status, status_order)
        VALUES ($1, $2, $3)
        RETURNING id, responder_id, status, status_order, created_at
        "#,
    )
    .bind(responder_id)
    .bind(status)
    .bind(status_order)
    .fetch_one(&mut **tx)
    .await
}
