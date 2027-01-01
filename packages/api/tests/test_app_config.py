from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

# Ensure packages/api is on sys.path
API_DIR = Path(__file__).resolve().parent.parent
if str(API_DIR) not in sys.path:
    sys.path.insert(0, str(API_DIR))

from fastapi.testclient import TestClient

import config
from main import create_app


class AppConfigTests(unittest.TestCase):
    def test_dev_exposes_openapi_and_docs(self):
        app = create_app("DEV")
        client = TestClient(app)

        for path in ("/openapi.json", "/docs", "/redoc"):
            response = client.get(path)
            self.assertEqual(response.status_code, 200, f"Expected 200 for {path}")

    def test_prod_disables_openapi_and_docs_even_with_built_spa(self):
        with TemporaryDirectory() as tmpdir:
            tmp_app_dir = Path(tmpdir)
            (tmp_app_dir / "index.html").write_text("<html><body>SPA</body></html>", encoding="utf-8")

            with patch.object(config, "APP_DIR", tmp_app_dir):
                app = create_app("PROD")
                client = TestClient(app)

                for path in ("/openapi.json", "/docs", "/docs/oauth2-redirect", "/redoc"):
                    response = client.get(path)
                    self.assertEqual(response.status_code, 404, f"Expected 404 for {path}")

                # Non-doc SPA routes still fall back to index.html in production.
                spa_response = client.get("/some-client-route")
                self.assertEqual(spa_response.status_code, 200)
                self.assertIn("SPA", spa_response.text)

    def test_prod_rejects_short_ingest_api_key_without_leaking_secret(self):
        short_secret = "too-short-secret-value"
        with patch.object(config, "INGEST_API_KEY", short_secret):
            with self.assertRaises(RuntimeError) as ctx:
                create_app("PROD")

        self.assertNotIn(short_secret, str(ctx.exception))
        self.assertIn("32", str(ctx.exception))

    def test_parse_ingest_api_key_normalizes_empty_and_whitespace(self):
        self.assertIsNone(config.parse_ingest_api_key(None))
        self.assertIsNone(config.parse_ingest_api_key(""))
        self.assertIsNone(config.parse_ingest_api_key("   \t\n  "))
        self.assertEqual(config.parse_ingest_api_key("  valid-key  "), "valid-key")


if __name__ == "__main__":
    unittest.main()
