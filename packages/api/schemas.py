from datetime import datetime
from typing import Annotated

from pydantic import AwareDatetime, ConfigDict, Field, StringConstraints, model_validator
from sqlmodel import SQLModel


LocationText = Annotated[
    str, StringConstraints(strip_whitespace=True, min_length=1, max_length=500)
]
CallTypeText = Annotated[
    str, StringConstraints(strip_whitespace=True, min_length=1, max_length=200)
]
ShortLabelText = Annotated[
    str, StringConstraints(strip_whitespace=True, min_length=1, max_length=100)
]
StatusText = Annotated[
    str, StringConstraints(strip_whitespace=True, min_length=1, max_length=50)
]
ExternalIdHex = Annotated[
    str, StringConstraints(strip_whitespace=True, pattern=r"^[0-9a-f]{64}$")
]


class EventWithCoords(SQLModel):
    id: int
    external_id: str
    time_received: datetime
    call_type: str
    location: str
    location_id: int | None
    latitude: float | None
    longitude: float | None
    created_at: datetime
    updated_at: datetime


class ResponderStatusRead(SQLModel):
    status: str
    status_order: int
    created_at: datetime


class ResponderRead(SQLModel):
    unit: str
    dispatch_area: str
    agency: str
    created_at: datetime
    statuses: list[ResponderStatusRead] = []


class EventRespondersEnvelope(SQLModel):
    external_id: str
    responders: list[ResponderRead] = []


class IngestLocation(SQLModel):
    model_config = ConfigDict(extra="forbid")

    raw_text: LocationText
    latitude: float | None = Field(default=None, ge=-90.0, le=90.0, allow_inf_nan=False)
    longitude: float | None = Field(default=None, ge=-180.0, le=180.0, allow_inf_nan=False)

    @model_validator(mode="after")
    def validate_coordinate_pair(self) -> "IngestLocation":
        if (self.latitude is None) != (self.longitude is None):
            raise ValueError("latitude and longitude must both be provided or both be null")
        return self


class IngestEvent(SQLModel):
    model_config = ConfigDict(extra="forbid")

    external_id: ExternalIdHex
    time_received: AwareDatetime
    call_type: CallTypeText
    location: LocationText


class IngestResponder(SQLModel):
    model_config = ConfigDict(extra="forbid")

    external_id: ExternalIdHex
    unit: ShortLabelText
    agency: ShortLabelText
    dispatch_area: ShortLabelText
    created_at: AwareDatetime | None = None


class IngestStatusEvent(SQLModel):
    model_config = ConfigDict(extra="forbid")

    external_id: ExternalIdHex
    unit: ShortLabelText
    agency: ShortLabelText
    dispatch_area: ShortLabelText
    status: StatusText
    created_at: AwareDatetime | None = None


class IngestBatch(SQLModel):
    model_config = ConfigDict(extra="forbid")

    locations: list[IngestLocation] = Field(default_factory=list, max_length=500)
    events: list[IngestEvent] = Field(default_factory=list, max_length=500)
    responders: list[IngestResponder] = Field(default_factory=list, max_length=2000)
    status_events: list[IngestStatusEvent] = Field(default_factory=list, max_length=6000)

    @model_validator(mode="after")
    def validate_referential_integrity(self) -> "IngestBatch":
        location_keys = {loc.raw_text for loc in self.locations}
        event_keys = {evt.external_id for evt in self.events}
        responder_keys = {
            (r.external_id, r.unit, r.agency, r.dispatch_area) for r in self.responders
        }

        for evt in self.events:
            if evt.location not in location_keys:
                raise ValueError(
                    f"Event {evt.external_id} references unknown location {evt.location!r}"
                )

        for responder in self.responders:
            if responder.external_id not in event_keys:
                raise ValueError(
                    f"Responder {responder.unit!r} references unknown event {responder.external_id}"
                )

        for status_evt in self.status_events:
            if status_evt.external_id not in event_keys:
                raise ValueError(
                    f"Status event references unknown event {status_evt.external_id}"
                )
            key = (
                status_evt.external_id,
                status_evt.unit,
                status_evt.agency,
                status_evt.dispatch_area,
            )
            if key not in responder_keys:
                raise ValueError(
                    f"Status event references unknown responder {status_evt.unit!r} for event {status_evt.external_id}"
                )

        return self


class IngestSummary(SQLModel):
    model_config = ConfigDict(extra="forbid")

    locations_created: int
    locations_updated: int
    events_created: int
    responders_created: int
    status_events_created: int

