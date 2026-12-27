#!/usr/bin/env python3
"""Run a temporary CRM workspace in Chromium, using Python Playwright.

Usage: python3 scripts/appearance-smoke.py [path/to/basewright]
"""

from basewright_env import clean_engine_environment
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


def check_screen(browser, url):
    password = secrets.token_urlsafe(24)
    seed = browser.new_context(base_url=url)
    api = seed.request
    assert api.post("/api/v1/auth/setup", data={"name": "admin", "password": password}).ok
    assert api.post("/api/v1/records/Company", data={"name": "Save", "industry": "Retail"}).ok
    seed.close()

    ctx = browser.new_context(base_url=url, viewport={"width": 1440, "height": 1024})
    page = ctx.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.goto("/#/Settings")
    with page.expect_navigation():
        page.locator("#si select").select_option("ms")
    expect(page.locator("#si [autocomplete=username]")).to_be_focused()
    page.locator("#si [autocomplete=username]").fill("admin")
    page.locator("#si [autocomplete=current-password]").fill(password)
    page.get_by_role("button", name="Log masuk", exact=True).click()
    page.wait_for_selector("html[data-design=classic] .design-options")
    expect(page.locator("#main h2")).to_contain_text("Tetapan")
    with page.expect_navigation():
        page.locator("#main select[aria-label]").first.select_option("en")
    page.get_by_role("radio", name="Modern Workspace").check()
    page.get_by_role("button", name="Apply design").click()
    page.wait_for_selector("html[data-design=modern]")
    page.goto("/#/Company")
    with page.expect_navigation():
        page.locator(".nav-footer select").select_option("zh-CN")
    page.wait_for_selector("html[lang=zh-CN][data-design=modern] tbody tr")
    expect(page.locator("#main h2")).to_contain_text("公司")
    # The embedded workspace and this native screen use the same layout
    # selector, translated controls and contract-driven fields.
    picker = page.locator("#main .page-header select")
    for mode, row in [
        ("board", ".lane-card"),
        ("cards", ".record-cards .rc"),
        ("grid", ".edit-grid tbody tr"),
        ("auto", ".directory-label"),
    ]:
        picker.select_option(mode)
        expect(page.locator(row).first).to_contain_text("Save")
    # A customer named like a UI button must keep its name.
    page.locator(".directory-label strong").get_by_text("Save", exact=True).click()
    expect(page.locator(".record-inspector .profile-name h2")).to_have_text("Save")
    page.set_viewport_size({"width": 834, "height": 1194})
    page.goto("/#/Summaries/overview")
    page.wait_for_selector(".overview-metric")
    assert not page.locator(".calendar-preview table").count()
    page.set_viewport_size({"width": 390, "height": 844})
    page.goto("/#/Company")
    page.locator("#main a.list-item").first.click()
    expect(page.locator(".phone-profile .profile-name h2")).to_have_text("Save")
    assert page.locator("#main").evaluate("e => e.scrollWidth <= e.clientWidth")
    # The search answer stays under the box, above a phone's keyboard, and goes away with the text it is about.
    page.keyboard.press("Control+k")
    search, answer = page.locator("#pal input"), page.locator("#pal .dialog-footer")
    search.fill("zzzz")
    expect(answer).to_contain_text("Nothing found for “zzzz”.")
    box, below = search.bounding_box(), answer.bounding_box()
    assert below["y"] - box["y"] - box["height"] < 100, (box, below)
    search.fill("")
    expect(answer).not_to_contain_text("Nothing found")
    search.press("Escape")
    expect(search).to_have_count(0)
    # A notice waits while a sheet is open, because it would lie over the sheet's buttons.
    page.locator(".phone-profile .profile-actions a").first.click()
    page.locator(".property-edit").first.click()
    sheet = page.locator(".record-field-sheet")
    expect(sheet).to_be_visible()
    row = ctx.request.get("/api/v1/records/Company").json()["items"][0]
    assert ctx.request.patch(f"/api/v1/records/Company/{row['id']}", data={"version": row["version"], "employees": 12}).ok
    notice = page.locator("#record-update")
    expect(notice).to_be_attached(timeout=15000)
    expect(notice).to_be_hidden()
    sheet.locator(".btn-primary").click()
    expect(sheet).to_have_count(0)
    expect(notice).to_be_visible()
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
            [BIN, "serve", "--host", "127.0.0.1", "--port", str(port)],
            cwd=wd,
            env=env,
            stdout=subprocess.DEVNULL,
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
            check_screen(browser, f"http://127.0.0.1:{port}")
            browser.close()
            print("Passed sign-in, design switching, three languages and three viewport sizes")
        finally:
            server.terminate()
            server.wait(timeout=20)


if __name__ == "__main__":
    main()
