import copy
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

# Ensure packages/api is on sys.path
API_DIR = Path(__file__).resolve().parent.parent
if str(API_DIR) not in sys.path:
    sys.path.insert(0, str(API_DIR))

from fastapi.testclient import TestClient
from sqlalchemy import BigInteger
from sqlalchemy.ext.compiler import compiles
from sqlalchemy.pool import StaticPool
from sqlmodel import SQLModel, Session, create_engine, select


@compiles(BigInteger, "sqlite")
def _compile_big_integer_sqlite(_element, _compiler, **_kw):
    return "INTEGER"

import config
from database import get_session
from db.models import Event, Location, Responder, ResponderStatusEvent
from main import create_app

REPO_ROOT = API_DIR.parent.parent
FIXTURE_PATH = REPO_ROOT / "test_data" / "ingest_batch_example.json"
TEST_TOKEN = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"


class IngestEndpointTests(unittest.TestCase):
    def setUp(self):
        self.engine = create_engine(
            "sqlite:///:memory:",
            connect_args={"check_same_thread": False},
            poolclass=StaticPool,
        )
        SQLModel.metadata.create_all(self.engine)

        def override_get_session():
            with Session(self.engine) as session:
                yield session

        self.app = create_app("DEV")
        self.app.dependency_overrides[get_session] = override_get_session
        self.client = TestClient(self.app)
        self.fixture = json.loads(FIXTURE_PATH.read_text(encoding="utf-8"))

    def tearDown(self):
        self.app.dependency_overrides.clear()
        self.engine.dispose()

    def _auth_headers(self, token: str = TEST_TOKEN) -> dict[str, str]:
        return {"Authorization": f"Bearer {token}"}

    def test_returns_503_when_ingest_api_key_unconfigured(self):
        with patch.object(config, "INGEST_API_KEY", None):
            resp = self.client.post(
                "/ingest/events",
                json=self.fixture,
                headers=self._auth_headers(),
            )
        self.assertEqual(resp.status_code, 503)

    def test_rejects_missing_malformed_or_wrong_bearer_token_with_401(self):
        with patch.object(config, "INGEST_API_KEY", TEST_TOKEN):
            missing = self.client.post("/ingest/events", json=self.fixture)
            malformed = self.client.post(
                "/ingest/events",
                json=self.fixture,
                headers={"Authorization": f"Basic {TEST_TOKEN}"},
            )
            wrong = self.client.post(
                "/ingest/events",
                json=self.fixture,
                headers=self._auth_headers("wrong-token"),
            )

        for resp in (missing, malformed, wrong):
            self.assertEqual(resp.status_code, 401)
            self.assertEqual(resp.headers.get("www-authenticate"), "Bearer")

    def test_ingest_fixture_and_idempotent_replay(self):
        with patch.object(config, "INGEST_API_KEY", TEST_TOKEN):
            first = self.client.post(
                "/ingest/events",
                json=self.fixture,
                headers=self._auth_headers(),
            )
            replay = self.client.post(
                "/ingest/events",
                json=self.fixture,
                headers=self._auth_headers(),
            )

        self.assertEqual(first.status_code, 200)
        self.assertEqual(
            first.json(),
            {
                "locations_created": 1,
                "locations_updated": 0,
                "events_created": 1,
                "responders_created": 2,
                "status_events_created": 3,
            },
        )
        self.assertEqual(replay.status_code, 200)
        self.assertEqual(
            replay.json(),
            {
                "locations_created": 0,
                "locations_updated": 0,
                "events_created": 0,
                "responders_created": 0,
                "status_events_created": 0,
            },
        )

        with Session(self.engine) as session:
            self.assertEqual(len(session.exec(select(Location)).all()), 1)
            self.assertEqual(len(session.exec(select(Event)).all()), 1)
            self.assertEqual(len(session.exec(select(Responder)).all()), 2)
            self.assertEqual(len(session.exec(select(ResponderStatusEvent)).all()), 3)

    def test_coordinate_update_persists_and_null_does_not_overwrite(self):
        with patch.object(config, "INGEST_API_KEY", TEST_TOKEN):
            self.client.post(
                "/ingest/events",
                json=self.fixture,
                headers=self._auth_headers(),
            )

            null_coords = copy.deepcopy(self.fixture)
            null_coords["locations"][0]["latitude"] = None
            null_coords["locations"][0]["longitude"] = None
            r_null = self.client.post(
                "/ingest/events",
                json=null_coords,
                headers=self._auth_headers(),
            )

            updated_coords = copy.deepcopy(self.fixture)
            updated_coords["locations"][0]["latitude"] = 37.55
            updated_coords["locations"][0]["longitude"] = -77.45
            r_update = self.client.post(
                "/ingest/events",
                json=updated_coords,
                headers=self._auth_headers(),
            )

        self.assertEqual(r_null.status_code, 200)
        self.assertEqual(r_null.json()["locations_updated"], 0)
        self.assertEqual(r_update.status_code, 200)
        self.assertEqual(r_update.json()["locations_updated"], 1)

        with Session(self.engine) as session:
            loc = session.exec(select(Location).where(Location.raw_text == "100 MAIN ST")).one()
            self.assertAlmostEqual(loc.latitude, 37.55)
            self.assertAlmostEqual(loc.longitude, -77.45)

    def test_ignores_lower_or_equal_status_and_appends_higher_status(self):
        with patch.object(config, "INGEST_API_KEY", TEST_TOKEN):
            self.client.post(
                "/ingest/events",
                json=self.fixture,
                headers=self._auth_headers(),
            )

            followup = copy.deepcopy(self.fixture)
            followup["responders"] = [followup["responders"][0]]
            followup["status_events"] = [
                {
                    "external_id": self.fixture["events"][0]["external_id"],
                    "unit": "250",
                    "agency": "RPD",
                    "dispatch_area": "Precinct 2",
                    "status": "DISPATCHED",
                    "created_at": "2026-07-04T18:52:00Z",
                },
                {
                    "external_id": self.fixture["events"][0]["external_id"],
                    "unit": "250",
                    "agency": "RPD",
                    "dispatch_area": "Precinct 2",
                    "status": "ARRIVED",
                    "created_at": "2026-07-04T18:53:00Z",
                },
            ]
            resp = self.client.post(
                "/ingest/events",
                json=followup,
                headers=self._auth_headers(),
            )

        self.assertEqual(resp.status_code, 200)
        self.assertEqual(resp.json()["status_events_created"], 1)

        with Session(self.engine) as session:
            responder = session.exec(
                select(Responder).where(Responder.unit == "250")
            ).one()
            orders = [
                row.status_order
                for row in session.exec(
                    select(ResponderStatusEvent)
                    .where(ResponderStatusEvent.responder_id == responder.id)
                    .order_by(ResponderStatusEvent.status_order.asc())
                ).all()
            ]
            self.assertEqual(orders, [1, 2, 3])

    def test_validation_rejects_malformed_and_oversized_payloads(self):
        bad_ext_id = copy.deepcopy(self.fixture)
        bad_ext_id["events"][0]["external_id"] = "NOTHEX"
        bad_ext_id["responders"][0]["external_id"] = "NOTHEX"
        bad_ext_id["responders"][1]["external_id"] = "NOTHEX"
        for se in bad_ext_id["status_events"]:
            se["external_id"] = "NOTHEX"

        bad_lat = copy.deepcopy(self.fixture)
        bad_lat["locations"][0]["latitude"] = 91.0

        dangling_ref = copy.deepcopy(self.fixture)
        dangling_ref["locations"] = []

        extra_field = copy.deepcopy(self.fixture)
        extra_field["unexpected"] = True

        oversized = {
            "locations": [
                {"raw_text": f"LOC {i}", "latitude": None, "longitude": None}
                for i in range(501)
            ],
            "events": [],
            "responders": [],
            "status_events": [],
        }

        nan_body = json.dumps(self.fixture).replace("37.5407", "NaN")

        with patch.object(config, "INGEST_API_KEY", TEST_TOKEN):
            for payload in (bad_ext_id, bad_lat, dangling_ref, extra_field, oversized):
                resp = self.client.post(
                    "/ingest/events",
                    json=payload,
                    headers=self._auth_headers(),
                )
                self.assertEqual(resp.status_code, 422)

            nan_resp = self.client.post(
                "/ingest/events",
                content=nan_body,
                headers={**self._auth_headers(), "Content-Type": "application/json"},
            )
            self.assertEqual(nan_resp.status_code, 422)


if __name__ == "__main__":
    unittest.main()
