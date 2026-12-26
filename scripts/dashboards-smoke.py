#!/usr/bin/env python3
"""Check dashboards in a disposable accounting workspace with Python Playwright."""

import argparse
import json
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from itertools import product
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from basewright_env import clean_engine_environment

ROOT = Path(__file__).resolve().parents[1]
API = "/api/v1/"
BOARD = "owner_dashboard"
TODAY = datetime.now(timezone(timedelta(hours=8))).date()
START = TODAY - timedelta(days=89)
LANGUAGES = {"en": "Owner dashboard", "ms": "Papan pemuka pemilik", "zh-CN": "业主仪表板"}


def request(client, method, path, data=None):
    response = client.fetch(API + path, method=method, data=data)
    if not response.ok:
        raise RuntimeError(f"{method} {path}: {response.status} {response.text()}")
    return response.json() if response.body() else None


def smoke_contract():
    # Only the scratch copy needs a reader without ledger rights and daily buckets.
    text = (ROOT / "templates/accounting/contract.yaml").read_text()
    # The reconciliation rule reads postings too, so remove its output from this role.
    start = text.index("\n  ReconLine:\n")
    posting = text.index("\n  Posting:\n")
    text = text[:start] + text[start:posting].replace("roles: [clerk, auditor]", "roles: [clerk]") + text[posting:]
    posting = text.index("\n  Posting:\n")
    rule = "roles: [auditor, acct_bot], allow: [read]"
    pos = text.index(rule, posting, text.index("\nviews:\n", posting))
    text = text[:pos] + text[pos:].replace(rule, "roles: [acct_bot], allow: [read]", 1)
    return text.replace("\nviews:\n", """
views:
  daily_sales:
    label: Daily sales
    on: Posting
    where: "category == 'SALES'"
    date: date
    group_by: ["day(date)"]
    measures: { sales: "sum(pl_amount)" }
    layout: bar
  daily_check:
    label: Daily postings
    layout: dashboard
    period: last_90_days
    tiles:
      - {view: daily_sales, width: 4}
      - {view: trial_balance}
""", 1)


def seed(api, password, *, reader=True):
    def create(entity, **data):
        return request(api, "POST", "records/" + entity, data)["id"]

    def move(entity, key, status):
        request(api, "PATCH", f"records/{entity}/{key}", {"status": status})

    request(api, "POST", "auth/setup", {"name": "admin", "password": password})
    if reader:
        request(api, "POST", "users", {"name": "reader", "password": password, "role": "use"})
        request(api, "POST", "users/reader/roles", {"roles": ["auditor"]})
    # Opening the financial year makes the periods. Do not import ledger rows.
    for year in range(TODAY.year - 2, TODAY.year + 1):
        key = create("FiscalYear", code=f"FY{year}", starts=f"{year}-01-01")
        move("FiscalYear", key, "OPEN")
    periods = {r["code"]: r["id"] for r in request(api, "GET", "records/FiscalPeriod?limit=50")["items"]}

    def account(code, name, category):
        return create("Account", code=code, name=name, category=category)

    bank = account("1010", "Bank", "BANK")
    ar = account("1100", "Receivables", "RECEIVABLE")
    sales = account("4010", "Sales", "SALES")
    customers = [create("Customer", name=name, ar_account=ar) for name in
                 ("Sample Trading", "Sample Supplies", "Sample Services", "Sample Retail", "Sample Wholesale")]
    issued = {}
    # Oldest month first. Split this month's sales across the five customers.
    previous_year = [12400, 9850, 13720, 10640, 15800, 17250, 14120, 18640, 16350, 12980, 15300, 14250]
    recent_year = [13980, 11800, 16420, 15950, 18200, 15160, 18900, 20450, 17300, 21750, 18400,
                   (6450, 3890, 5120, 2750, 4350)]
    # Months back: (days overdue today, balance after the receipt).
    # Even on the first of a month these due dates follow the invoice on the first.
    overdue = {1: (15, 4800), 2: (45, 3250), 3: (75, 1960), 4: (105, 850)}
    date = TODAY
    for index, sales_month in enumerate(reversed(previous_year + recent_year)):
        if index:
            date = (date.replace(day=1) - timedelta(days=1)).replace(day=1)
        due = date + timedelta(days=21)
        balance = 0
        if index in overdue:
            days, balance = overdue[index]
            due = TODAY - timedelta(days=days)
        for item, amount in enumerate(sales_month if index == 0 else [sales_month]):
            customer = customers[(index + item) % len(customers)]
            invoice = create("SalesInvoice", date=date.isoformat(), customer=customer,
                             due_date=due.isoformat(), period=periods[date.strftime("%Y-%m")])
            create("SalesInvoiceLine", invoice=invoice, description="Service", qty=1,
                   unit_price=amount, account=sales)
            move("SalesInvoice", invoice, "ISSUED")
            issued[invoice] = (date, customer)
            if index:
                paid_on = date + timedelta(days=10)
                receipt = create("Receipt", date=paid_on.isoformat(), bank_account=bank, customer=customer,
                                 period=periods[paid_on.strftime("%Y-%m")])
                create("ReceiptLine", receipt=receipt, kind="INVOICE", invoice=invoice, amount=amount - balance)
                move("Receipt", receipt, "POSTED")

    costs = [("Rent", 3600, 3600), ("Delivery", 1280, 970), ("Utilities", 745, 810), ("Printing", 390, 625)]
    last_month = (TODAY.replace(day=1) - timedelta(days=1)).replace(day=1)
    for index, (name, current, prior) in enumerate(costs):
        cost = account(str(6010 + index), name, "EXPENSE")
        for date, amount in ((TODAY, current), (last_month, prior)):
            entry = create("JournalEntry", date=date.isoformat(), description=name,
                           period=periods[date.strftime("%Y-%m")])
            create("JournalLine", entry=entry, account=cost, debit=amount)
            create("JournalLine", entry=entry, account=bank, credit=amount)
            move("JournalEntry", entry, "POSTED")

    def postings(category):
        return request(api, "GET", "records/Posting?category=" + category + "&limit=50")["items"]

    revenue = postings("SALES")
    expenses = postings("EXPENSE")
    assert len(revenue) == len(issued), revenue
    assert len(expenses) == len(costs) * 2, expenses
    return customers[0], issued, revenue, expenses


def open_board(page, name, count):
    page.goto("/#/Dashboard/" + name)
    grid = page.locator(".dashboard-grid")
    page.wait_for_selector(".dashboard-grid .view-chart")
    assert grid.locator(":scope > .card").count() == count, grid.inner_text()
    if name == BOARD:
        page.wait_for_function("n => document.querySelectorAll('.dashboard-grid .view-chart').length === n", arg=count)
    else:
        grid.locator(".chart-plot svg").wait_for()
    return grid


def change(page, board, action):
    with page.expect_response(lambda r: urlsplit(r.url).path == API + "views/" + board) as pending:
        action()
    response = pending.value
    assert response.ok, response.text()
    page.wait_for_selector(".dashboard-grid:not([aria-busy])")
    return response.json()


def set_bound(page, board, index, date):
    field = page.locator(".dashboard-controls input[type=date]").nth(index)
    change(page, board, lambda: field.evaluate(
        "(input, value) => {input.value = value; input.dispatchEvent(new Event('change'))}", date.isoformat()))


def custom_dates(page, board, start, end):
    controls = page.locator(".dashboard-controls")
    change(page, board, lambda: controls.locator("select").first.select_option("custom"))
    set_bound(page, board, 0, start)
    set_bound(page, board, 1, end)
    assert "from=" + start.isoformat() in page.url and "to=" + end.isoformat() in page.url


def check_sheet(page, view, trigger, groups, ids, query):
    # Check both the engine's group answer and the records rendered in the sheet.
    with page.expect_response(lambda r: urlsplit(r.url).path == API + "views/" + view
                              and "group." in r.url) as pending:
        trigger()
    response = pending.value
    assert response.ok, response.text()
    args = parse_qs(urlsplit(response.url).query)
    for field, value in groups.items():
        assert json.loads(args["group." + field][0]) == value, args
    for key, value in query.items():
        assert args[key] == [value], args
    assert sorted(response.json()["records"]) == sorted(ids), response.text()
    dialog = page.get_by_role("dialog")
    entity = "SalesInvoice" if view == "receivables_ageing" else "Posting"
    for key in ids:
        dialog.locator(f'a[href="#/{entity}/{key}"]').first.wait_for(state="attached")
    links = dialog.locator(f'a[href^="#/{entity}/"]').evaluate_all("links => links.map(a => a.hash.split('/').pop())")
    assert set(links) == set(ids), links
    page.keyboard.press("Escape")
    dialog.wait_for(state="detached")


def check_width(page):
    assert page.evaluate("""() => [document.documentElement, document.body, document.querySelector('#main')]
        .every(el => el.scrollWidth <= el.clientWidth + 1)"""), page.url


def check_owner(page, customer, issued, postings, expenses):
    cards = page.locator(".dashboard-grid > .card")
    for index, selector in enumerate((".chart-number", ".chart-number", ".chart-number",
                                      ".chart-plot svg", ".chart-ring svg", ".chart-plot svg", "table")):
        cards.nth(index).locator(selector).first.wait_for()
    check_width(page)
    for i in (3, 4, 5):
        card = cards.nth(i)
        card.locator(".chart-switch").click()
        card.locator("table").first.wait_for()
        check_width(page)
        card.locator(".chart-switch").click()
        card.locator("svg [data-mark]").first.wait_for()
    # Compare the month and slice with independent postings saved during setup.
    point = cards.nth(3).locator("svg [data-point][role=button]").last
    month = TODAY.strftime("%Y-%m")
    ids = [r["id"] for r in postings if r["date"].startswith(month)]
    assert ids
    check_sheet(page, "monthly_sales", lambda: point.press("Enter"), {"month(date)": month}, ids, {})
    slice_ = cards.nth(4).locator(".chart-entry[data-mark]").first
    account = json.loads(json.loads(slice_.get_attribute("data-mark"))[1])[0][0]
    ids = [r["id"] for r in expenses if r["account"] == account and r["date"].startswith(month)]
    assert ids
    check_sheet(page, "spending", lambda: slice_.press("Enter"), {"account": account}, ids, {})
    custom_dates(page, BOARD, START, TODAY)
    controls = page.locator(".dashboard-controls")
    controls.locator("input[role=combobox]").fill("Sample Trading")
    result = change(page, BOARD, lambda: controls.locator(".ref-option").filter(has_text="Sample Trading").first.click())
    assert result["filters_applied"]["customer"] == customer, result
    pivot = cards.nth(6).locator("td [data-mark]").first
    pivot.wait_for()
    age = json.loads(json.loads(pivot.get_attribute("data-mark"))[1])[1][0]
    records = request(page.request, "GET", "records/SalesInvoice?customer=" + customer + "&limit=50")["items"]
    ids = [r["id"] for r in records if r["outstanding"] > 0 and r["age"] == age]
    assert ids
    check_sheet(page, "receivables_ageing", lambda: pivot.press("Enter"),
                {"age": age, "customer": customer}, ids, {"customer": customer})
    bar = cards.nth(5).locator("svg [data-mark]").first
    client = json.loads(json.loads(bar.get_attribute("data-mark"))[1])[0][0]
    expected = [p["id"] for p in postings if issued[p["sales_invoice"]][1] == client
                and START <= issued[p["sales_invoice"]][0] <= TODAY]
    assert expected
    check_sheet(page, "top_customers", lambda: bar.press("Enter"), {"sales_invoice.customer": client},
                expected, {"from": START.isoformat(), "to": TODAY.isoformat()})
    check_width(page)
    # Both dated numbers have comparison settings but no future postings.
    later = TODAY + timedelta(days=1)
    set_bound(page, BOARD, 1, later)
    set_bound(page, BOARD, 0, later)
    for index in (0, 1):
        card = cards.nth(index)
        card.locator(".view-chart .field-hint").first.wait_for()
        assert not card.locator(".empty, .chart-number").count(), card.inner_text()
    check_width(page)


def check_days(page, postings):
    grid = open_board(page, "daily_check", 2)
    marks = grid.locator("svg [data-mark]")
    page.wait_for_function("document.querySelectorAll('.dashboard-grid svg [data-mark]').length === 90")
    grid.locator(":scope > .card").last.locator("tbody tr:visible, .sum-list .list-item:visible").first.wait_for()
    check_width(page)
    last = marks.last
    last.focus()
    page.keyboard.press("ArrowLeft")
    assert marks.nth(88).evaluate("el => el === document.activeElement")
    page.keyboard.press("End")
    assert last.evaluate("el => el === document.activeElement")
    ids = [p["id"] for p in postings if p["date"] == TODAY.isoformat()]
    assert ids
    bounds = {"from": START.isoformat(), "to": TODAY.isoformat()}
    group = {"day(date)": TODAY.isoformat()}
    check_sheet(page, "daily_sales", lambda: page.keyboard.press("Enter"), group, ids, bounds)
    # At phone width several adjacent hit rectangles overlap. Click the actual column centre.
    target = last.locator("rect.chart-fill")
    target.scroll_into_view_if_needed()
    box = target.bounding_box()
    assert box
    check_sheet(page, "daily_sales", lambda: page.mouse.click(box["x"] + box["width"] / 2,
                box["y"] + box["height"] / 2), group, ids, bounds)
    custom_dates(page, "daily_check", TODAY - timedelta(days=410), TODAY)
    grid.locator(":scope > .card").first.locator(".card-body > strong").wait_for()
    assert grid.locator(":scope > .card").first.locator(".view-chart").count() == 0
    grid.locator(":scope > .card").last.locator("tbody tr:visible, .sum-list .list-item:visible").first.wait_for()
    check_width(page)


def check_screen(browser, url):
    session = browser.new_context(base_url=url)
    password = secrets.token_urlsafe(24)
    fixtures = seed(session.request, password)
    reader = browser.new_context(base_url=url)
    request(reader.request, "POST", "auth/login", {"name": "reader", "password": password})
    failures = []
    for design, theme, language, width in product(("classic", "modern"), ("light", "dark"),
                                                  LANGUAGES, (390, 820, 1280)):
        if (theme, language, width) == ("light", "en", 390):
            request(session.request, "POST", "appearance", {"design": design})
        ctx = browser.new_context(base_url=url, storage_state=session.storage_state(),
                                  viewport={"width": width, "height": 844}, color_scheme=theme,
                                  service_workers="block")
        try:
            page = ctx.new_page()
            page.set_default_timeout(12000)
            page.on("pageerror", lambda error: failures.append(str(error)))
            page.on("request", lambda req: failures.append(req.url) if req.url.startswith(("http:", "https:")) and not req.url.startswith(url + "/") else None)
            page.add_init_script(f"localStorage.setItem('basewright.language', '{language}')")
            print(design, theme, language, width, flush=True)
            grid = open_board(page, BOARD, 7)
            page.wait_for_selector(f'html[data-design={design}][lang="{language}"] .dashboard-grid .chart-plot svg')
            assert page.title() == LANGUAGES[language], page.title()
            assert page.evaluate("matchMedia('(prefers-color-scheme: dark)').matches") == (theme == "dark")
            grid.locator(".chart-ring svg").wait_for()
            grid.locator("table td [data-mark]").first.wait_for()
            page.evaluate("document.fonts.ready.then(() => true)")
            check_width(page)
            check_owner(page, *fixtures)
            check_days(page, fixtures[2])
            page.goto("/#/Summaries")
            page.wait_for_selector(".sum-period select")
            page.wait_for_selector(".view-chart .chart-plot svg")
            check_width(page)
            assert not failures, failures
        finally:
            ctx.close()
    page = reader.new_page()
    page.on("pageerror", lambda error: failures.append(str(error)))
    grid = open_board(page, BOARD, 2)
    assert not page.locator(".dashboard-controls select").count()
    assert grid.locator("[data-number]").count() == 1
    visible = request(reader.request, "GET", "views/" + BOARD)
    assert [t["view"] for t in visible["tiles"]] == ["money_owed", "receivables_ageing"]
    assert not any(t.get("error") for t in visible["tiles"]), visible
    assert not failures, failures
    reader.close()
    session.close()


def pictures(browser, url, folder):
    with browser.new_context(base_url=url, locale="en-GB", color_scheme="light") as session:
        seed(session.request, secrets.token_urlsafe(24), reader=False)
        for width, filename in ((1280, "40-owner-dashboard.png"), (390, "41-owner-dashboard-phone.png")):
            page = session.new_page()
            page.add_init_script("localStorage.setItem('basewright.language', 'en')")
            page.set_viewport_size({"width": width, "height": 844})
            grid = open_board(page, BOARD, 7)
            grid.locator(".chart-plot svg").first.wait_for()
            grid.locator(".chart-ring svg").wait_for()
            grid.locator("table td [data-mark]").first.wait_for()
            page.evaluate("document.fonts.ready.then(() => true)")
            # The workspace scrolls inside the window.
            height = page.locator("#main").evaluate("el => innerHeight + el.scrollHeight - el.clientHeight")
            page.set_viewport_size({"width": width, "height": height})
            page.wait_for_function("""() => {
                const main = document.querySelector('#main');
                return main.scrollHeight <= main.clientHeight + 1;
            }""")
            check_width(page)
            page.screenshot(path=folder / filename, full_page=True, animations="disabled")
            page.close()


@contextmanager
def workspace(binary, contract):
    with tempfile.TemporaryDirectory() as wd:
        (Path(wd) / "contract.yaml").write_text(contract)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        server = subprocess.Popen(
            [binary.resolve(), "serve", "--host", "127.0.0.1", "--port", str(port)],
            cwd=wd, env=clean_engine_environment(), stdout=subprocess.DEVNULL,
        )
        try:
            for _ in range(100):
                if server.poll() is not None:
                    raise RuntimeError("Temporary accounting server stopped")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            else:
                raise RuntimeError("Temporary accounting server did not start")
            yield f"http://127.0.0.1:{port}"
        finally:
            server.terminate()
            server.wait(timeout=20)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path, default=ROOT / "target/debug/basewright")
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as exc:
        raise RuntimeError("Install Python Playwright with python3 -m pip install playwright") from exc
    if not args.binary.is_file():
        raise RuntimeError(f"Basewright binary missing: {args.binary}")
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        path = shutil.which("chromium")
        if not path and not Path(pw.chromium.executable_path).is_file():
            raise RuntimeError("Chromium is missing. Run python3 -m playwright install chromium")
        browser = pw.chromium.launch(executable_path=path)
        try:
            if args.screenshots:
                with workspace(args.binary, (ROOT / "templates/accounting/contract.yaml").read_text()) as url:
                    pictures(browser, url, args.screenshots)
            with workspace(args.binary, smoke_contract()) as url:
                check_screen(browser, url)
            print("Passed dashboard checks")
        finally:
            browser.close()


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        sys.exit(f"Dashboard smoke failed: {error or type(error).__name__}")
