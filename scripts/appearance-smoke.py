#!/usr/bin/env python3
"""Run a temporary CRM workspace in Chromium, using Python Playwright.

Usage: python3 scripts/appearance-smoke.py [path/to/keelson]
"""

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
BIN = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug/keelson"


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
    assert not errors, errors
    ctx.close()


def main():
    with tempfile.TemporaryDirectory() as wd, sync_playwright() as pw:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        shutil.copy(ROOT / "templates/crm/contract.yaml", Path(wd) / "contract.yaml")
        env = {k: v for k, v in os.environ.items() if not k.startswith("KEELSON") and k != "DATABASE_URL"}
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
                    raise RuntimeError("Temporary Keelson server exited")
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
