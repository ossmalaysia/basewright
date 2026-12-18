#!/usr/bin/env python3
"""Run a long contract history in a temporary workspace in Chromium, using Python Playwright.

Usage: python3 scripts/history-smoke.py [path/to/basewright]
"""

from basewright_env import basewright_env, clean_engine_environment
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug/basewright"


def check_screen(browser, url, folder):
    # Seed a disposable local database so the browser has more than the old 200-row limit.
    import sqlite3
    from datetime import datetime, timedelta, timezone

    db = sqlite3.connect(Path(folder) / "basewright.db")
    notes = [
        "Allow warehouse leads to review deliveries with missing proof of receipt",
        "Add supplier lead times to the replenishment report",
        "Require approval when a quote exceeds the customer’s credit limit",
        "Show the remaining quantity on each order after a partial delivery",
        "Include the customer purchase order number on delivery notes",
        "Track outstanding payments by customer and due date",
        "Add a second reviewer for orders above RM 50,000",
        "Separate reserved stock from stock available for sale",
        "Add the promised dispatch date to the picking list",
        "Prevent duplicate invoice references during import",
    ]
    long_note = "Require a second review for large discounts. Sales staff can save a draft and attach the customer’s purchase order. The finance manager checks the payment terms and any overdue balances before releasing the order. Existing approved quotes keep their original terms."
    with db:
        for i in range(2, 226):
            when = datetime(2026, 12, 16, 8, 40, tzinfo=timezone.utc) - timedelta(minutes=(225 - i) * 95)
            note = {2: "Legacy 10%_rate", 222: long_note}.get(i, notes[(225 - i) % 10])
            db.execute(
                """INSERT INTO _contract_versions (yaml,applied_at,applied_by,note)
                SELECT yaml,?,?,? FROM _contract_versions WHERE version=1""",
                (when.isoformat(), ["maya", "noor", "dan"][i % 3] + "@example.org", note),
            )
    db.close()
    ctx = browser.new_context(
        base_url=url, viewport=dict(width=1440, height=1000), timezone_id="Asia/Kuala_Lumpur"
    )
    api = ctx.request
    assert api.post("/api/v1/auth/setup", data=dict(name="admin", password=secrets.token_urlsafe(24))).ok
    assert api.post("/api/v1/appearance", data=dict(design="modern")).ok
    data = api.get("/api/v1/versions").json()
    assert len(data["items"]) == 200 and data["current"] == 225
    assert api.get("/api/v1/versions?offset=220").json()["items"][-1]["version"] == 1
    assert api.get("/api/v1/versions?limit=oops").status == 400
    page = ctx.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.goto("/#/Contract")
    page.get_by_role("radio", name="Versions").click()
    rows = page.locator(".version-entry")
    expect(rows).to_have_count(10)
    expect(rows.first).to_contain_text("v225")
    expect(rows.first.get_by_role("button")).to_have_count(0)
    shots = basewright_env("SCREENSHOTS")
    if shots:
        page.screenshot(animations="disabled", path=str(Path(shots) / "history.png"))
    page.locator(".version-pages").get_by_role("button", name="Next").click()
    expect(rows.first).to_contain_text("v215")
    search = page.get_by_role("searchbox", name="Search versions")
    search.fill("10%_rate")
    expect(rows).to_have_count(1)
    expect(rows.first).to_contain_text("v2")
    search.fill("NOOR@")
    expect(rows).to_have_count(10)
    assert all("noor@example.org" in s for s in rows.all_inner_texts())
    search.fill("v222")
    expect(rows).to_have_count(1)
    rows.first.locator("summary").click()
    expect(rows.first.locator(".version-note")).to_have_text(long_note)
    for width in [820, 390]:
        page.set_viewport_size(dict(width=width, height=844))
        assert page.locator("#main").evaluate("e => e.scrollWidth <= e.clientWidth")
    if shots:
        page.screenshot(animations="disabled", path=str(Path(shots) / "history-mobile.png"))
    rows.first.get_by_role("button").click()
    page.get_by_role("button", name="Cancel").click()
    assert api.get("/api/v1/versions").json()["current"] == 225
    search.fill("v2")
    expect(rows.first.locator(".version-id")).to_have_text("v2")
    rows.first.locator("summary").click()
    rows.first.get_by_role("button").click()
    page.locator(".dialog-footer button").last.click()
    expect(page.locator("#main")).to_contain_text("Live version 226", timeout=15000)
    password = secrets.token_urlsafe(24)
    assert api.post("/api/v1/users", data=dict(name="builder", password=password, role="build")).ok
    builder = browser.new_context(base_url=url)
    assert builder.request.post("/api/v1/auth/login", data=dict(name="builder", password=password)).ok
    assert builder.request.post("/api/v1/versions/2/rollback", data={}).status == 403
    builder_page = builder.new_page()
    builder_page.goto("/#/Contract")
    builder_page.get_by_role("radio", name="Versions").click()
    builder_page.locator(".version-entry").nth(1).locator("summary").click()
    expect(builder_page.locator(".version-entry button")).to_have_count(0)
    builder.close()
    assert not errors, errors
    ctx.close()


def main():
    with tempfile.TemporaryDirectory() as wd, sync_playwright() as pw:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        shutil.copy(ROOT / "templates/crm/contract.yaml", Path(wd) / "contract.yaml")
        env = clean_engine_environment()
        server = subprocess.Popen(
            [BIN, "serve", "--host", "127.0.0.1", "--port", str(port)], cwd=wd, env=env, stdout=subprocess.DEVNULL
        )
        try:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            for _ in range(100):
                if server.poll() is not None:
                    raise RuntimeError("Temporary Basewright server exited")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            check_screen(browser, f"http://127.0.0.1:{port}", wd)
            browser.close()
            print("Passed history paging, search, long notes, responsive layouts and rollback")
        finally:
            server.terminate()
            server.wait(timeout=20)


if __name__ == "__main__":
    main()
