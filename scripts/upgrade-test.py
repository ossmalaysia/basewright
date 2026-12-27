#!/usr/bin/env python3
"""Upgrade test: a workspace made by an earlier release opens in this build
with nothing lost. Usage:
  BASEWRIGHT_UPGRADE_FROM=path/to/earlier/basewright python3 scripts/upgrade-test.py
BASEWRIGHT_UPGRADE_TO names the build to test (default target/debug/basewright).

The earlier release builds a CRM workspace (records, a lifecycle move, an
approved contract change, an API key, a second account), then stops. This
build starts on the same database and must keep every record value, the
contract version, sign-in, the API key and the audit log, keep enforcing the
rules, and accept new writes. It is started twice, so a migration that runs
again on an upgraded database is covered too.

Set BASEWRIGHT_TEST_POSTGRES=postgres://user@host:port to run it on
PostgreSQL instead of SQLite."""
from basewright_env import basewright_env, clean_engine_environment
import json, os, subprocess, sys, tempfile, time, urllib.request
from http.client import HTTPConnection

OLD = os.path.abspath(basewright_env("UPGRADE_FROM", ""))
NEW = os.path.abspath(basewright_env("UPGRADE_TO", "target/debug/basewright"))
if not basewright_env("UPGRADE_FROM", "") or not os.path.isfile(OLD):
    sys.exit("set BASEWRIGHT_UPGRADE_FROM to an earlier release's program")
PORT = int(basewright_env("UPGRADE_PORT", "8937"))
PG = basewright_env("TEST_POSTGRES", "").rstrip("/")
d = tempfile.mkdtemp(prefix="basewright-upgrade-")
CONTRACT = os.path.join(d, "contract.yaml")
ENV = clean_engine_environment()
passed = 0
srv = None

if PG:
    dbname = f"basewright_upgrade_{os.getpid()}"
    subprocess.run(["psql", f"{PG}/postgres", "-q", "-c", f"CREATE DATABASE {dbname}"], check=True, capture_output=True)
    DBARGS = ["--database-url", f"{PG}/{dbname}?sslmode=disable"]
else:
    DBARGS = ["--db", os.path.join(d, "basewright.db")]


def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {detail}")
        stop()
        sys.exit(1)
    passed += 1
    print(f"ok   {name}")


def start(binary):
    global srv
    # Run the old release outside this repo as it checks ./templates/ before built-in templates.
    srv = subprocess.Popen([binary, "serve", "--contract", CONTRACT, *DBARGS, "--port", str(PORT)],
                           stdout=subprocess.DEVNULL, env=ENV, cwd=d)
    for _ in range(100):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{PORT}/", timeout=1)
            return
        except Exception:
            if srv.poll() is not None:
                break
            time.sleep(0.1)
    check(f"{os.path.basename(binary)} starts", False, f"exit code {srv.poll()}")


def stop():
    if srv and srv.poll() is None:
        srv.terminate()
        try:
            srv.wait(10)
        except subprocess.TimeoutExpired:
            srv.kill()
            srv.wait()


cookie = None


def http(method, path, body=None, key=None, anon=False):
    h = {"Content-Type": "application/json"}
    if key:
        h["Authorization"] = "Bearer " + key
    elif cookie and not anon:
        h["Cookie"] = cookie
    c = HTTPConnection("127.0.0.1", PORT, timeout=30)
    c.request(method, path, json.dumps(body) if body is not None else None, h)
    r = c.getresponse()
    text = r.read().decode("utf-8")
    hd = {k.lower(): v for k, v in r.getheaders()}
    try:
        data = json.loads(text) if text else None
    except ValueError:
        data = text
    return r.status, data, hd


def login(name, password):
    st, _, hd = http("POST", "/api/v1/auth/login", {"name": name, "password": password}, anon=True)
    return st, hd.get("set-cookie", "").split(";")[0]


AUDIT_ONE = "/api/v1/audit?limit=1"
ADMIN, ADMIN_PW = "owner", "upgrade test owner pw"
MEMBER, MEMBER_PW = "member", "upgrade test member pw"

# --- the earlier release builds a workspace
old_version = subprocess.run([OLD, "--version"], capture_output=True, text=True).stdout.strip()
new_version = subprocess.run([NEW, "--version"], capture_output=True, text=True).stdout.strip()
print(f"upgrade from {old_version} to {new_version} on {'PostgreSQL' if PG else 'SQLite'}")
start(OLD)
st, r, hd = http("POST", "/api/v1/auth/setup", {"name": ADMIN, "password": ADMIN_PW})
check("old: first account", st == 201, r)
cookie = hd["set-cookie"].split(";")[0]
st, r, _ = http("POST", "/api/v1/workspace", {"template": "crm"}); check("old: CRM workspace", st == 201, r)

st, contract, _ = http("GET", "/api/v1/contract"); check("old: contract readable", st == 200)
grown = contract["contract"].replace(
    "      employees: { type: number, label: Employees }\n",
    "      employees: { type: number, label: Employees }\n      region: { type: text, label: Region }\n", 1)
check("old: contract fixture edited", grown != contract["contract"])
st, chg, _ = http("POST", "/api/v1/changes", {"contract": grown, "summary": "Add a region to companies"})
check("old: change proposed", st in (200, 201), chg)
st, r, _ = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("old: change approved", st == 200, r)

made = {}
def create(entity, data):
    st, r, _ = http("POST", f"/api/v1/records/{entity}", data)
    check(f"old: create {entity}", st == 201, r)
    made.setdefault(entity, []).append(r["id"])
    return r

co = create("Company", {"name": "Example Trading", "industry": "Retail", "employees": 42, "region": "Selangor",
                        "website": "https://example.com", "email": "hello@example.com"})
co2 = create("Company", {"name": "Sample Works", "active": False})
ct = create("Contact", {"name": "Aina Example", "email": "aina@example.com", "company": co["id"], "primary": True})
deal = create("Deal", {"title": "Warehouse fit-out", "company": co["id"], "contact": ct["id"], "amount": 12500.5,
                       "probability": 40, "close_date": "2027-02-15"})
deal2 = create("Deal", {"title": "Second order", "company": co2["id"], "amount": 800})
create("Task", {"subject": "Send the proposal", "deal": deal["id"], "priority": "High", "due_date": "2027-01-10"})
st, r, _ = http("PATCH", f"/api/v1/records/Deal/{deal['id']}", {"stage": "Qualified"})
check("old: lifecycle move", st == 200 and r["stage"] == "Qualified", r)
st, r, _ = http("PATCH", f"/api/v1/records/Company/{co2['id']}", {"employees": 7})
check("old: record edited", st == 200, r)

st, key, _ = http("POST", "/api/v1/keys", {"name": "erp-sync", "scope": "use"}); check("old: API key", st == 201, key)
st, r, _ = http("POST", "/api/v1/users", {"name": MEMBER, "password": MEMBER_PW, "role": "use"})
check("old: second account", st == 201, r)

snapshot = {}
for entity, ids in made.items():
    for rid in ids:
        st, r, _ = http("GET", f"/api/v1/records/{entity}/{rid}")
        snapshot[(entity, rid)] = r
st, versions, _ = http("GET", "/api/v1/versions")
st, audit, _ = http("GET", AUDIT_ONE)
old_audit_total = audit["total"]
stop()

# --- this build opens it, twice
for run in (1, 2):
    start(NEW)
    p = f"new (start {run}):"
    st, cookie = login(ADMIN, ADMIN_PW); check(f"{p} owner signs in with the old password", st == 200)
    st, r, _ = http("GET", "/api/v1/meta", key=key["key"]); check(f"{p} old API key works", st == 200, r)
    st, _ = login(MEMBER, MEMBER_PW); check(f"{p} second account signs in", st == 200)
    st, v, _ = http("GET", "/api/v1/versions")
    check(f"{p} contract version kept", st == 200 and v["current"] == versions["current"], (v, versions))
    st, c2, _ = http("GET", "/api/v1/contract")
    check(f"{p} approved change kept", st == 200 and "region:" in c2["contract"])
    for (entity, rid), before in snapshot.items():
        st, after, _ = http("GET", f"/api/v1/records/{entity}/{rid}")
        lost = {k: (v, after.get(k)) for k, v in before.items() if after.get(k) != v} if st == 200 else before
        check(f"{p} {entity} {rid} unchanged", st == 200 and not lost, lost)
    for entity, ids in made.items():
        st, r, _ = http("GET", f"/api/v1/records/{entity}")
        listed = {x["id"] for x in r.get("items", [])} if st == 200 else set()
        check(f"{p} {entity} list has every record", set(ids) <= listed, r if st != 200 else "")
    st, a, _ = http("GET", AUDIT_ONE)
    check(f"{p} audit log kept", st == 200 and a["total"] >= old_audit_total, (a.get("total"), old_audit_total))

    # rules still hold, and new writes work
    # Lead -> Won on the first start, Lost (terminal) -> Won on the second
    st, r, _ = http("PATCH", f"/api/v1/records/Deal/{deal2['id']}", {"stage": "Won"})
    check(f"{p} lifecycle still enforced", st == 422 or (st >= 400 and "transition" in json.dumps(r)), (st, r))
    st, r, _ = http("POST", "/api/v1/records/Deal", {"title": "Bad", "company": co["id"], "amount": -1})
    check(f"{p} invariant still enforced", st == 422, (st, r))
    if run == 1:
        st, r, _ = http("PATCH", f"/api/v1/records/Deal/{deal['id']}", {"stage": "Proposal"})
        check(f"{p} lifecycle move on an old record", st == 200 and r["stage"] == "Proposal", r)
        snapshot[("Deal", deal["id"])] = r
        st, r, _ = http("PATCH", f"/api/v1/records/Deal/{deal2['id']}", {"lost_reason": "Budget", "stage": "Lost"})
        check(f"{p} guarded move on an old record", st == 200 and r["stage"] == "Lost", r)
        snapshot[("Deal", deal2["id"])] = r
        st, r, _ = http("POST", "/api/v1/records/Task", {"subject": "Follow up after upgrade", "deal": deal["id"]})
        check(f"{p} new record", st == 201, r)
        made["Task"].append(r["id"])
        snapshot[("Task", r["id"])] = r
        st, a, _ = http("GET", AUDIT_ONE)
        old_audit_total = a["total"]
    stop()

print(f"\n{passed} checks passed")
