from collections import defaultdict
from datetime import datetime, timezone
import logging

from fastapi import HTTPException
from sqlalchemy.exc import SQLAlchemyError
from sqlmodel import Session, select

from db.models import Event, Location, Responder, ResponderStatusEvent, STATUS_ORDER
from schemas import IngestBatch, IngestStatusEvent, IngestSummary

logger = logging.getLogger(__name__)


def _upsert_locations(
    session: Session,
    batch: IngestBatch,
    now: datetime,
) -> tuple[dict[str, Location], int, int]:
    locations_by_raw_text: dict[str, Location] = {}
    created = 0
    updated = 0

    for item in batch.locations:
        loc = locations_by_raw_text.get(item.raw_text)
        if loc is None:
            loc = session.exec(
                select(Location).where(Location.raw_text == item.raw_text)
            ).first()

        if loc is None:
            loc = Location(
                raw_text=item.raw_text,
                latitude=item.latitude,
                longitude=item.longitude,
                created_at=now,
                updated_at=now,
            )
            session.add(loc)
            session.flush()
            created += 1
        elif (
            item.latitude is not None
            and item.longitude is not None
            and (loc.latitude != item.latitude or loc.longitude != item.longitude)
        ):
            loc.latitude = item.latitude
            loc.longitude = item.longitude
            loc.updated_at = now
            session.add(loc)
            session.flush()
            updated += 1

        locations_by_raw_text[item.raw_text] = loc

    return locations_by_raw_text, created, updated


def _upsert_events(
    session: Session,
    batch: IngestBatch,
    locations_by_raw_text: dict[str, Location],
    now: datetime,
) -> tuple[dict[str, Event], int]:
    events_by_external_id: dict[str, Event] = {}
    created = 0

    for item in batch.events:
        event = events_by_external_id.get(item.external_id)
        if event is None:
            event = session.exec(
                select(Event).where(Event.external_id == item.external_id)
            ).first()

        loc_id = locations_by_raw_text[item.location].id
        if event is None:
            event = Event(
                external_id=item.external_id,
                time_received=item.time_received,
                call_type=item.call_type,
                location=item.location,
                location_id=loc_id,
                created_at=now,
                updated_at=now,
            )
            session.add(event)
            session.flush()
            created += 1
        elif event.location_id is None and loc_id is not None:
            event.location_id = loc_id
            event.updated_at = now
            session.add(event)
            session.flush()

        events_by_external_id[item.external_id] = event

    return events_by_external_id, created


def _upsert_responders(
    session: Session,
    batch: IngestBatch,
    events_by_external_id: dict[str, Event],
    now: datetime,
) -> tuple[dict[tuple[str, str, str, str], Responder], int]:
    responders_by_key: dict[tuple[str, str, str, str], Responder] = {}
    created = 0

    for item in batch.responders:
        key = (item.external_id, item.unit, item.agency, item.dispatch_area)
        responder = responders_by_key.get(key)
        if responder is None:
            event = events_by_external_id[item.external_id]
            responder = session.exec(
                select(Responder).where(
                    Responder.event_id == event.id,
                    Responder.unit == item.unit,
                    Responder.agency == item.agency,
                    Responder.dispatch_area == item.dispatch_area,
                )
            ).first()

        if responder is None:
            event = events_by_external_id[item.external_id]
            responder = Responder(
                event_id=event.id,
                unit=item.unit,
                dispatch_area=item.dispatch_area,
                agency=item.agency,
                created_at=item.created_at or now,
            )
            session.add(responder)
            session.flush()
            created += 1

        responders_by_key[key] = responder

    return responders_by_key, created


def _append_status_events(
    session: Session,
    batch: IngestBatch,
    responders_by_key: dict[tuple[str, str, str, str], Responder],
    now: datetime,
) -> int:
    grouped: dict[tuple[str, str, str, str], list[tuple[int, int, IngestStatusEvent]]] = defaultdict(
        list
    )
    for idx, item in enumerate(batch.status_events):
        key = (item.external_id, item.unit, item.agency, item.dispatch_area)
        order = STATUS_ORDER.get(item.status.upper(), 0)
        grouped[key].append((order, idx, item))

    created = 0
    for key, items in grouped.items():
        responder = responders_by_key[key]
        current_max = session.exec(
            select(ResponderStatusEvent.status_order)
            .where(ResponderStatusEvent.responder_id == responder.id)
            .order_by(ResponderStatusEvent.status_order.desc())
            .limit(1)
        ).first()

        items.sort(key=lambda entry: (entry[0], entry[1]))
        for order, _, item in items:
            if current_max is None or order > current_max:
                session.add(
                    ResponderStatusEvent(
                        responder_id=responder.id,
                        status=item.status,
                        status_order=order,
                        created_at=item.created_at or now,
                    )
                )
                current_max = order
                created += 1

    return created


def ingest_batch(session: Session, batch: IngestBatch) -> IngestSummary:
    """Persist a poll-cycle delta batch inside a single database transaction."""
    now = datetime.now(timezone.utc)
    try:
        locations_by_raw_text, locations_created, locations_updated = _upsert_locations(
            session, batch, now
        )
        events_by_external_id, events_created = _upsert_events(
            session, batch, locations_by_raw_text, now
        )
        responders_by_key, responders_created = _upsert_responders(
            session, batch, events_by_external_id, now
        )
        status_events_created = _append_status_events(
            session, batch, responders_by_key, now
        )
        session.commit()
    except SQLAlchemyError as exc:
        session.rollback()
        logger.exception("Database error during batch ingest")
        raise HTTPException(status_code=500, detail="Ingest failed") from exc

    return IngestSummary(
        locations_created=locations_created,
        locations_updated=locations_updated,
        events_created=events_created,
        responders_created=responders_created,
        status_events_created=status_events_created,
    )
