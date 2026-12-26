"""Run the Distribution ERP workflow on disposable SQLite with a local native binary, or with
--url and --setup-code on a new workspace that can only be reached over HTTP (the Cloudflare
Worker under `wrangler dev`)."""

from basewright_env import clean_engine_environment
import argparse
import json
import os
import secrets
import shutil
import socket
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from http.client import HTTPConnection, HTTPSConnection
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlparse

parser = argparse.ArgumentParser()
parser.add_argument("--binary", default=Path(__file__).resolve().parents[1] / "target/debug/basewright")
parser.add_argument("--template", default=str(Path(__file__).resolve().parent.parent / "templates/distribution"))
parser.add_argument("--url", help="http address of a new workspace, in place of --binary")
parser.add_argument("--setup-code")
args = parser.parse_args()
binary = Path(args.binary).resolve()
folder = Path(args.template).resolve()
env = clean_engine_environment()
pw = secrets.token_urlsafe(24)
accounts = {}


@contextmanager
def deployed():
    global connect, cookies
    cookies = {}
    url = urlparse(args.url)
    connect = lambda: (HTTPSConnection if url.scheme == "https" else HTTPConnection)(url.netloc, timeout=60)
    must("root", "POST", "auth/setup", {"name": "root", "password": pw, "setup_code": args.setup_code})
    must("root", "POST", "workspace", {"template": "distribution"})
    # `basewright import` needs the database file; here the chart of accounts is typed in.
    for line in (folder / "starter.jsonl").read_text().splitlines():
        record = json.loads(line)
        if record["entity"] == "Account":
            accounts[record["id"]] = add("root", "Account", **record["data"])
    yield


@contextmanager
def sandbox():
    global connect, cookies
    cookies = {}
    with TemporaryDirectory(prefix="distribution-") as tmp:
        wd = Path(tmp)
        shutil.copytree(folder / "i18n", wd / "i18n")
        (wd / "contract.yaml").write_bytes((folder / "contract.yaml").read_bytes())
        shutil.copyfile(folder / "starter.jsonl", wd / "input.jsonl")
        out = subprocess.run(
            [binary, "import", "--db", "scratch.db", "--check-refs", "input.jsonl"],
            cwd=wd,
            env=env,
            capture_output=True,
            text=True,
        )
        if out.returncode:
            raise RuntimeError(out.stderr[:800] + out.stdout[:300])
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        connect = lambda: HTTPConnection("127.0.0.1", port, timeout=60)
        proc = subprocess.Popen(
            [binary, "serve", "--db", "scratch.db", "--host", "127.0.0.1", "--port", str(port)],
            cwd=wd,
            env=env,
            stdout=subprocess.DEVNULL,
        )
        try:
            for _ in range(7200):
                if proc.poll() is not None:
                    raise RuntimeError("startup failed")
                try:
                    req(None, "GET", "auth/state")
                    break
                except ConnectionError:
                    time.sleep(0.05)
            must("root", "POST", "auth/setup", {"name": "root", "password": pw})
            yield
        finally:
            proc.terminate()
            proc.wait(timeout=20)


def req(user, method, path, body=None):
    c = connect()
    h = {"Content-Type": "application/json"}
    if user in cookies:
        h["Cookie"] = cookies[user]
    try:
        c.request(method, "/api/v1/" + path, None if body is None else json.dumps(body), h)
        r = c.getresponse()
        text = r.read()
        if r.getheader("Set-Cookie"):
            cookies[user] = r.getheader("Set-Cookie").split(";")[0]
        return (r.status, json.loads(text) if text else {})
    finally:
        c.close()


def must(user, method, path, body=None):
    code, r = req(user, method, path, body)
    assert 200 <= code < 300, (user, method, path, code, r.get("error"))
    return r


def add(user, entity, **fields):
    return must(user, "POST", "records/" + entity, fields)["id"]


def change(user, record, **fields):
    return must(user, "PATCH", "records/" + record, fields)


def read(user, record):
    return must(user, "GET", "records/" + record)


def attempt(user, record, **fields):
    return req(user, "PATCH", "records/" + record, fields)[0]


def upload(user, filename, body):
    c = connect()
    try:
        c.request(
            "POST",
            "/api/v1/files",
            body,
            {"X-Filename": filename, "Cookie": cookies[user], "Content-Type": "application/pdf"},
        )
        r = c.getresponse()
        answer = json.loads(r.read())
        assert r.status == 201, answer
        return answer["id"]
    finally:
        c.close()


def account(id):
    return accounts.get(id, id)


def rows(user, entity):
    return must(user, "GET", "records/" + entity)["items"]


def start(user, record, action):
    return must(user, "GET", "records/" + record + "/create_from/" + action)


def check(test, name):
    assert test, name
    print("PASS", name, flush=True)


def setup():
    for name, role in [
        ("maya", "sales"),
        ("noor", "ops_manager"),
        ("lee", "warehouse"),
        ("dan", "buyer"),
        ("fina", "finance_manager"),
    ]:
        must("root", "POST", "users", dict(name=name, role="use", password=pw))
        must("root", "POST", "users/" + name + "/roles", dict(roles=[role]))
        must(name, "POST", "auth/login", dict(name=name, password=pw))
    fiscal = add("fina", "FiscalYear", code="FY" + today[:4], starts=today[:4] + "-01-01")
    change("fina", "FiscalYear/" + fiscal, status="OPEN")
    return rows("fina", "FiscalPeriod?code=" + today[:7])[0]["id"]


def replenish(qty, ref):
    po = add("dan", "PurchaseOrder", supplier=supplier, item=sku, qty=qty, unit_cost=6, expected_on=today)
    path = "PurchaseOrder/" + po
    change("dan", path, status="REVIEW")
    check(attempt("dan", path, status="ORDERED") >= 400, "Buyer cannot approve a purchase")
    change("noor", path, status="ORDERED")
    change("lee", path, status="RECEIVED", supplier_do=ref)
    check(attempt("lee", path, status="RECEIVED") >= 400, "Receipt cannot be repeated")
    bill = start("fina", path, "bill")
    doc = add("fina", "PurchaseBill", **bill["values"], supplier_ref=ref, period=period)
    add("fina", "PurchaseBillLine", bill=doc, **bill["line"]["values"])
    change("fina", "PurchaseBill/" + doc, status="POSTED")
    check(read("fina", "PurchaseBill/" + doc)["outstanding"] == qty * 6, "Supplier bill matches stock receipt")


def order(units, buyer):
    opp = add("maya", "Opportunity", customer=buyer, name="Shop refit", follow_up=today, stage="QUALIFIED")
    preview = start("maya", "Opportunity/" + opp, "quote")
    oid = add("maya", "SalesOrder", **preview["values"], promised_on=today, reference="KL-1025")
    line = add("maya", "OrderLine", order=oid, item=sku, qty=units, unit_price=10)
    path = "SalesOrder/" + oid
    change("maya", path, status="REVIEW")
    check(attempt("maya", "OrderLine/" + line, qty=units + 1) >= 400, "Quote lines locked during review")
    check(attempt("maya", path, status="QUOTED") >= 400, "Sales cannot approve quote")
    change("noor", path, status="QUOTED")
    check(attempt("maya", path, reference="replacement") >= 400, "Approved price and terms stay locked")
    if units == 100:
        change("fina", "Customer/" + buyer, credit_limit=800)
        check(attempt("maya", path, status="CONFIRMED") == 422, "Block orders above available customer credit")
        change("fina", "Customer/" + buyer, credit_limit=3000)
    change("maya", path, status="CONFIRMED")
    check(read("maya", "Opportunity/" + opp)["won"] == 1, "Opportunity links to confirmed order")
    return "Fulfilment/" + rows("lee", "Fulfilment?line=" + line)[0]["id"]


def deliver(task, units, ref):
    vals = start("lee", task, "reserve")["values"]
    check(vals["qty"] == units, "Reserve only available stock")
    delivery = add("lee", "Delivery", **vals)
    path = "Delivery/" + delivery
    code, err = req("lee", "POST", "records/Delivery", dict(vals, qty=1))
    check(code == 422 and err["error"]["code"] == "invariant_failed", "Excess reservation refused")
    for status in ["PICKED", "PACKED"]:
        change("lee", path, status=status)
    change("lee", path, status="SHIPPED", tracking=ref)
    check(req("fina", "GET", "records/" + path + "/create_from/invoice")[0] == 409, "No billing before delivery")
    check(attempt("lee", path, status="DELIVERED", received_by="Sam") >= 400, "Proof required")
    proof = upload("lee", ref + ".pdf", b"%PDF-1.4 test %%EOF")
    change("lee", path, status="DELIVERED", received_by="Sam", proof=proof)
    pending = must("fina", "GET", "views/unbilled")
    check(pending["rows"][0]["amount"] == units * 10, "Delivered amount appears in unbilled summary")
    inv = start("fina", path, "invoice")
    doc = add("fina", "SalesInvoice", **inv["values"], period=period)
    check(
        req("fina", "POST", "records/SalesInvoice", inv["values"])[0] == 422, "Duplicate delivery billing refused"
    )
    wrong = dict(inv["line"]["values"], qty=units + 1, invoice=doc)
    check(req("fina", "POST", "records/SalesInvoiceLine", wrong)[0] == 422, "Incorrect quantity refused")
    add("fina", "SalesInvoiceLine", invoice=doc, **inv["line"]["values"])
    issued = change("fina", "SalesInvoice/" + doc, status="ISSUED")
    check(issued["total"] == units * 10, "Issued invoice for delivered value")
    check(not must("fina", "GET", "views/unbilled")["rows"], "Invoiced delivery removed from unbilled summary")
    return doc


def collect(inv, amount):
    receipt = add("fina", "Receipt", customer=customer, date=today, bank_account=account("acc-1010"), period=period)
    line = add("fina", "ReceiptLine", receipt=receipt, kind="INVOICE", invoice=inv, amount=amount + 1000)
    check(attempt("fina", "Receipt/" + receipt, status="POSTED") >= 400, "Overpayment refused")
    change("fina", "ReceiptLine/" + line, amount=amount)
    change("fina", "Receipt/" + receipt, status="POSTED")


today = datetime.now(timezone(timedelta(hours=8))).date().isoformat()
with deployed() if args.url else sandbox():
    period = setup()
    for language, title in [("ms", "Pesanan jualan"), ("zh-CN", "销售订单")]:
        data = must("maya", "GET", "meta?lang=" + language)
        check(data["entities"]["SalesOrder"]["title"] == title, "Sales order translation in " + language)
    customer = add("fina", "Customer", name="Meranti Hardware", ar_account=account("acc-1100"), credit_limit=3000)
    supplier = add("fina", "Supplier", name="Klang Supplies", ap_account=account("acc-2000"))
    sku = add(
        "fina",
        "Item",
        code="KL-100",
        description="Stainless steel bracket",
        kind="GOODS",
        unit_price=10,
        unit_cost=6,
        sales_account=account("acc-4000"),
        purchase_account=account("acc-5000"),
    )
    replenish(60, "GR-001")
    task = order(100, customer)
    vals = start("lee", task, "reserve")["values"]
    check(req("maya", "POST", "records/Delivery", vals)[0] == 403, "Sales cannot reserve stock directly")
    with ThreadPoolExecutor(2) as pool:
        attempts = list(pool.map(lambda _: req("lee", "POST", "records/Delivery", dict(vals, qty=40)), range(2)))
    check(sorted(c for c, r in attempts) == [201, 422], "Concurrent reservations cannot oversell")
    reserved = next(r["id"] for c, r in attempts if c == 201)
    check(read("lee", "Item/" + sku)["available"] == 20, "Only one reservation counted")
    change("lee", "Delivery/" + reserved, status="CANCELLED")
    check(read("lee", "Item/" + sku)["available"] == 60, "Cancellation releases stock")
    first = deliver(task, 60, "DO-001")
    check(read("fina", "SalesInvoice/" + first)["outstanding"] == 600, "RM600 invoiced for the first 60 units")
    check(read("lee", task)["to_ship"] == 40, "Backorder of 40 remains")
    file = must("lee", "POST", "exports/dispatch", {})
    if must("lee", "GET", "meta")["export_queue"]:
        for _ in range(160):
            jobs = must("lee", "GET", "downloads")["items"]
            if any(item["id"] == file["id"] and item["status"] == "ready" for item in jobs):
                break
            time.sleep(0.1)
        file = must("lee", "GET", "downloads/" + file["id"])
    check(bool(file["content"]), "Warehouse can download outstanding dispatches")
    collect(first, 400)
    check(read("fina", "SalesInvoice/" + first)["outstanding"] == 200, "RM200 due on first invoice")
    replenish(40, "GR-002")
    second = deliver(task, 40, "DO-002")
    check(
        read("fina", "SalesInvoice/" + second)["outstanding"] == 400, "RM400 invoiced for the remaining 40 units"
    )
    collect(second, 400)
    collect(first, 200)
    check(read("lee", task)["to_ship"] == 0, "All 100 units shipped")
    stock = read("lee", "Item/" + sku)
    check(stock["on_hand"] == stock["reserved"] == stock["available"] == 0, "Stock reconciled")
    check(read("fina", "Customer/" + customer)["balance"] == 0, "Customer balance cleared")
    check(read("fina", "Supplier/" + supplier)["balance"] == 600, "RM600 payable to supplier")
    month = read("fina", "FiscalPeriod/" + period)
    check(month["debit"] == month["credit"] == 2600, "Ledger balanced at RM2600 on each side")
