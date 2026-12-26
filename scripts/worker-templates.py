#!/usr/bin/env python3
"""Does the main job of a template that saves several records in one step, on a
running Basewright reached over HTTP: the Cloudflare Worker build under
`wrangler dev`, or any fresh deployment.
Usage: python3 scripts/worker-templates.py http://127.0.0.1:8787 <SETUP-CODE> hr|accounting|wms
The workspace must be new. For Distribution, use distribution-smoke.py --url."""
from datetime import date, datetime, timedelta, timezone
from http.client import HTTPConnection, HTTPSConnection
import json, secrets, sys, urllib.parse

BASE, SETUP_CODE, TEMPLATE = sys.argv[1].rstrip("/"), sys.argv[2], sys.argv[3]
url = urllib.parse.urlparse(BASE)
password = secrets.token_urlsafe(24)
cookies = {}
passed = 0
now = datetime.now(timezone(timedelta(hours=8))).date()  # the templates' time zone
today, tomorrow, year = now.isoformat(), (now + timedelta(days=1)).isoformat(), str(now.year)
monday = date.fromisocalendar(now.year, 10, 1).isoformat()  # early March, so it stays inside the year


def check(name, ok, detail=""):
    global passed
    if not ok:
        sys.exit(f"FAIL {TEMPLATE}: {name} {str(detail)[:600]}")
    passed += 1
    print("ok  ", name, flush=True)


def call(user, method, path, body=None, headers=None):
    """The status and the answer, as `user` (signed in through `person` or `begin`)."""
    c = (HTTPSConnection if url.scheme == "https" else HTTPConnection)(url.netloc, timeout=60)
    h = {"Content-Type": "application/json", **(headers or {})}
    if user in cookies:
        h["Cookie"] = cookies[user]
    try:
        c.request(method, "/api/v1/" + path, body if body is None or isinstance(body, bytes) else json.dumps(body), h)
        r = c.getresponse()
        data = r.read()
        if r.getheader("Set-Cookie"):
            cookies[user] = r.getheader("Set-Cookie").split(";")[0]
        return r.status, json.loads(data) if "json" in r.getheader("Content-Type", "") else data
    finally:
        c.close()


def must(user, method, path, body=None, headers=None):
    status, r = call(user, method, path, body, headers)
    if not 200 <= status < 300:
        sys.exit(f"FAIL {TEMPLATE}: {user} {method} {path} -> {status} {str(r)[:600]}")
    return r


def add(user, entity, **fields):
    return must(user, "POST", "records/" + entity, fields)["id"]


def get(user, record):
    return must(user, "GET", "records/" + record)


def rows(user, query):
    return must(user, "GET", "records/" + query)["items"]


def change(user, record, **fields):
    return must(user, "PATCH", "records/" + record, fields)


def refused(user, record, **fields):
    """The error code of a change that must not go through."""
    status, r = call(user, "PATCH", "records/" + record, fields)
    check(f"refused: {user} sets {', '.join(fields)} on {record.split('/')[0]}", 400 <= status < 500, (status, r))
    return r["error"]["code"]


def person(name, *roles):
    must("root", "POST", "users", {"name": name, "role": "use", "password": password})
    must("root", "POST", f"users/{name}/roles", {"roles": roles})
    must(name, "POST", "auth/login", {"name": name, "password": password})


def begin():
    must("root", "POST", "auth/setup", {"name": "root", "password": password, "setup_code": SETUP_CODE})
    must("root", "POST", "workspace", {"template": TEMPLATE})


def hr():
    person("staff", "employee")
    person("lead", "employee", "manager")
    person("people", "hr")
    department = add("people", "Department", name="Support")
    employee = add("root", "Employee", name="Test Employee", job_title="Rep", department=department, login="staff",
                   work_email="staff@example.org", manager="lead", joined_on=year + "-01-01")
    profile = "Employee/" + employee
    check("an employee is added and becomes active", change("people", profile, status="Active")["number"] == "EMP-0001")

    balance = add("people", "LeaveBalance", employee=employee, year=year, allowance=3)
    leave = "LeaveRequest/" + add("staff", "LeaveRequest", balance=balance, starts_on=monday, ends_on=(date.fromisoformat(monday) + timedelta(days=1)).isoformat())
    change("staff", leave, status="Pending")
    check("leave is approved", change("lead", leave, status="Approved")["reviewer"] == "lead")
    receipt = must("staff", "POST", "files", b"%PDF-1.4 test %%EOF", {"X-Filename": "taxi.pdf", "Content-Type": "application/pdf"})
    claim = "ExpenseClaim/" + add("staff", "ExpenseClaim", employee=employee, purpose="Taxi", category="Travel", amount=48,
                                  spent_on=today, receipt=receipt["id"], receipt_no="A-01", vendor="City Taxi")
    change("staff", claim, status="Pending")
    change("lead", claim, status="Approved")
    check("an expense claim is paid", change("people", claim, status="Paid", payment_ref="TX-1")["paid_by"] == "people")
    for name in ("employee_directory", "leave_requests", "tasks"):
        check(f"the export {name} downloads at once", must("people", "POST", "exports/" + name, {})["content"])

    refused("people", profile, status="Exited", left_on=tomorrow)
    check("a refused exit leaves the account open", call("staff", "GET", "meta")[0] == 200)
    change("people", profile, status="Exited", left_on=today)
    check("an exit suspends the account", call("staff", "GET", "meta")[0] == 401)
    must("root", "POST", "users/staff/reactivate", {})
    must("staff", "POST", "auth/login", {"name": "staff", "password": password})
    check("an admin opens the account again", True)


def accounting():
    person("fina", "finance_manager")
    person("adam", "accountant")
    person("cindy", "clerk")
    fiscal = add("fina", "FiscalYear", code="FY" + year, starts=year + "-01-01")
    check("a year opens with its twelve periods", change("fina", "FiscalYear/" + fiscal, status="OPEN")["period_count"] == 12)
    period = rows("fina", "FiscalPeriod?code=" + today[:7])[0]["id"]
    chart = [("1010", "Bank", "BANK"), ("1100", "Trade receivables", "RECEIVABLE"), ("2200", "Service tax", "TAX_PAYABLE"),
             ("4000", "Sales", "SALES"), ("4010", "Other sales", "SALES")]
    account = {code: add("fina", "Account", code=code, name=name, category=category) for code, name, category in chart}
    tax = add("adam", "TaxCode", code="SV-8", description="Service tax", usage="SUPPLY", tax_type="SERVICE_TAX", rate=8, account=account["2200"])
    customer = add("cindy", "Customer", name="Meranti Hardware", ar_account=account["1100"])

    def invoice(sales):
        doc = add("cindy", "SalesInvoice", customer=customer, date=today, period=period)
        add("cindy", "SalesInvoiceLine", invoice=doc, description="Consulting", qty=2, unit_price=500, account=sales, tax_code=tax)
        return doc

    def postings(doc):
        return rows("adam", "Posting?sales_invoice=" + doc)

    first = invoice(account["4000"])
    issued = change("cindy", "SalesInvoice/" + first, status="ISSUED")
    check("an invoice is issued and numbered", issued["total"] == 1080 and issued["number"].endswith("-00001"), issued)
    check("it posts three balanced entries", len(postings(first)) == 3 and sum(p["net"] for p in postings(first)) == 0)

    # The second posting is refused once the first is written.
    second = invoice(account["4010"])
    change("fina", "Account/" + account["4010"], active=False)
    refused("cindy", "SalesInvoice/" + second, status="ISSUED")
    left = get("cindy", "SalesInvoice/" + second)
    check("a failure half way leaves nothing", left["status"] == "DRAFT" and not left.get("number") and not postings(second), left)
    change("fina", "Account/" + account["4010"], active=True)
    check("and its number is still free", change("cindy", "SalesInvoice/" + second, status="ISSUED")["number"].endswith("-00002"))

    receipt = add("cindy", "Receipt", customer=customer, date=today, bank_account=account["1010"], period=period)
    line = add("cindy", "ReceiptLine", receipt=receipt, kind="INVOICE", invoice=first, amount=2000)
    refused("cindy", "Receipt/" + receipt, status="POSTED")
    change("cindy", "ReceiptLine/" + line, amount=1080)
    change("cindy", "Receipt/" + receipt, status="POSTED")
    check("a receipt pays the invoice", get("cindy", "SalesInvoice/" + first)["payment_status"] == "PAID")
    change("fina", "SalesInvoice/" + second, status="VOID", void_reason="Duplicate")
    check("a void reverses its entries", sum(p["net"] for p in postings(second)) == 0 and len(postings(second)) == 6)

    make = {"method": "POST", "path": "/api/v1/records/SalesInvoice", "ref": "doc", "body": {"customer": customer, "date": today, "period": period}}
    item = {"method": "POST", "path": "/api/v1/records/SalesInvoiceLine",
            "body": {"invoice": "$doc.id", "description": "Visit", "qty": 1, "unit_price": 10, "account": account["4000"]}}
    issue = {"method": "PATCH", "path": "/api/v1/records/SalesInvoice/$doc.id", "body": {"status": "ISSUED"}}
    wrong = {"method": "POST", "path": "/api/v1/records/Customer", "body": {}}
    before = len(rows("cindy", "SalesInvoice"))
    status, r = call("cindy", "POST", "batch", {"operations": [make, item, issue, wrong]})
    check("a batch that fails last leaves nothing", status == 422 and len(rows("cindy", "SalesInvoice")) == before, (status, r))
    r = must("cindy", "POST", "batch", {"operations": [make, item, issue]})
    check("a batch makes and issues an invoice, with the next number", r["results"][-1]["body"]["number"].endswith("-00003"), r)
    r = must("root", "POST", "automations/invoice_period_new/try", {"record": first})
    check("an automation can be tried without saving", r["note"].startswith("A dry run"), r)
    # A Durable Object binds at most 100 values in one statement.
    more = [{"method": "POST", "path": "/api/v1/records/Customer", "body": {"name": f"Customer {n}", "ar_account": account["1100"]}} for n in range(130)]
    must("cindy", "POST", "batch", {"operations": more})
    owed = get("cindy", "Customer/" + customer)["balance"]
    top = rows("cindy", "Customer?sort=-balance&limit=200")
    check("balances are right in a long list", len(top) == 131 and top[0]["id"] == customer and top[0]["balance"] == owed > 0, (owed, top[0]))
    check("the month closes", change("fina", "FiscalPeriod/" + period, status="CLOSED")["status"] == "CLOSED")


def wms():
    person("adm", "manager")
    person("rina", "receiver")
    person("sam", "supervisor")
    person("pip", "picker")
    warehouse = add("adm", "Warehouse", code="BRI", name="Depot")
    receiving = add("adm", "Zone", warehouse=warehouse, code="DOCK", kind="RECEIVING")
    picking = add("adm", "Zone", warehouse=warehouse, code="P", kind="PICKING")
    product = add("adm", "Product", sku="WID-100", name="Widget", barcode="955001", unit_cost=10)
    dock = add("rina", "BinStock", product=product, bin=add("adm", "Bin", zone=receiving, code="DOCK-01"))
    face = add("rina", "BinStock", product=product, bin=add("adm", "Bin", zone=picking, code="P-01"))

    def stock():
        return [get("rina", "BinStock/" + b)["on_hand"] or 0 for b in (dock, face)]

    receipt = add("rina", "Receipt", supplier=add("adm", "Supplier", name="Klang Supplies"), warehouse=warehouse)
    line = add("rina", "ReceiptLine", receipt=receipt, product=product, expected_qty=50)
    change("rina", "Receipt/" + receipt, status="RECEIVING")
    add("rina", "StockMovement", bin_stock=dock, qty=50, kind="RECEIPT", receipt_line=line)
    change("rina", "Receipt/" + receipt, status="RECEIVED")
    check("goods are received", stock() == [50, 0], stock())

    move = add("rina", "StockTransfer", from_stock=dock, to_stock=face, qty=30, kind="PUTAWAY")
    change("rina", "StockTransfer/" + move, status="DONE", scanned_bin="P-01")
    check("they are put away: out of one bin, into the other", stock() == [20, 30], stock())
    more = "StockTransfer/" + add("rina", "StockTransfer", from_stock=dock, to_stock=face, qty=25)
    refused("rina", more, status="DONE", scanned_bin="P-01")
    check("too much moves nothing", stock() == [20, 30] and get("rina", more)["status"] == "OPEN", stock())

    order = add("sam", "OutboundOrder", customer=add("adm", "Customer", name="Meranti Hardware"), warehouse=warehouse)
    task = add("sam", "PickTask", order=order, order_line=add("sam", "OrderLine", order=order, product=product, qty=5), bin_stock=face, qty=5)
    change("sam", "OutboundOrder/" + order, status="RELEASED")
    change("pip", "PickTask/" + task, status="PICKED", scanned_bin="P-01", scanned_item="WID-100", picked_qty=5)
    check("a pick takes its stock", stock() == [20, 25], stock())
    change("sam", "OutboundOrder/" + order, status="PICKED")
    change("sam", "OutboundOrder/" + order, status="PACKED", cartons=1)
    check("the order ships", change("sam", "OutboundOrder/" + order, status="SHIPPED", carrier="Post")["status"] == "SHIPPED")

    adjust = "Adjustment/" + add("rina", "Adjustment", bin_stock=face, qty=-1, reason="DAMAGED", note="Broken")
    change("rina", adjust, status="SUBMITTED")
    change("sam", adjust, status="POSTED")
    count = add("sam", "CycleCount", zone=picking, planned_on=today)
    counted = add("sam", "CountLine", count=count, bin_stock=face)
    change("rina", "CycleCount/" + count, status="COUNTING")
    change("rina", "CountLine/" + counted, counted_qty=22)
    change("rina", "CycleCount/" + count, status="SUBMITTED")
    change("sam", "CycleCount/" + count, status="POSTED")
    check("an adjustment and a stock count post their difference", stock() == [20, 22], stock())


begin()
{"hr": hr, "accounting": accounting, "wms": wms}[TEMPLATE]()
print(f"\nall {passed} checks of {TEMPLATE} passed against {BASE}")
