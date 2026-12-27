"""Export the previous public API contract, plus Rust-specific additions.

Run from the repository after changing API parameters or bumping the Rust
package version. The executable serves these assets without Python.
"""

import gc
import json
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))
from fastapi.testclient import TestClient

from codex_token_report.config import Settings
from codex_token_report.main import create_app


def export(home):
    backend = ROOT / "backend"
    version = tomllib.loads((backend / "Cargo.toml").read_text("utf-8"))["package"]["version"]
    app = create_app(Settings(codex_home=home, data_dir=home, codex_home_explicit=True))
    schema = app.openapi()
    schema["info"]["version"] = version
    paths = schema["paths"]
    paths["/api/scan"]["post"]["requestBody"] = {
        "required": False,
        "content": {
            "application/json": {
                "schema": {
                    "type": "object",
                    "properties": {
                        "background_prices": {"type": "boolean", "default": False},
                    },
                }
            }
        },
    }
    paths["/api/usage-events"] = {
        "get": {
            "summary": "Subscribe to completed usage scans",
            "operationId": "usage_events",
            "responses": {
                "200": {
                    "description": "Scan revisions",
                    "content": {"text/event-stream": {"schema": {"type": "string"}}},
                }
            },
        }
    }
    # Both servers use the local validation-error handler.
    for methods in paths.values():
        for operation in methods.values():
            responses = operation["responses"]
            if responses.pop("422", None):
                responses["400"] = {"description": "Invalid request parameters"}
    out = backend / "api"
    out.mkdir(exist_ok=True)
    (out / "openapi.json").write_text(
        json.dumps(schema, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    # Use the original docs pages and URLs, without starting background jobs.
    client = TestClient(app)
    for route, name in [
        ("/docs", "docs"),
        ("/docs/oauth2-redirect", "redirect"),
        ("/redoc", "redoc"),
    ]:
        html = client.get(route).raise_for_status().text
        lines = [line.rstrip() for line in html.strip().splitlines()]
        (out / f"{name}.html").write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    client.close()
    app.state.quota.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        export(Path(directory))
        gc.collect()
