#!/usr/bin/env python3
"""End-to-end smoke test: starts a real server in a temp dir and drives the
REST API and the MCP endpoint. Usage: python3 scripts/smoke.py [path/to/basewright]"""
from basewright_env import basewright_env, check_links
import json, os, subprocess, sys, tempfile, time, urllib.request, urllib.error

os.environ["BASEWRIGHT_MAX_UPLOAD_MB"] = "1"  # small, so the request size limit can be tested
BIN = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "target/debug/basewright")
PORT = int(basewright_env("SMOKE_PORT", "8931"))
BASE = f"http://127.0.0.1:{PORT}"
d = tempfile.mkdtemp(prefix="basewright-smoke-")
CONTRACT, DB = os.path.join(d, "contract.yaml"), os.path.join(d, "basewright.db")
passed = 0

# Set BASEWRIGHT_TEST_POSTGRES=postgres://user@host:port to run every check against
# PostgreSQL instead of SQLite. Each workspace in this test gets its own database.
PG = basewright_env("TEST_POSTGRES", "").rstrip("/")
_pg_made = {}
def dbargs(name, sqlite_file):
    if not PG:
        return ["--db", sqlite_file]
    if name not in _pg_made:
        dbname = f"basewright_smoke_{name}_{os.getpid()}"
        subprocess.run(["psql", f"{PG}/postgres", "-q", "-c", f"CREATE DATABASE {dbname}"], check=True, capture_output=True)
        _pg_made[name] = f"{PG}/{dbname}?sslmode=disable"
    return ["--database-url", _pg_made[name]]

def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {detail}")
        srv.kill()
        sys.exit(1)
    passed += 1
    print(f"ok   {name}")

from http.client import HTTPConnection
cookie = None  # admin browser session
# a page on another site: sandboxed iframes send `Origin: null`, and a no-cors
# fetch can only send text/plain (so the browser asks nothing first)
FOREIGN_PAGE = {"Content-Type": "text/plain", "Origin": "null"}
AUTH_STATE = "/api/v1/auth/state"
MALLORY_PW, MEMBER_NEW_PW, MEMBER_OTHER_PW = "mallory was here 1", "test-member newer password", "a different test-member pw"

def raw(method, path, body=None, headers=None):
    c = HTTPConnection("127.0.0.1", PORT, timeout=20)
    c.request(method, path, body=body, headers=headers or {})
    r = c.getresponse()
    hd = dict((k.lower(), v) for k, v in r.getheaders())
    # JSON is UTF-8. Keep the reversible byte mapping for file downloads.
    encoding = "utf-8" if "json" in hd.get("content-type", "") else "latin-1"
    return r.status, hd, r.read().decode(encoding)

def http(method, path, body=None, key=None, anon=False, session=None):
    h = {"Content-Type": "application/json"}
    if key:
        h["Authorization"] = "Bearer " + key
    elif not anon and (session or cookie):
        h["Cookie"] = session or cookie
    st, hd, text = raw(method, path, json.dumps(body) if body is not None else None, h)
    if "json" in hd.get("content-type", "") and text:
        return st, json.loads(text)
    return st, text.encode("latin-1", "replace") if text else None

_id = 0
def mcp(method, params=None, key=None, anon=False):
    global _id
    _id += 1
    return http("POST", "/mcp", {"jsonrpc": "2.0", "id": _id, "method": method, "params": params or {}}, key, anon)

def tool(name, args=None, key=None):
    c, r = mcp("tools/call", {"name": name, "arguments": args or {}}, key)
    res = r["result"]
    text = res["content"][0]["text"]
    try:
        text = json.loads(text)
    except ValueError:
        pass
    return res["isError"], text

def cli(*args):
    return subprocess.run([BIN, *args], capture_output=True, text=True)

import atexit
atexit.register(lambda: srv.kill())
# no Wrangler on this test server, whatever the machine has
os.environ["BASEWRIGHT_WRANGLER"] = os.path.join(d, "no-wrangler")
# a stand-in for the `claude` command, so a digital employee's task can run here
# The macOS CLI sandbox rejects an install folder that contains the temp folder.
os.makedirs(os.path.join(d, "fake-cli", "bin"))
FAKE_CLAUDE = os.path.join(d, "fake-cli", "bin", "claude")
open(FAKE_CLAUDE, "w").write("""#!/bin/sh
[ "$1" = "--version" ] && exit 0
cat > /dev/null
echo '{"type":"result","is_error":false,"result":"Counted the companies.","session_id":"s-1","total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":2}}'
""")
os.chmod(FAKE_CLAUDE, 0o700)
os.environ["BASEWRIGHT_CLAUDE_BIN"] = FAKE_CLAUDE
link_env = dict(os.environ, BASEWRIGHT_LINK_KEY="only-for-smoke-1234567890abcdef987654321", BASEWRIGHT_LINK_URL="https://example.com/open", BASEWRIGHT_PUBLIC_URL=BASE)
srv = subprocess.Popen([BIN, "serve", "--contract", CONTRACT, *dbargs("main", DB), "--port", str(PORT)], stdout=subprocess.DEVNULL, env=link_env)
for _ in range(50):
    try:
        urllib.request.urlopen(BASE + "/", timeout=1)
        break
    except Exception:
        time.sleep(0.1)

# --- first login is the admin
c, r = http("GET", AUTH_STATE); check("fresh server is unclaimed", c == 200 and r["claimed"] is False and r["setup_code_required"] is False)
c, r = http("GET", "/api/v1/meta"); check("nothing is readable before sign-in", c == 401)
c, r = mcp("tools/list"); check("mcp closed before sign-in", c == 401)
c, r = http("POST", "/api/v1/auth/setup", {"name": "jazz", "password": "short"}); check("weak password refused", c == 422)
ADMIN_PW = "correct horse battery"
st, hd, text = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "jazz", "password": ADMIN_PW}), {"Content-Type": "application/json"})
check("first account becomes admin", st == 201 and json.loads(text)["role"] == "owner" and "HttpOnly" in hd.get("set-cookie", ""))
cookie = hd["set-cookie"].split(";")[0]
c, r = http("POST", "/api/v1/auth/setup", {"name": "mallory", "password": "another long password"}, anon=True); check("second claim refused", c == 409)
c, r = http("GET", "/api/v1/whoami"); check("admin session", c == 200 and r["actor"] == "jazz" and r["scope"] == "owner")
c, r = http("POST", "/api/v1/auth/login", {"name": "jazz", "password": "wrong password!"}, anon=True); check("wrong password refused", c == 401)
st, hd, text = raw("POST", "/api/v1/auth/login", json.dumps({"name": "jazz", "password": ADMIN_PW}), {"Content-Type": "application/json"})
check("login gives a session", st == 200 and "basewright_session=" in hd.get("set-cookie", ""))


# --- setup mode: gallery, start from EMPTY workspace
c, r = http("GET", "/api/v1/meta"); check("setup mode", c == 200 and r.get("setup") is True)
c, r = http("GET", "/api/v1/templates"); check("templates listed", {t["id"] for t in r["items"]} >= {"accounting", "cms", "crm", "distribution", "empty", "hr", "wms"})
check("distribution combines order, stock and ledger workflows", any(t["id"] == "distribution" and {"SalesOrder", "Delivery", "PurchaseOrder", "Item", "Posting"} <= set(t["entities"]) for t in r["items"]), str(r))
check("the HR template is offered", any(t["id"] == "hr" and t["title"] == "Human Resources" and len(t["entities"]) == 8 for t in r["items"]), str(r))
check("the CMS template is offered", any(t["id"] == "cms" and t["title"] == "Company website" and len(t["entities"]) == 15 for t in r["items"]), str(r))
c, picture = http("GET", "/assets/template-cms.jpg"); check("CMS gallery image served", c == 200 and picture[:2] == bytes([255, 216]))
c, picture = http("GET", "/assets/template-hr.jpg"); check("HR gallery image served", c == 200 and picture[:2] == bytes([255, 216]))
check("the warehouse template is offered", any(t["id"] == "wms" and t["title"] == "Warehouse" and len(t["entities"]) == 18 for t in r["items"]), str(r))
check("the accounting template is offered", any(t["id"] == "accounting" and t["title"] == "Accounting" and len(t["entities"]) == 22 for t in r["items"]), str(r))
c, r = http("GET", "/assets/icon.png"); check("icon served", c == 200 and r[1:4] == b"PNG")

# --- an empty app: an assistant reads its guide and sends a first version; choosing a ready-made app instead closes it
c, r = http("GET", "/api/v1/first-app"); check("an empty app says how far its start is", c == 200 and r["empty"] is True and r["connections"] == [] and r["version"] is None, str(r))
c, r = http("GET", "/api/v1/first-app", anon=True); check("only for someone signed in", c == 401)
c, r = mcp("tools/list"); check("the guide to a first app is offered", r["result"]["tools"][0]["name"] == "first_app_guide", str(r)[:200])
err, guide = tool("first_app_guide"); check("the guide holds a complete example", not err and "```yaml" in guide, str(guide)[:200])
err, first = tool("propose_change", {"contract": guide.split("```yaml\n")[1].split("```")[0], "summary": "Repair jobs, customers and payments"})
check("the example is accepted as a first version", not err and first["status"] == "proposed", str(first))
c, r = http("GET", "/api/v1/first-app"); check("the first version waits, in plain facts", r["version"]["id"] == first["id"] and [x["title"] for x in r["version"]["contents"]["records"]][:2] == ["Repair job", "Customer"], str(r))
c, r = http("GET", "/api/v1/meta"); check("nothing is live before approval", r.get("setup") is True)
c, r = http("POST", "/api/v1/workspace", {"template": "empty"}); check("empty workspace created", c == 201)
c, r = http("GET", f"/api/v1/changes/{first['id']}"); check("the waiting first version is closed, not deleted", r["status"] == "rejected" and "contract" in r, str(r)[:200])
c, r = http("POST", "/api/v1/workspace", {"template": "crm"}); check("workspace not overwritten", c == 409)

# --- MCP handshake
c, r = mcp("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "smoke", "version": "0"}})
check("mcp initialize", c == 200 and r["result"]["protocolVersion"] == "2025-06-18" and "tools" in r["result"]["capabilities"])
c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "method": "notifications/initialized"}); check("mcp notification -> 202", c == 202)
c, r = mcp("tools/list"); names = {t["name"] for t in r["result"]["tools"]}
check("mcp tools", {"describe_app", "create_record", "propose_change", "list_changes", "get_change", "explain_record"} <= names)

# --- build the app through MCP: propose -> human approves -> live, no restart
crm = cli("init", "--template", "crm", os.path.join(d, "tpl")); check("cli init", crm.returncode == 0)
crm_yaml = open(os.path.join(d, "tpl", "contract.yaml")).read()
with open(os.path.join(d, "tpl", "contract.yaml"), "a") as f: f.write("# mine\n")
r = cli("init", os.path.join(d, "tpl")); check("init keeps a contract that is there", r.returncode == 1 and "pass --force" in r.stderr and open(os.path.join(d, "tpl", "contract.yaml")).read() == crm_yaml + "# mine\n", r.stderr)
r = cli("init", "--force", os.path.join(d, "tpl")); check("init --force replaces it", r.returncode == 0 and open(os.path.join(d, "tpl", "contract.yaml")).read() == crm_yaml, r.stderr)
err, r = tool("validate_change", {"contract": "entities: {A: {fields: {x: {type: nope_missing}}}}\n"})
check("unknown type refused", err and "unknown type" in json.dumps(r))
err2, r2 = tool("validate_change", {"contract": "entities: {A: {fields: {x: {type: ref, entity: Zed}}}}"})
check("invalid contract refused", err2 and "unknown entity" in json.dumps(r2))
err, r = tool("validate_change", {"contract": crm_yaml}); check("validate reports diff", not err and r["class"] == "additive" and len(r["changes"]) >= 4)
check("change review includes access_diff and a holding guarantee",
      isinstance(r.get("access_diff"), list) and r["guarantees"][0]["status"] == "holds", str(r))
broken_crm = crm_yaml.replace("write: [Deal.weighted_amount]", "do: [delete], on: Deal", 1)
c, r = http("POST", "/api/v1/changes/validate", {"contract": broken_crm})
check("REST validate refuses a broken guarantee", c == 422 and r["error"]["code"] == "guarantee_broken", str(r))
err, r = tool("propose_change", {"contract": broken_crm, "summary": "Break the CRM guarantee"})
check("MCP propose refuses a broken guarantee", err and "guarantee_broken" in json.dumps(r), str(r))
err, chg = tool("propose_change", {"contract": crm_yaml, "summary": "Start the CRM: companies, contacts, deals, tasks"})
check("propose via mcp", not err and chg["status"] == "proposed")
err, r = tool("create_record", {"entity": "Company", "data": {"name": "Acme"}}); check("not live before approval", err)
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("owner approves", c == 200 and r["status"] == "applied")
check_links(raw, check, BASE, link_env["BASEWRIGHT_LINK_KEY"], http)
c, r = http("GET", "/api/v1/first-app"); check("a started app has no first version to make", c == 200 and r == {"empty": False}, str(r))
err, co = tool("create_record", {"entity": "Company", "data": {"name": "Acme Sdn Bhd"}}); check("live after approval, no restart", not err and co["id"])
check("contract file written", "Deal" in open(CONTRACT).read())

# --- engine rules identical through MCP
err, deal = tool("create_record", {"entity": "Deal", "data": {"title": "Server refresh", "company": co["id"], "amount": 60000, "probability": 40}})
check("computed field", not err and deal["weighted_amount"] == 24000 and deal["stage"] == "Lead")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Won"}}); check("lifecycle enforced", err and r["code"] == "transition_not_allowed")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Qualified"}}); check("valid transition", not err and r["stage"] == "Qualified")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"amount": -1}}); check("invariant enforced", err and r["code"] == "invariant_failed")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Lost"}}); check("guard refuses with its own message", err and r["code"] == "guard_failed" and r["message"] == "Give a lost reason before marking a deal Lost")
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Lost", "lost_reason": "   "}}); check("spaces-only text does not satisfy a guard", err and r["code"] == "guard_failed")
err, r = tool("create_record", {"entity": "Deal", "data": {"title": "x", "company": "nope", "amount": 1}}); check("reference must exist", err and r["code"] == "invalid_reference")
c, r = http("PATCH", f"/api/v1/records/Deal/{deal['id']}", {"close_date": "31/12/2026"}); check("date must be YYYY-MM-DD", c == 422 and r["error"]["code"] == "invalid_date")
c, r = http("PATCH", f"/api/v1/records/Deal/{deal['id']}", {"close_date": "2026-02-30"}); check("impossible date refused", c == 422)
c, r = http("PATCH", f"/api/v1/records/Deal/{deal['id']}", {"close_date": "2026-12-31"}); check("valid date accepted", c == 200)
c, r = http("GET", "/api/v1/records/Deal?stage=Qualified&limit=5"); check("list filter by query string", c == 200 and len(r["items"]) == 1)
c, r = http("GET", "/api/v1/records/Deal?stage=Won"); check("list filter excludes non-matches", c == 200 and r["items"] == [])
c, r = http("GET", "/api/v1/records/Deal?stagee=Won"); check("filter on an unknown field is an error", c == 400)
import re as _re
check("timestamps are ISO 8601", bool(_re.match(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$", deal["created_at"])), deal["created_at"])
bad_fn = crm_yaml.replace('expr: "amount >= 0"', 'expr: "nosuchfn(amount) >= 0"'); bad_field = crm_yaml.replace('expr: "amount >= 0"', 'expr: "amont >= 0"')
check("fixtures edited (bad exprs)", bad_fn != crm_yaml and bad_field != crm_yaml)
c, r = http("POST", "/api/v1/changes/validate", {"contract": bad_fn}); check("unknown function rejected when the contract is checked", c == 422 and "unknown function" in r["error"]["message"])
c, r = http("POST", "/api/v1/changes/validate", {"contract": bad_field}); check("misspelt field rejected when the contract is checked", c == 422 and "is not a field" in r["error"]["message"])
err, r = tool("list_records", {"entity": "Deal", "filter": {"stage": "Qualified"}}); check("list with filter", not err and r["total"] == 1)
c, r = http("GET", "/api/v1/records/Deal?limit=1"); ndeals = r.get("total", -1)
check("a list says how many records match", c == 200 and ndeals >= 1 and len(r["items"]) == 1 and (("next_offset" in r) == (ndeals > 1)), r)
c, slim = http("GET", "/api/v1/records/Deal?limit=1&fields=title&labels=1")
check("projected lists retain totals and only requested fields plus metadata", c == 200 and slim["total"] == ndeals and set(slim["items"][0]) <= {"id", "version", "created_at", "updated_at", "title"}, slim)
c, quick = http("GET", "/api/v1/records/Deal?limit=1&fields=title&labels=1&quick_total=1")
check("a small list still counts on a quiet refresh", c == 200 and quick["total"] == ndeals and quick["items"] == slim["items"], quick)
c, one = http("GET", f"/api/v1/records/Deal/{deal['id']}?fields=title&labels=1")
check("single-record projection retains its own label", c == 200 and one["title"] == deal["title"] and set(one) <= {"id", "version", "created_at", "updated_at", "title", "_labels"} and one["_labels"]["Deal"][deal["id"]] == deal["title"], one)
c, r = http("GET", "/api/v1/records/Deal?fields="); check("an empty projection is refused", c == 400 and r["error"]["code"] == "bad_request", r)
err, slim = tool("list_records", {"entity": "Deal", "limit": 1, "fields": ["title"]})
check("MCP projects after paging", not err and slim["returned"] == 1 and slim["total"] == ndeals and set(slim["items"][0]) <= {"id", "version", "created_at", "updated_at", "title"}, slim)
c, r = http("GET", "/api/v1/records/Deal?q=" + deal["title"][:4].lower()); check("search finds a record by part of a value, ignoring case", c == 200 and any(x["id"] == deal["id"] for x in r["items"]))
c, r = http("GET", "/api/v1/records/Deal?q=zzqqnothing"); check("search with no match is empty", c == 200 and r["items"] == [] and r["total"] == 0)
err, r1 = tool("list_records", {"entity": "Deal", "limit": 1}); err2, r2 = tool("list_records", {"entity": "Deal", "limit": 1, "offset": r1.get("next_offset", 0) if not err else 0})
check("mcp list_records pages with offset", not err and not err2 and (r1.get("next_offset") == 1) == (r1["total"] > 1) and (r1["total"] == 1 or r2["items"][0]["id"] != r1["items"][0]["id"]), (r1, r2))
err, r = tool("explain_record", {"entity": "Deal", "id": deal["id"]}); check("explain trace", not err and r["computed"]["weighted_amount"]["trace"])
c, r = http("DELETE", f"/api/v1/records/Company/{co['id']}"); check("a record others refer to cannot be deleted", c == 409 and r["error"]["code"] == "in_use")
err, r = tool("delete_record", {"entity": "Deal", "id": deal["id"], "confirm": False}); check("delete needs confirm", err)
c, r = http("PATCH", f"/api/v1/records/Deal/{deal['id']}", {"probability": 50, "version": 1}); check("stale version -> 409", c == 409)

# --- impact report + rollback: no data lost
smaller = crm_yaml.replace("      website: { type: url, label: Website }\n", "")
check("fixture edited", smaller != crm_yaml)
http("PATCH", f"/api/v1/records/Company/{co['id']}", {"website": "https://acme.example"})
c, rep = http("POST", "/api/v1/changes/validate", {"contract": smaller})
check("breaking change + impact", rep["class"] == "breaking" and any("website" in i for i in rep["impact"]) and rep["data_loss"] is False)
c, chg2 = http("POST", "/api/v1/changes", {"contract": smaller, "summary": "Drop website"})
c, r = http("POST", f"/api/v1/changes/{chg2['id']}/approve", {}); check("apply breaking change", c == 200)
c, r = http("POST", "/api/v1/records/Company", {"name": "B", "website": "x"}); check("removed field rejected", c == 422)
c, r = http("PATCH", f"/api/v1/records/Company/{co['id']}", {"employees": 12}); check("hidden field not shown", c == 200 and "website" not in r)
c, vs = http("GET", "/api/v1/versions"); prev = vs["current"] - 1
c, page = http("GET", "/api/v1/versions?limit=1&offset=1")
check("versions page newest first", c == 200 and page["total"] >= 2 and len(page["items"]) == 1 and page["items"][0]["version"] == prev)
c, page = http("GET", f"/api/v1/versions?q=v{prev}")
check("exact version keeps live marker separate", c == 200 and page["total"] == 1 and page["current"] == vs["current"] and page["items"][0]["version"] == prev)
check("invalid version offset rejected", http("GET", "/api/v1/versions?offset=-1")[0] == 400)
c, r = http("POST", f"/api/v1/versions/{prev}/rollback", {}); check("rollback", c == 200)
c, r = http("GET", f"/api/v1/records/Company/{co['id']}"); check("data survived rollback", r.get("website") == "https://acme.example")

# --- keys and scopes
use_key = cli("key", "create", "--name", "sales-ai", "--scope", "use", *dbargs("main", DB)).stdout.strip()
build_key = cli("key", "create", "--name", "builder-ai", "--scope", "build", *dbargs("main", DB)).stdout.strip()
owner_key = cli("key", "create", "--name", "owner", "--scope", "owner", *dbargs("main", DB)).stdout.strip()
check("keys created", all(k.startswith("kl_") for k in (use_key, build_key, owner_key)))
check("owner API key cannot change workspace design", http("POST", "/api/v1/appearance", {"design":"modern"}, key=owner_key)[0] == 403)
c, r = http("GET", "/api/v1/meta", anon=True); check("no key -> 401", c == 401)
c, r = mcp("tools/list", anon=True); check("mcp no key -> 401", c == 401)
c, r = http("GET", "/api/v1/meta", key="kl_wrong"); check("wrong key -> 401", c == 401)
c, r = http("GET", "/", anon=True); check("ui shell still loads", c == 200)
c, r = http("POST", "/api/v1/keys", {"name": "erp-sync", "scope": "use"}); check("admin creates key in UI", c == 201 and r["key"].startswith("kl_"))
c, r = http("GET", "/api/v1/keys", key=use_key); check("non-admin cannot list keys", c == 403)
c, r = mcp("tools/list", key=use_key); names = {t["name"] for t in r["result"]["tools"]}
check("use scope hides build tools", "propose_change" not in names and "create_record" in names)
c, r = mcp("tools/call", {"name": "propose_change", "arguments": {"contract": smaller, "summary": "x"}}, key=use_key); check("use key cannot call build tool", "error" in r)
c, r = mcp("initialize", {"protocolVersion": "2025-06-18"}, key=use_key)
check("mcp advertises guides as resources and prompts", "resources" in r["result"]["capabilities"] and "prompts" in r["result"]["capabilities"] and "basewright://app/guide" in r["result"]["instructions"], str(r))
c, r = mcp("resources/list", key=use_key); resources = r["result"]["resources"]
check("use scope lists the app guide and interactive workspace", len(resources) == 2 and resources[0]["uri"] == "basewright://app/guide" and resources[1]["mimeType"] == "text/html;profile=mcp-app", str(r))
c, r = mcp("resources/read", {"uri": resources[1]["uri"]}, key=use_key)
check("MCP Apps workspace", c == 200 and "ui/initialize" in r["result"]["contents"][0]["text"])
c, r = mcp("resources/read", {"uri": "basewright://skills/port"}, key=use_key); check("use scope cannot read the port guide", r.get("error", {}).get("code") == -32002, str(r))
c, r = mcp("resources/read", {"uri": "basewright://app/guide"}, key=use_key); check("the app guide is made from the live contract", "### Deal (`Deal`)" in r["result"]["contents"][0]["text"], str(r)[:500])
check("the app guide helps turn on notifications", "## Notifications on a new device" in r["result"]["contents"][0]["text"])
c, r = mcp("resources/read", {"uri": "basewright://skills/basewright"}, key=build_key); check("build scope reads the build guide", r["result"]["contents"][0]["text"].startswith("# Building with Basewright"))
c, r = mcp("prompts/get", {"name": "port-an-app", "arguments": {"source": "an old CRM on PostgreSQL"}}, key=build_key)
check("mcp prompt carries the port guide", r["result"]["messages"][1]["content"]["resource"]["uri"] == "basewright://skills/port", str(r)[:500])
c, r = http("GET", "/api/v1/contract", key=use_key); check("use key cannot read contract", c == 403)
err, chg3 = tool("propose_change", {"contract": smaller, "summary": "AI proposes dropping website"}, key=build_key); check("build key proposes", not err)
c, r = http("POST", f"/api/v1/changes/{chg3['id']}/approve", {}, key=build_key); check("build key cannot approve", c == 403)
c, r = http("POST", f"/api/v1/changes/{chg3['id']}/reject", {"note": "no"}, key=owner_key); check("owner rejects", c == 200 and r["status"] == "rejected")
c, r = http("GET", "/api/v1/audit", key=owner_key)
check("audit has actor + surface", any(a["actor"] == "builder-ai" and a["surface"] == "mcp" for a in r["items"]))
c, r = http("GET", "/api/v1/audit?limit=2", key=owner_key); check("audit pages", c == 200 and len(r["items"]) == 2 and r["total"] > 2 and r["next_offset"] == 2, r)
c, r2 = http("GET", "/api/v1/audit?limit=2&offset=2", key=owner_key); check("audit next page continues", c == 200 and r2["items"] and r2["items"][0] != r["items"][0])
c, r = http("GET", "/api/v1/audit?q=BUILDER-AI", key=owner_key); check("audit search", c == 200 and r["items"] and all("builder-ai" in (a["actor"] or "") or "builder-ai" in (a["action"] or "") or "builder-ai" in (a["id"] or "") for a in r["items"]))
c, r = http("GET", "/api/v1/audit?actor=x", key=owner_key); check("audit refuses unknown options", c == 400)
# several threads answer requests: writes and reads at the same moment must all land, each exactly once
import threading as _th
_before = http("GET", "/api/v1/records/Task?limit=1", key=owner_key)[1]["total"]
_codes, _lock = [], _th.Lock()
def _hit(i):
    c = http("POST", "/api/v1/records/Task", {"subject": f"Parallel task {i}"}, key=owner_key)[0] if i < 30 else http("GET", "/api/v1/records/Task?limit=5", key=owner_key)[0]
    with _lock:
        _codes.append(c)
_ts = [_th.Thread(target=_hit, args=(i,)) for i in range(80)]
[t.start() for t in _ts]; [t.join() for t in _ts]
check("80 simultaneous requests (30 writes) all succeed", sorted(set(_codes)) in ([200, 201], [201, 200]) and len(_codes) == 80, _codes)
check("and every write landed exactly once", http("GET", "/api/v1/records/Task?limit=1", key=owner_key)[1]["total"] == _before + 30)
check("key revoke", cli("key", "revoke", "sales-ai", *dbargs("main", DB)).returncode == 0 and http("GET", "/api/v1/meta", key=use_key)[0] == 401)

# --- people: admin adds users with roles
c, r = http("POST", "/api/v1/users", {"name": "test-member", "password": "test-member long password", "role": "use"}); check("admin adds a person", c == 201)
c, r = http("POST", "/api/v1/users", {"name": "test-member", "password": "test-member long password", "role": "use"}); check("duplicate user refused", c == 422)
st, hd, text = raw("POST", "/api/v1/auth/login", json.dumps({"name": "test-member", "password": "test-member long password"}), {"Content-Type": "application/json"})
member_session = hd["set-cookie"].split(";")[0]
c, r = http("GET", "/api/v1/records/Company", session=member_session); check("staff can use records", c == 200)
c, r = http("GET", "/api/v1/remote-access", session=member_session)
check("staff can read limited remote access status", c == 200 and r["limited"] is True and r["can_change"] is False and "gate" not in r)
c, r = http("GET", "/api/v1/users", session=member_session); check("staff cannot manage people", c == 403)
c, r = http("GET", "/api/v1/contract", session=member_session); check("staff cannot read contract", c == 403)
c, r = http("DELETE", "/api/v1/users/jazz"); check("last admin cannot be removed", c == 422)
c, r = http("POST", "/api/v1/users/jazz/role", {"role": "use"}); check("last admin cannot be demoted", c == 422)
c, r = http("POST", "/api/v1/account/password", {"current": "nope nope nope", "new": "a brand new password"}, session=member_session); check("change password needs current", c == 422)
for _ in range(5):
    http("POST", "/api/v1/auth/login", {"name": "ghost", "password": "wrong wrong wrong"}, anon=True)
c, r = http("POST", "/api/v1/auth/login", {"name": "ghost", "password": "wrong wrong wrong"}, anon=True); check("repeated wrong logins are locked out", c == 429)
st, hd, _ = raw("POST", "/api/v1/records/Company", json.dumps({"name": "x"}), {"Content-Type": "application/json", "Cookie": cookie, "Origin": "https://evil.example"})
check("cross-site request with session cookie refused", st == 403)
st, hd, _ = raw("POST", "/api/v1/records/Company", json.dumps({"name": "x"}), {**FOREIGN_PAGE, "Cookie": cookie})
check("Origin: null (sandboxed iframe on any site) counts as cross-site", st == 403)
st, hd, _ = raw("POST", "/api/v1/records/Company", json.dumps({"name": "x"}), {"Content-Type": "text/plain", "Cookie": cookie, "Sec-Fetch-Site": "cross-site"})
check("a cross-site write without Origin is refused too", st == 403)

# --- OAuth for MCP: dynamic registration + PKCE; people sign in with their account
import base64, hashlib, urllib.parse
FORM = {"Content-Type": "application/x-www-form-urlencoded"}
st, h, _ = raw("POST", "/mcp", "{}", {"Content-Type": "application/json"})
check("401 points to oauth metadata", st == 401 and "resource_metadata=" in h.get("www-authenticate", ""))
c, prm = http("GET", "/.well-known/oauth-protected-resource", anon=True); check("protected resource metadata", prm["resource"].endswith("/mcp"))
c, asm = http("GET", "/.well-known/oauth-authorization-server", anon=True); check("authorization server metadata", "S256" in asm["code_challenge_methods_supported"] and asm["registration_endpoint"].endswith("/oauth/register"))
c, bad = http("POST", "/oauth/register", {"redirect_uris": ["http://evil.example/cb"]}, anon=True); check("non-https redirect refused", c == 400)
CB = "https://claude.ai/api/mcp/auth_callback"
c, cl = http("POST", "/oauth/register", {"client_name": "Claude <test>", "redirect_uris": [CB]}, anon=True); check("dynamic client registration", c == 201 and cl["client_id"])
verifier = "v" * 50
challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
q = {"response_type": "code", "client_id": cl["client_id"], "redirect_uri": CB, "state": "st 1&x", "code_challenge": challenge, "code_challenge_method": "S256"}
st, h, page = raw("GET", "/oauth/authorize?" + urllib.parse.urlencode(q))
check("sign-in page", st == 200 and "Claude &lt;test&gt;" in page and "<test>" not in page and 'name="password"' in page and h.get("x-frame-options") == "DENY")
# What a browser sends when the page's own form is submitted: under
# `Referrer-Policy: no-referrer` it sends `Origin: null`, which the server refuses.
policy = h.get("referrer-policy", "")
check("sign-in page keeps the referrer to itself, so its form carries its own Origin", policy in ("same-origin", "strict-origin", "strict-origin-when-cross-origin"))
OWN_FORM = {**FORM, "Origin": "null" if policy == "no-referrer" else f"http://127.0.0.1:{PORT}", "Sec-Fetch-Site": "same-origin"}
st, h, page = raw("GET", "/oauth/authorize?" + urllib.parse.urlencode(q), headers={"Cookie": member_session})
check("already signed in: no password asked", st == 200 and 'name="password"' not in page and "test-member" in page)
st, h, page = raw("GET", "/oauth/authorize?" + urllib.parse.urlencode({**q, "redirect_uri": "https://evil.example/cb"}))
check("unregistered redirect refused, no redirect", st == 400 and "location" not in h)
def authorize(user, pw, scope, action="allow"):
    return raw("POST", "/oauth/authorize", urllib.parse.urlencode({**q, "username": user, "password": pw, "grant_scope": scope, "action": action}), OWN_FORM)
st, h, page = authorize("test-member", "not her password", "use"); check("wrong password on sign-in page", st == 400 and "not accepted" in page)
st, h, page = authorize("test-member", "test-member long password", "use", "deny"); check("deny returns error to client", st == 302 and "error=access_denied" in h["location"])
st, h, page = authorize("test-member", "test-member long password", "build"); check("cannot grant more than the role allows", st == 400)
st, h, _ = authorize("test-member", "test-member long password", "use"); loc = urllib.parse.urlparse(h.get("location", "")); got = urllib.parse.parse_qs(loc.query)
check("approve redirects with code + state", st == 302 and h["location"].startswith(CB) and got["state"] == ["st 1&x"])
def token(**kw):
    st, h, body = raw("POST", "/oauth/token", urllib.parse.urlencode(kw), FORM)
    return st, json.loads(body)
code = got["code"][0]
st, t = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier="w" * 50)
check("wrong PKCE verifier refused", st == 400 and t["error"] == "invalid_grant")
st, t = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier=verifier)
check("code is single use", st == 400)
st, h, _ = authorize("test-member", "test-member long password", "use"); code = urllib.parse.parse_qs(urllib.parse.urlparse(h["location"]).query)["code"][0]
st, t = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier=verifier)
check("token exchange", st == 200 and t["access_token"].startswith("kat_") and t["refresh_token"] and t["scope"] == "use")
err, r = tool("list_records", {"entity": "Company"}, key=t["access_token"]); check("mcp works with oauth token", not err and r["total"] == 1)
ui_type = "text/html;profile=mcp-app"
c, r = mcp("initialize", {"protocolVersion": "2025-06-18", "clientInfo": {"name":"test","version":"1"},
    "capabilities":{"extensions":{"io.modelcontextprotocol/ui":{"mimeTypes":[ui_type]}}}}, key=t["access_token"])
check("OAuth MCP Apps discovery", c == 200 and "resources" in r["result"]["capabilities"])
c, r = mcp("tools/list", key=t["access_token"]); check("oauth token scope applies", "propose_change" not in {x["name"] for x in r["result"]["tools"]})
ui_uri = next(x for x in r["result"]["tools"] if x["name"] == "show_card")["_meta"]["ui"]["resourceUri"]
check("Read tools show no card by themselves", "resourceUri" not in str(next(x for x in r["result"]["tools"] if x["name"] == "list_records")))
launcher = next(x for x in r["result"]["tools"] if x["name"] == "open_workspace")
check("OAuth publishes both workspace links", launcher["_meta"]["ui"]["resourceUri"] == launcher["_meta"]["ui/resourceUri"] == ui_uri)
c, r = mcp("tools/call", {"name":"open_workspace","arguments":{"page":"overview"}}, key=t["access_token"])
check("OAuth requests the overview", r["result"]["structuredContent"]["workspace"] is True)
check("OAuth workspace follows chat by default", r["result"]["_meta"]["basewright"]["theme"] == "host")
for choice in ("dark", "light", "host"):
    c, r = mcp("tools/call", {"name":"workspace_theme","arguments":{"theme":choice}}, key=t["access_token"])
    check(f"OAuth saves {choice} appearance", r["result"]["_meta"]["basewrightData"]["theme"] == choice)
    c, r = mcp("tools/call", {"name":"open_workspace","arguments":{}}, key=t["access_token"])
    check(f"Fresh OAuth workspace restores {choice}", r["result"]["_meta"]["basewright"]["theme"] == choice)
c, r = mcp("resources/read", {"uri": ui_uri}, key=t["access_token"])
check("OAuth reads the linked MCP App", c == 200 and r["result"]["contents"][0]["mimeType"] == "text/html;profile=mcp-app")
c, r = mcp("tools/call", {"name":"workspace_read","arguments":{"path":"/meta"}}, key=t["access_token"])
check("OAuth can load workspace metadata", "Company" in r["result"]["_meta"]["basewrightData"]["entities"])
c, r = http("GET", "/api/v1/performance?window=1h&sort=name")
labels = {row["label"] for row in r["calls"]}
check("Workspace discovery timings", {"MCP initialize (Apps)", "MCP tools/list", "MCP workspace resource", "MCP open_workspace", "MCP workspace_read"} <= labels, labels)
c, r = mcp("tools/call", {"name": "list_records", "arguments": {"entity": "Company"}}, key=t["access_token"])
check("OAuth app data matches text fallback", r["result"]["structuredContent"] == json.loads(r["result"]["content"][0]["text"]))
err, r = tool("create_record", {"entity": "Task", "data": {"subject": "Call Acme"}}, key=t["access_token"])
c, r = http("GET", "/api/v1/audit"); check("audit names the person behind the AI client", any(a["actor"] == "test-member" and a["surface"] == "mcp" and a["entity"] == "Task" for a in r["items"]))
# admin consents via existing browser session, asks for build
st, h, _ = raw("POST", "/oauth/authorize", urllib.parse.urlencode({**q, "grant_scope": "build", "action": "allow"}), {**FORM, "Cookie": cookie})
code = urllib.parse.parse_qs(urllib.parse.urlparse(h["location"]).query)["code"][0]
st, ta = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier=verifier)
check("admin connects AI client with build", st == 200 and ta["scope"] == "build")
err, chg4 = tool("propose_change", {"contract": smaller, "summary": "AI proposal via oauth"}, key=ta["access_token"]); check("ai client can propose", not err)
c, r = http("POST", f"/api/v1/changes/{chg4['id']}/approve", {}, key=ta["access_token"]); check("ai client can never approve, even for an admin", c == 403)
c, r = http("POST", f"/api/v1/changes/{chg4['id']}/reject", {}); check("admin decides in the UI", c == 200)
st, t2 = token(grant_type="refresh_token", refresh_token=t["refresh_token"], client_id=cl["client_id"]); check("refresh", st == 200 and t2["access_token"] != t["access_token"])
st, t3 = token(grant_type="refresh_token", refresh_token=t["refresh_token"], client_id=cl["client_id"]); check("refresh token rotates", st == 400)
c, r = http("POST", "/api/v1/users/test-member/password", {"password": MEMBER_NEW_PW}); check("admin resets a password", c == 200)
check("a password reset ends the AI client's access too", mcp("tools/list", key=t2["access_token"])[0] == 401 and token(grant_type="refresh_token", refresh_token=t2["refresh_token"], client_id=cl["client_id"])[0] == 400)
st, h, _ = authorize("test-member", MEMBER_NEW_PW, "use"); code = urllib.parse.parse_qs(urllib.parse.urlparse(h["location"]).query)["code"][0]
st, t5 = token(grant_type="authorization_code", code=code, client_id=cl["client_id"], redirect_uri=CB, code_verifier=verifier); check("reconnect with the new password", st == 200)
st, hd, _ = raw("POST", "/api/v1/auth/login", json.dumps({"name": "test-member", "password": MEMBER_NEW_PW}), {"Content-Type": "application/json"})
member_session = hd["set-cookie"].split(";")[0]
c, r = http("DELETE", "/api/v1/users/test-member"); check("admin removes a person", c == 200)
check("removing the person kills their AI client access", mcp("tools/list", key=t5["access_token"])[0] == 401)
check("and their browser session", http("GET", "/api/v1/whoami", session=member_session)[0] == 401)
c, r = http("POST", "/api/v1/users", {"name": "test-member", "password": MEMBER_OTHER_PW, "role": "use"})
check("a new person with the same name does not inherit the old AI client", c == 201 and token(grant_type="refresh_token", refresh_token=t5["refresh_token"], client_id=cl["client_id"])[0] == 400 and mcp("tools/list", key=t5["access_token"])[0] == 401)
http("DELETE", "/api/v1/users/test-member")
# a key made with a person's key goes with that person
c, r = http("POST", "/api/v1/users", {"name": "test-admin", "password": MEMBER_OTHER_PW, "role": "owner"})
st, hd, _ = raw("POST", "/api/v1/auth/login", json.dumps({"name": "test-admin", "password": MEMBER_OTHER_PW}), {"Content-Type": "application/json"})
c, r = http("POST", "/api/v1/keys", {"name": "own-key", "scope": "owner"}, session=hd["set-cookie"].split(";")[0]); own_key = r["key"]
c, r = http("POST", "/api/v1/keys", {"name": "key-of-key", "scope": "owner"}, key=own_key); key_of_key = r["key"]
check("a key made with a key works", http("GET", "/api/v1/keys", key=key_of_key)[0] == 200)
c, r = http("DELETE", "/api/v1/users/test-admin")
check("removing the person ends their keys and the keys made with them", c == 200 and [http("GET", "/api/v1/keys", key=k)[0] for k in (own_key, key_of_key)] == [401, 401])

# --- digital employees: a model provider, an employee, and a task through the command-line mode
AG = "/api/v1/agents"
PLAIN_HTTP = "http" + "://"  # the address this check expects to be refused
c, r = http("PUT", AG + "/providers/main", {"mode": "api", "kind": "openai", "base_url": PLAIN_HTTP + "203.0.113.5/v1", "model": "m", "api_key": "sk-smoke-secret"})
check("employees: a model on the open internet must use https", c == 422, str(r))
c, r = http("PUT", AG + "/providers/main", {"mode": "api", "kind": "anthropic", "model": "claude-opus-5-5", "api_key": "sk-smoke-secret"})
check("employees: provider saved and its key is not returned", c == 200 and r["has_key"] is True and "sk-smoke-secret" not in json.dumps(r), str(r))
c, r = http("GET", AG); check("employees: the list never shows a key", c == 200 and "sk-smoke-secret" not in json.dumps(r) and r["available"] is True)
# Use the stand-in Claude command on this server.
c, r = http("PUT", AG + "/providers/cli", {"mode": "claude_code", "isolation": "sandbox", "native_login_approved": True})
check("employees: Claude Code provider saved", c == 200 and r["mode"] == "claude_code", str(r))
c, r = http("PUT", AG + "/providers/cli-unapproved", {"mode": "claude_code", "isolation": "sandbox"})
check("employees: sandbox provider requires native login approval", c == 409 and r["error"]["code"] == "native_login_needs_approval", str(r))
c, r = http("PUT", AG + "/employees/owner-pm", {"title": "Owner PM", "manager": "jazz", "provider": "cli"})
check("employees: created with a manager", c == 200 and r["manager"] == "jazz", str(r))
c, r = http("POST", "/api/v1/auth/login", {"name": "owner-pm", "password": "any password at all"}, anon=True); check("employees: its account cannot sign in", c == 401)
c, r = http("POST", AG + "/employees/owner-pm/runs", {"task": "Count the companies"}); check("employees: task handed over", c == 201, str(r))
run_id = r["id"]
for _ in range(100):
    c, r = http("GET", AG + "/runs/" + run_id)
    if r.get("status") not in ("queued", "running"):
        break
    time.sleep(0.1)
check("employees: the task ran through the command line", r.get("status") == "done" and r.get("result") == "Counted the companies." and r.get("mode") == "claude_code", str(r))
c, r = http("DELETE", AG + "/providers/cli"); check("employees: a provider in use cannot be removed", c == 409, str(r))
c, r = http("DELETE", AG + "/employees/owner-pm"); check("employees: removed", c == 200, str(r))

# --- stdio MCP against the same workspace
msgs = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "s", "version": "0"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_records", "arguments": {"entity": "Company"}}}]
out = subprocess.run([BIN, "mcp", "--contract", CONTRACT, *dbargs("main", DB)], input="\n".join(json.dumps(m) for m in msgs) + "\n", capture_output=True, text=True, timeout=20)
lines = [json.loads(l) for l in out.stdout.splitlines() if l.strip()]
check("stdio mcp", len(lines) == 2 and json.loads(lines[1]["result"]["content"][0]["text"])["total"] == 1, out.stderr)

srv.terminate()
srv.wait(timeout=10)

# --- a fresh server reached from outside (tunnel) cannot be claimed without the console code
d2 = tempfile.mkdtemp(prefix="basewright-smoke-")
srv = subprocess.Popen([BIN, "serve", "--contract", os.path.join(d2, "c.yaml"), *dbargs("fresh", os.path.join(d2, "k.db")), "--port", str(PORT)], stdout=subprocess.PIPE, text=True)
setup_code = ""
for _ in range(5):
    line = srv.stdout.readline()
    if "setup code:" in line:
        setup_code = line.strip().split()[-1]
        break
check("console prints a setup code", len(setup_code) == 19)
for _ in range(50):
    try:
        urllib.request.urlopen(BASE + "/", timeout=1)
        break
    except Exception:
        time.sleep(0.1)
st, h, body = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "mallory", "password": MALLORY_PW}), FOREIGN_PAGE)
check("a web page on another site cannot claim a fresh local server", st == 403 and json.loads(raw("GET", AUTH_STATE)[2])["claimed"] is False)
REMOTE = {"Content-Type": "application/json", "Host": "basewright.example.com", "X-Forwarded-For": "203.0.113.9", "X-Forwarded-Proto": "https"}
st, h, body = raw("GET", AUTH_STATE, headers=REMOTE); check("remote visitor is told a setup code is needed", json.loads(body)["setup_code_required"] is True)
st, h, body = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "mallory", "password": MALLORY_PW}), REMOTE); check("stranger cannot claim a public server", st == 403)
st, h, body = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "mallory", "password": MALLORY_PW, "setup_code": "AAAA-BBBB"}), REMOTE); check("wrong setup code refused", st == 403)
st, h, body = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "owner", "password": "owner long password", "setup_code": setup_code.lower()}), REMOTE)
check("owner claims remotely with the console code", st == 201 and "Secure" in h.get("set-cookie", ""))
srv.terminate()
srv.wait(timeout=10)

# --- build flow: dev server (live reload, no sign-in) -> diff -> propose to "production" -> admin approves
def start(args, **kw):
    pr = subprocess.Popen([BIN, *args], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **kw)
    for _ in range(50):
        try:
            urllib.request.urlopen(BASE + "/", timeout=1)
            break
        except Exception:
            time.sleep(0.1)
    return pr
dev_dir = tempfile.mkdtemp(prefix="basewright-dev-")
srv = start(["dev", "--port", str(PORT), *(dbargs("dev", "") if PG else [])], cwd=dev_dir)
DEVC = os.path.join(dev_dir, "contract.yaml")
st, h, body = raw("GET", "/api/v1/meta"); check("dev: local request needs no sign-in", st == 200 and json.loads(body)["entities"] == {})
st, h, body = raw("GET", "/api/v1/meta", headers={"X-Forwarded-For": "203.0.113.9"}); check("dev: relayed request still needs sign-in", st == 401)
st, h, body = raw("POST", "/api/v1/users", json.dumps({"name": "mallory", "password": MALLORY_PW, "role": "owner"}), FOREIGN_PAGE)
check("dev: a web page on another site cannot act as the dev admin", st == 403)
open(DEVC, "w").write(crm_yaml)
st, h, body = raw("POST", "/api/v1/records/Company", json.dumps({"name": "Dev Co"}), {"Content-Type": "application/json"}); check("dev: contract edit is live at once", st == 201)
open(DEVC, "w").write(crm_yaml.replace("type: money, label: Amount, currency: MYR, required: true", "type: banana"))
st, h, body = raw("GET", "/api/v1/dev/status"); ds = json.loads(body); check("dev: broken contract reported", ds["contract_ok"] is False and "banana" in ds["contract_errors"][0])
st, h, body = raw("GET", "/api/v1/records/Company"); check("dev: last good contract keeps serving", st == 200 and len(json.loads(body)["items"]) == 1)
NEW = crm_yaml.replace("      lost_reason: { type: text, label: Lost reason }\n", "      lost_reason: { type: text, label: Lost reason }\n      source: { type: enum, values: [Referral, Website, Event] }\n")
NEW = NEW.replace("      website: { type: url, label: Website }", "      website: { type: url, label: Website }\n      reg_no: { type: text, unique: true, label: \"Registration number\" }")
check("fixture edited (source)", NEW != crm_yaml)
open(DEVC, "w").write(NEW)
st, h, body = raw("GET", "/api/v1/openapi.json"); oa = json.loads(body)
check("openapi follows the contract", oa["components"]["schemas"]["DealInput"]["properties"]["source"]["enum"] == ["Referral", "Website", "Event"] and "/api/v1/records/Deal/{id}" in oa["paths"] and oa["components"]["schemas"]["Deal"]["properties"]["weighted_amount"]["readOnly"] is True)
J = {"Content-Type": "application/json"}
st, h, body = raw("POST", "/api/v1/records/Company", json.dumps({"name": "U1", "reg_no": "123456-A"}), J); u1 = json.loads(body)
st2, h, body2 = raw("POST", "/api/v1/records/Company", json.dumps({"name": "U2", "reg_no": "123456-A"}), J)
check("unique field refuses a duplicate, using its label", st == 201 and st2 == 422 and json.loads(body2)["error"]["code"] == "not_unique" and "Registration number" in json.loads(body2)["error"]["message"], body2)
st, h, body = raw("PATCH", f"/api/v1/records/Company/{u1['id']}", json.dumps({"name": "U1 renamed"}), J); check("a record does not clash with itself", st == 200, body)
# --- totals across child records (rollups) and locking of final records
QUOTE = """basewright: 1
app: { name: quotes, title: Quotes }
entities:
  Quotation:
    fields:
      number: { type: text, required: true, unique: true }
      status: { type: enum, values: [Draft, Sent, Accepted], default: Draft }
    computed:
      subtotal: { type: money, rollup: { entity: QuotationLine, via: quotation, op: sum, field: line_total } }
      line_count: { type: number, rollup: { entity: QuotationLine, via: quotation, op: count } }
      largest_line: { type: money, rollup: { entity: QuotationLine, via: quotation, op: max, field: line_total } }
      big_lines: { type: number, rollup: { entity: QuotationLine, via: quotation, op: count, where: "unit_price >= 1000" } }
      total: { type: money, expr: "round(subtotal * 1.08, 2)" }
    invariants:
      - { id: limit, expr: "subtotal <= 10000", message: "A quotation cannot be over 10,000" }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Sent, Accepted]
      terminal: [Accepted]
      lock_terminal: true
      transitions:
        - { name: send, from: [Draft], to: Sent, guard: "line_count > 0", message: "Add at least one line before sending" }
        - { name: accept, from: [Sent], to: Accepted }
  QuotationLine:
    fields:
      quotation: { type: ref, entity: Quotation, required: true, part_of: true }
      description: { type: text, required: true }
      quantity: { type: number, required: true }
      unit_price: { type: money, required: true }
    computed:
      line_total: { type: money, expr: "quantity * unit_price" }
  Receipt:
    fields:
      ref: { type: text, numbering: { pattern: "R-{seq:3}" } }
      note: { type: text }
"""
open(DEVC, "w").write(QUOTE)
def dj(method, path, body=None):
    st, h, text = raw(method, path, json.dumps(body) if body is not None else None, J)
    return st, json.loads(text) if text else None
c, q = dj("POST", "/api/v1/records/Quotation", {"number": "Q-001"}); check("rollup: empty parent totals zero", c == 201 and q["subtotal"] == 0 and q["line_count"] == 0 and q["largest_line"] is None, str(q))
QP = f"/api/v1/records/Quotation/{q['id']}"
c, r = dj("GET", QP + "/moves"); check("a record says which moves its guards rule out", c == 200 and r["ruled_out"] == ["Sent"], str(r))
c, r = dj("PATCH", QP, {"status": "Sent"}); check("rollup usable in a guard", c == 422 and r["error"]["message"] == "Add at least one line before sending")
dj("POST", "/api/v1/records/QuotationLine", {"quotation": q["id"], "description": "Laptop", "quantity": 2, "unit_price": 3500})
c, l2 = dj("POST", "/api/v1/records/QuotationLine", {"quotation": q["id"], "description": "Setup", "quantity": 1, "unit_price": 500})
c, r = dj("GET", QP); check("rollup: parent total follows its lines", r["subtotal"] == 7500 and r["line_count"] == 2 and r["largest_line"] == 7000 and r["total"] == 8100, str(r))
check("rollup where: counts only matching lines", r["big_lines"] == 1, str(r))
dj("PATCH", f"/api/v1/records/QuotationLine/{l2['id']}", {"unit_price": 1000})
c, r = dj("GET", QP); check("rollup where: follows a line that starts to match", r["big_lines"] == 2, str(r))
c, r = dj("GET", "/api/v1/records/Quotation"); check("rollup: list view is current after a line changes", r["items"][0]["subtotal"] == 8000)
c, r = dj("GET", f"/api/v1/explain/Quotation/{q['id']}"); check("explain says where a total comes from", r["rollups"]["subtotal"]["result"] == 8000 and r["computed"]["total"]["result"] == 8640)
c, r1 = dj("POST", "/api/v1/records/Receipt", {"note": "first"}); c, r2 = dj("POST", "/api/v1/records/Receipt", {"note": "second"})
check("numbering: records get the next number of their series", (r1["ref"], r2["ref"]) == ("R-001", "R-002"), f"{r1} {r2}")
c, r = dj("PATCH", f"/api/v1/records/Receipt/{r1['id']}", {"ref": "R-999"}); check("numbering: a number cannot be changed", c == 403 and r["error"]["code"] == "not_allowed", str(r))
c, r = dj("GET", "/api/v1/sequences"); check("numbering: the series is listed for admins", c == 200 and any(x["series"] == "R-{seq}" and x["last"] == 2 for x in r["items"]), str(r))
c, r = dj("POST", "/api/v1/records/QuotationLine", {"quotation": q["id"], "description": "Extra", "quantity": 1, "unit_price": 2500})
check("parts: a line that breaks its quotation's rule is refused", c == 422 and r["error"]["code"] == "invariant_failed" and "cannot be over 10,000" in r["error"]["message"], str(r))
c, r = dj("GET", QP + "/moves"); check("a record rules out no move once its guard passes", c == 200 and r["ruled_out"] == [], str(r))
c, r = dj("PATCH", QP, {"status": "Sent"}); check("guard passes once there are lines", c == 200)
c, r = dj("PATCH", QP, {"status": "Accepted"}); check("accept", c == 200 and r["status"] == "Accepted")
c, r = dj("PATCH", QP, {"number": "Q-999"}); check("final record is locked against edits", c == 409 and r["error"]["code"] == "record_locked")
c, r = dj("DELETE", QP); check("final record is locked against delete", c == 409)
c, r = dj("PATCH", f"/api/v1/records/QuotationLine/{l2['id']}", {"quantity": 2}); check("parts: lines of a locked quotation are locked", c == 409 and r["error"]["code"] == "record_locked" and "Accepted" in r["error"]["message"], str(r))
c, r = dj("POST", "/api/v1/batch", {"operations": [
    {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"number": "Q-002"}, "ref": "q"},
    {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "description": "Desk", "quantity": 2, "unit_price": 400}}]})
check("batch: a quotation and its line in one step", c == 200 and r["results"][1]["body"]["quotation"] == r["results"][0]["body"]["id"], str(r))
c, r = dj("POST", "/api/v1/batch", {"operations": [
    {"method": "POST", "path": "/api/v1/records/Quotation", "body": {"number": "Q-003"}, "ref": "q"},
    {"method": "POST", "path": "/api/v1/records/QuotationLine", "body": {"quotation": "$q.id", "description": "Too much", "quantity": 1, "unit_price": 20000}}]})
c2, l = dj("GET", "/api/v1/records/Quotation?number=Q-003")
check("batch: one failure saves nothing", c == 422 and r["error"]["operation"] == 1 and l["total"] == 0, f"{r} {l}")
bad = os.path.join(dev_dir, "bad-rollup.yaml"); open(bad, "w").write(QUOTE.replace("via: quotation, op: sum", "via: description, op: sum"))
r = cli("validate", bad); check("rollup through a non-ref field is rejected", r.returncode == 1 and "must be a ref field" in r.stderr, r.stderr)
# --- kept totals: a rollup with store: true is a running balance with a floor
KEPT = """basewright: 1
app: { name: stock, title: Stock }
entities:
  Bin:
    fields:
      code: { type: text, required: true }
    computed:
      on_hand: { type: number, rollup: { entity: Move, via: bin, op: sum, field: qty, store: true, min: 0, message: "Not enough stock in this bin" } }
      moves: { type: number, rollup: { entity: Move, via: bin, op: count, store: true } }
  Move:
    fields:
      bin: { type: ref, entity: Bin, required: true, part_of: true }
      qty: { type: number, required: true }
"""
open(DEVC, "w").write(KEPT)
c, kb = dj("POST", "/api/v1/records/Bin", {"code": "A-01"}); KB = f"/api/v1/records/Bin/{kb['id']}"
check("kept total: a new record has nothing counted", c == 201 and kb["on_hand"] == 0 and kb["moves"] == 0, str(kb))
c, m1 = dj("POST", "/api/v1/records/Move", {"bin": kb["id"], "qty": 5})
c, r = dj("POST", "/api/v1/records/Move", {"bin": kb["id"], "qty": -6}); check("kept total: the floor refuses a write that would cross it", c == 422 and r["error"]["message"] == "Not enough stock in this bin", str(r))
c, r = dj("PATCH", f"/api/v1/records/Move/{m1['id']}", {"qty": 8}); c, r = dj("GET", KB); check("kept total: follows a changed child", r["on_hand"] == 8 and r["moves"] == 1, str(r))
c, r = dj("DELETE", f"/api/v1/records/Move/{m1['id']}"); c, r = dj("GET", KB); check("kept total: follows a deleted child", r["on_hand"] == 0 and r["moves"] == 0, str(r))
bad = os.path.join(dev_dir, "bad-kept.yaml"); open(bad, "w").write(KEPT.replace("op: count, store: true", "op: max, field: qty, store: true"))
r = cli("validate", bad); check("kept total: only sum and count can be kept", r.returncode == 1 and "can be kept" in r.stderr, r.stderr)
# --- webhooks: an automation's webhook step posts JSON to the receiver after the run
import http.server as _hs
_hooks = []
class _Hook(_hs.BaseHTTPRequestHandler):
    def do_POST(self):
        _hooks.append((self.path, dict(self.headers), self.rfile.read(int(self.headers.get("Content-Length", 0)))))
        self.send_response(204); self.end_headers()
    def log_message(self, *a): pass
_hsrv = _hs.HTTPServer(("127.0.0.1", 0), _Hook); _th.Thread(target=_hsrv.serve_forever, daemon=True).start()
HOOKS = f"""basewright: 1
app: {{ name: site, title: Site }}
roles:
  bot: {{ title: Bot }}
webhooks:
  site: {{ url: "http://127.0.0.1:{_hsrv.server_address[1]}/hook" }}
entities:
  Post:
    fields:
      title: {{ type: text, required: true }}
      status: {{ type: enum, values: [Draft, Published], default: Draft }}
    lifecycle: {{ field: status, initial: Draft, states: [Draft, Published], transitions: [ {{ name: publish, from: [Draft], to: Published }} ] }}
    access:
      - {{ roles: [bot], allow: [read] }}
automations:
  tell:
    run_as: bot
    when: {{ entity: Post, moves: publish }}
    do:
      - webhook: {{ to: site, fields: [title, status] }}
"""
open(DEVC, "w").write(HOOKS)
c, hp = dj("POST", "/api/v1/records/Post", {"title": "Hello"}); dj("PATCH", f"/api/v1/records/Post/{hp['id']}", {"status": "Published"})
for _ in range(50):
    if _hooks: break
    time.sleep(0.1)
hb = json.loads(_hooks[0][2]) if _hooks else {}
check("webhook: posted after the move, with only the listed fields", len(_hooks) == 1 and hb.get("id") == hp["id"] and hb.get("data") == {"title": "Hello", "status": "Published"}, str(_hooks))
check("webhook: names itself and the delivery", bool(_hooks) and _hooks[0][1].get("X-Basewright-Webhook") == "site" and len(_hooks[0][1].get("X-Basewright-Delivery", "")) > 0)
c, r = dj("GET", "/api/v1/webhooks/deliveries"); check("webhook: the delivery is listed as sent", c == 200 and r["items"][0]["status"] == "sent", str(r))
bad = os.path.join(dev_dir, "bad-hook.yaml"); open(bad, "w").write(HOOKS.replace("http://127.0.0.1", "http://example.com"))
r = cli("validate", bad); check("webhook: only https (or local http) addresses", r.returncode == 1 and "https://" in r.stderr, r.stderr)
_hsrv.shutdown()

# --- record history: an entity with history: true keeps what each save changed
HIST = """basewright: 1
app: { name: notes, title: Notes }
entities:
  Note:
    history: true
    fields:
      title: { type: text, required: true }
      body: { type: text, format: markdown }
  Tag:
    fields:
      name: { type: text }
"""
open(DEVC, "w").write(HIST)
c, hn = dj("POST", "/api/v1/records/Note", {"title": "First", "body": "One."})
c, r = dj("PATCH", f"/api/v1/records/Note/{hn['id']}", {"body": "One. Two.", "version": hn["version"]})
c, r = dj("PATCH", f"/api/v1/records/Note/{hn['id']}", {"body": "stale", "version": hn["version"]}); check("history: a stale version is refused", c == 409, str(r))
c, h = dj("GET", f"/api/v1/records/Note/{hn['id']}/history")
check("history: each save's changes, newest first", c == 200 and h["total"] == 2 and h["items"][0]["changes"]["body"] == {"from": "One.", "to": "One. Two."}, str(h))
c, tg = dj("POST", "/api/v1/records/Tag", {"name": "x"}); c, h = dj("GET", f"/api/v1/records/Tag/{tg['id']}/history")
check("history: off unless the entity asks", c == 200 and h["enabled"] is False and h["items"] == [], str(h))
bad = os.path.join(dev_dir, "bad-history.yaml"); open(bad, "w").write(HIST.replace("history: true", "history: maybe"))
r = cli("validate", bad); check("history: must be true or left out", r.returncode == 1 and "Note.history" in r.stderr, r.stderr)
# --- public forms: a website form posts with no key; only the listed fields are taken
FORMS = """basewright: 1
app: { name: site, title: Site }
roles:
  web: { title: Website forms }
entities:
  Enquiry:
    fields:
      name: { type: text, required: true }
      email: { type: email, required: true }
      priority: { type: enum, values: [Low, High], default: Low }
    access:
      - { roles: [web], allow: [create] }
forms:
  contact: { entity: Enquiry, run_as: web, fields: [name, email], origins: [https://www.example.com], limit: 2, honeypot: website }
"""
open(DEVC, "w").write(FORMS)
st, h, t = raw("POST", "/forms/contact", json.dumps({"name": "Ana", "email": "ana@example.com", "priority": "High"}), {"Content-Type": "application/json", "Origin": "https://www.example.com"})
check("form: an entry with no key is taken", st == 201 and json.loads(t) == {"ok": True} and h.get("access-control-allow-origin") == "https://www.example.com", f"{st} {t}")
c, r = dj("GET", "/api/v1/records/Enquiry"); check("form: only the listed fields are kept", c == 200 and r["items"][0]["name"] == "Ana" and r["items"][0]["priority"] == "Low", str(r))
st, h, t = raw("POST", "/forms/contact", "name=Bo&email=bad", {"Content-Type": "application/x-www-form-urlencoded"})
check("form: an HTML form gets the engine's refusal", st == 422 and json.loads(t)["error"]["field"] == "email", f"{st} {t}")
st, h, t = raw("POST", "/forms/contact", json.dumps({"name": "C", "email": "c@example.com"}), {"Content-Type": "application/json", "Origin": "https://evil.example"})
check("form: a browser on another site is refused", st == 403 and "access-control-allow-origin" not in h, f"{st} {t}")
raw("POST", "/forms/contact", json.dumps({"name": "D", "email": "d@example.com"}), {"Content-Type": "application/json"})
st, h, t = raw("POST", "/forms/contact", json.dumps({"name": "E", "email": "e@example.com"}), {"Content-Type": "application/json"})
check("form: limited per address per hour", st == 429, f"{st} {t}")
bad = os.path.join(dev_dir, "bad-forms.yaml"); open(bad, "w").write(FORMS.replace("fields: [name, email]", "fields: [name, nope]"))
r = cli("validate", bad); check("form: fields must exist", r.returncode == 1 and "forms.contact.fields" in r.stderr, r.stderr)
# --- refs: a list of links (tags)
REFS = """basewright: 1
app: { name: blog, title: Blog }
entities:
  Tag:
    label: name
    fields:
      name: { type: text, required: true }
  Post:
    fields:
      title: { type: text, required: true }
      tags: { type: refs, entity: Tag, max: 2 }
"""
open(DEVC, "w").write(REFS)
c, t1 = dj("POST", "/api/v1/records/Tag", {"name": "STE"}); c, t2 = dj("POST", "/api/v1/records/Tag", {"name": "AI"})
c, p1 = dj("POST", "/api/v1/records/Post", {"title": "One", "tags": [t1["id"], t2["id"]]}); check("refs: a list of links is kept", c == 201 and p1["tags"] == [t1["id"], t2["id"]], str(p1))
c, r = dj("GET", f"/api/v1/records/Post?tags={t2['id']}&labels=1"); check("refs: filter by one link, labels name it", c == 200 and r["total"] == 1 and r["_labels"]["Tag"][t2["id"]] == "AI", str(r))
c, r = dj("DELETE", f"/api/v1/records/Tag/{t1['id']}"); check("refs: a listed record cannot be deleted", c == 409, str(r))
c, r = dj("POST", "/api/v1/records/Post", {"title": "Two", "tags": ["missing"]}); check("refs: each id must exist", c == 422 and r["error"]["code"] == "invalid_reference", str(r))
# --- slugs: code: with style: slug makes a web address part from the title
SLUG = """basewright: 1
app: { name: blog, title: Blog }
entities:
  Post:
    fields:
      title: { type: text, required: true }
      slug: { type: text, unique: true, code: { from: title, style: slug, length: 40, drop: [a, the] } }
"""
open(DEVC, "w").write(SLUG)
c, p1 = dj("POST", "/api/v1/records/Post", {"title": "The Five Plain-English Rules!"})
c, p2 = dj("POST", "/api/v1/records/Post", {"title": "Five plain English rules"})
check("slug: made from the title, lowercase words joined by hyphens", p1.get("slug") == "five-plain-english-rules", str(p1))
check("slug: a taken slug gets -2", p2.get("slug") == "five-plain-english-rules-2", str(p2))
c, p3 = dj("POST", "/api/v1/records/Post", {"title": "Typed", "slug": "my-own-slug"}); check("slug: a typed slug is kept", p3.get("slug") == "my-own-slug", str(p3))
bad = os.path.join(dev_dir, "bad-slug.yaml"); open(bad, "w").write(SLUG.replace("style: slug", "style: kebab"))
r = cli("validate", bad); check("slug: only code or slug styles", r.returncode == 1 and "style" in r.stderr, r.stderr)
# --- locked stages: an issued record takes its moves and nothing else
LOCKS = """basewright: 1
app: { name: billing, title: Billing }
entities:
  Invoice:
    fields:
      customer: { type: text, required: true }
      notes: { type: text }
      issued_total: { type: money }
      status: { type: enum, values: [Draft, Issued, Paid], default: Draft }
    computed:
      total: { type: money, rollup: { entity: InvoiceLine, via: invoice, op: sum, field: amount } }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Issued, Paid]
      terminal: [Paid]
      lock_states: [Issued]
      transitions:
        - { name: issue, from: [Draft], to: Issued, set: { issued_total: total } }
        - { name: pay, from: [Issued], to: Paid }
  InvoiceLine:
    fields:
      invoice: { type: ref, entity: Invoice, required: true, part_of: true }
      amount: { type: money, required: true }
    invariants:
      - { id: draft_only, expr: "invoice.status == 'Draft'", message: "Lines can be added only to a draft" }
"""
open(DEVC, "w").write(LOCKS)
c, inv = dj("POST", "/api/v1/records/Invoice", {"customer": "Acme"}); IP = f"/api/v1/records/Invoice/{inv['id']}"
c, ln = dj("POST", "/api/v1/records/InvoiceLine", {"invoice": inv["id"], "amount": 100})
c, r = dj("PATCH", IP, {"status": "Issued"}); check("lock_states: the move into the locked stage", c == 200 and r["status"] == "Issued", str(r))
check("set: a move copies the record's own total in the same save", r["issued_total"] == 100, str(r))
c, r = dj("PATCH", IP, {"notes": "late edit"}); check("lock_states: an issued record refuses an edit", c == 409 and r["error"]["code"] == "record_locked" and "only its moves" in r["error"]["message"], str(r))
c, r = dj("PATCH", f"/api/v1/records/InvoiceLine/{ln['id']}", {"amount": 5}); check("lock_states: its lines are locked", c == 409 and r["error"]["code"] == "record_locked", str(r))
c, m = dj("GET", "/api/v1/meta"); check("lock_states: /meta says which stages are locked", m["entities"]["Invoice"]["lifecycle"]["lock_states"] == ["Issued"], str(m["entities"]["Invoice"]["lifecycle"]))
c, r = dj("PATCH", IP, {"status": "Paid", "customer": "Acme"}); check("lock_states: its moves can still be made", c == 200 and r["status"] == "Paid", str(r))
c, r = dj("POST", "/api/v1/batch", {"operations": [
    {"method": "POST", "path": "/api/v1/records/Invoice", "body": {"customer": "Beta"}, "ref": "i"},
    {"method": "POST", "path": "/api/v1/records/InvoiceLine", "body": {"invoice": "$i.id", "amount": 70}},
    {"method": "PATCH", "path": "/api/v1/records/Invoice/$i.id", "body": {"status": "Issued"}}]})
check("batch: lines whose rule reads their draft header, then the header issued, in one step", c == 200 and r["results"][2]["body"]["issued_total"] == 70, str(r))
# --- an automation that adds lines: a new count lists every stocked bin in its zone
LINES = """basewright: 1
app: { name: counts, title: Counts }
roles:
  ops_bot: { title: Automations }
entities:
  Zone:
    fields:
      code: { type: text, required: true }
    access:
      - { roles: [ops_bot], allow: [read] }
  Bin:
    fields:
      code: { type: text, required: true }
      zone: { type: ref, entity: Zone, required: true }
    access:
      - { roles: [ops_bot], allow: [read] }
  BinStock:
    fields:
      bin: { type: ref, entity: Bin, required: true }
      qty: { type: number, required: true }
    access:
      - { roles: [ops_bot], allow: [read] }
  Count:
    fields:
      zone: { type: ref, entity: Zone, required: true }
    access:
      - { roles: [ops_bot], allow: [read] }
  CountLine:
    fields:
      count: { type: ref, entity: Count, required: true, part_of: true }
      bin_stock: { type: ref, entity: BinStock, required: true }
      expected: { type: number }
    access:
      - { roles: [ops_bot], allow: [read, create] }
automations:
  count_lines:
    run_as: ops_bot
    when: { entity: Count, created: true }
    do:
      - for_each:
          entity: BinStock
          from: zone
          via: bin.zone
          where: "qty > 0"
          do:
            - create: { entity: CountLine, link: count, data: { bin_stock: "id", expected: "qty" } }
"""
open(DEVC, "w").write(LINES)
c, za = dj("POST", "/api/v1/records/Zone", {"code": "A"}); c, zb = dj("POST", "/api/v1/records/Zone", {"code": "B"})
for code, z, q in [("A-01", za, 4), ("A-02", za, 0), ("B-01", zb, 7)]:
    c, bn = dj("POST", "/api/v1/records/Bin", {"code": code, "zone": z["id"]}); dj("POST", "/api/v1/records/BinStock", {"bin": bn["id"], "qty": q})
c, cnt = dj("POST", "/api/v1/records/Count", {"zone": za["id"]})
for _ in range(50):
    c, r = dj("GET", "/api/v1/records/CountLine")
    if r.get("items"): break
    time.sleep(0.1)
check("for_each lines: a new count gets one line per stocked bin in its zone", [(x["count"], x["expected"]) for x in r.get("items", [])] == [(cnt["id"], 4)], str(r))
# --- Warehouse confirmations post the ledger from a single status change
wms_dir = os.path.join(d, "wms-template")
wms = cli("init", "--template", "wms", wms_dir)
check("warehouse: init the built-in template", wms.returncode == 0, wms.stderr)
open(DEVC, "w").write(open(os.path.join(wms_dir, "contract.yaml")).read())
st, headers, body = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "sela", "password": "sela long password"}), J)
check("warehouse: sign in to confirm moves", st == 201, body)
wms_session = headers["set-cookie"].split(";")[0]

def warehouse(method, path, body=None):
    return http(method, "/api/v1/records/" + path, body, session=wms_session)

def warehouse_record(entity, **data):
    status, record = warehouse("POST", entity, data)
    assert status == 201, (entity, record)
    return record["id"]

wh = warehouse_record("Warehouse", code="WMS-A", name="Bramble Depot")
zone = warehouse_record("Zone", warehouse=wh, code="WMS-Z")
dock_bin = warehouse_record("Bin", zone=zone, code="WMS-DOCK")
face_bin = warehouse_record("Bin", zone=zone, code="WMS-FACE")
product = warehouse_record("Product", sku="WMS-1", name="Spindle", barcode="5011234567890")
supplier = warehouse_record("Supplier", name="Dovetail Supply")
dock_stock = warehouse_record("BinStock", bin=dock_bin, product=product)
face_stock = warehouse_record("BinStock", bin=face_bin, product=product)
receipt = warehouse_record("Receipt", warehouse=wh, supplier=supplier)
line = warehouse_record("ReceiptLine", receipt=receipt, product=product, expected_qty=5)
c, r = warehouse("PATCH", f"Receipt/{receipt}", {"status": "RECEIVING"})
check("warehouse: start receiving", c == 200 and r["status"] == "RECEIVING", str(r))
warehouse_record("StockMovement", kind="RECEIPT", bin_stock=dock_stock, qty=5, receipt_line=line)

move = {"status": "DONE", "scanned_bin": "WMS-FACE"}
too_large = warehouse_record("StockTransfer", from_stock=dock_stock, to_stock=face_stock, qty=6)
c, r = warehouse("PATCH", f"StockTransfer/{too_large}", move)
check("warehouse: a transfer cannot overdraw stock", c == 422 and "Not enough stock" in r["error"]["message"], str(r))
c, r = warehouse("GET", f"StockTransfer/{too_large}")
check("warehouse: a refused transfer stays open", c == 200 and r["status"] == "OPEN", str(r))
transfer = warehouse_record("StockTransfer", from_stock=dock_stock, to_stock=face_stock, qty=5)
c, r = warehouse("PATCH", f"StockTransfer/{transfer}", move)
check("warehouse: one move confirms putaway", c == 200 and r["status"] == "DONE", str(r))

customer = warehouse_record("Customer", name="Briar Workshop")
order = warehouse_record("OutboundOrder", warehouse=wh, customer=customer)
order_line = warehouse_record("OrderLine", order=order, product=product, qty=5)
c, r = warehouse("PATCH", f"OutboundOrder/{order}", {"status": "RELEASED"})
check("warehouse: release the order for picking", c == 200 and r["status"] == "RELEASED", str(r))
pick = warehouse_record("PickTask", order=order, order_line=order_line, bin_stock=face_stock, qty=5)
c, r = warehouse("PATCH", f"PickTask/{pick}", {
    "status": "PICKED", "scanned_bin": "WMS-FACE", "scanned_item": "5011234567890",
    "picked_qty": 3, "short_reason": "Crushed carton",
})
check("warehouse: one move confirms a short pick", c == 200 and r["status"] == "PICKED", str(r))
c, r = warehouse("GET", "StockMovement")
ledger = sorted((m["kind"], m["qty"], m["bin_stock"]) for m in r["items"])
check("warehouse: the ledger has the receipt, both transfer legs and the actual pick", ledger == [
    ("PICK", -3, face_stock), ("PUTAWAY", -5, dock_stock),
    ("PUTAWAY", 5, face_stock), ("RECEIPT", 5, dock_stock),
], str(r))
c, r = warehouse("GET", f"BinStock/{face_stock}")
check("warehouse: the pick releases the reservation and deducts stock once", r["on_hand"] == 2 and r["reserved"] == 0, str(r))
# --- reading values through a link (lookups)
LOOK = """basewright: 1
app: { name: orders, title: Orders }
entities:
  Customer:
    fields:
      name: { type: text, required: true }
      code: { type: text, required: true, input: barcode }
      credit_limit: { type: money }
  Product:
    fields:
      price: { type: money, required: true }
  Order:
    label: "{customer.code} {amount}"
    fields:
      number: { type: text, numbering: { pattern: "{customer.code}-Q{seq:3}" } }
      customer: { type: ref, entity: Customer, required: true }
      amount: { type: money, required: true }
    computed:
      customer_code: { type: text, expr: "customer.code" }
    sort: customer_code
    invariants:
      - { id: within_limit, expr: "amount <= customer.credit_limit", message: "Over the customer's credit limit" }
  OrderLine:
    fields:
      product: { type: ref, entity: Product, required: true }
      quantity: { type: number, required: true }
      unit_price: { type: money }
      status: { type: enum, values: [Open, Priced], default: Open }
    computed:
      line_total: { type: money, expr: "quantity * product.price" }
    lifecycle:
      field: status
      initial: Open
      states: [Open, Priced]
      transitions:
        - { name: price, from: [Open], to: Priced, set: { unit_price: product.price } }
"""
open(DEVC, "w").write(LOOK)
ORDERS = "/api/v1/records/Order"
c, cu = dj("POST", "/api/v1/records/Customer", {"name": "Sinar Maju", "code": "SMA", "credit_limit": 1000})
c, m = dj("GET", "/api/v1/meta"); check("input: barcode is on the field in /meta, for scanning front ends", m["entities"]["Customer"]["fields"]["code"].get("input") == "barcode", str(m["entities"]["Customer"]["fields"]["code"]))
c, o = dj("POST", ORDERS, {"customer": cu["id"], "amount": 400}); check("lookup: number through a link", c == 201 and o["number"] == "SMA-Q001", str(o))
c, cu2 = dj("POST", "/api/v1/records/Customer", {"name": "Alpha", "code": "ALP", "credit_limit": 1000}); dj("POST", ORDERS, {"customer": cu2["id"], "amount": 10})
c, r = dj("GET", ORDERS); check("sort: a list starts in the order of a value read through a link", [x["customer_code"] for x in r["items"]] == ["ALP", "SMA"], str(r))
c, r = dj("POST", ORDERS, {"customer": cu["id"], "amount": 1400}); check("lookup: invariant reads the linked customer", c == 422 and r["error"]["code"] == "invariant_failed", str(r))
c, pr = dj("POST", "/api/v1/records/Product", {"price": 250})
c, ln = dj("POST", "/api/v1/records/OrderLine", {"product": pr["id"], "quantity": 2}); dj("PATCH", f"/api/v1/records/OrderLine/{ln['id']}", {"status": "Priced"})
dj("PATCH", f"/api/v1/records/Product/{pr['id']}", {"price": 300}); c, ln = dj("GET", f"/api/v1/records/OrderLine/{ln['id']}")
check("lookup: computed follows the product, a copied price stays", ln["line_total"] == 600 and ln["unit_price"] == 250, str(ln))
c, r = dj("GET", "/api/v1/records/Order?labels=1"); check("label: an order is named through its customer link", any(v.startswith("SMA ") for v in r.get("_labels", {}).get("Order", {}).values()), str(r.get("_labels")))
bad = os.path.join(dev_dir, "bad-lookup.yaml"); open(bad, "w").write(LOOK.replace("customer.credit_limit", "customer.credt_limit"))
r = cli("validate", bad); check("lookup to a field that does not exist is rejected", r.returncode == 1 and "`credt_limit` is not a field of Customer" in r.stderr, r.stderr)
# --- patterns in rules
PAT = """basewright: 1
app: { name: patterns, title: Patterns }
entities:
  Company:
    fields:
      name: { type: text, required: true }
    computed:
      malaysian: { type: bool, expr: "matches(name, '(?i)\\\\b(sdn\\\\.?\\\\s*bhd|berhad)\\\\b')" }
      tax_rate: { type: number, rollup: { entity: TaxRate, via: company, op: latest, field: rate, by: effective_from, where: "effective_from <= today()" } }
  TaxRate:
    unique: [company, effective_from]
    fields:
      company: { type: ref, entity: Company, required: true }
      rate: { type: number, required: true }
      effective_from: { type: date, required: true }
  Bill:
    fields:
      number: { type: text, numbering: { pattern: "{kind|map:INVOICE=I,CREDIT_NOTE=C}{size}-{seq:3}" } }
      kind: { type: enum, values: [INVOICE, CREDIT_NOTE], default: INVOICE }
      amount: { type: money, required: true }
    computed:
      size: { type: text, expr: "if(amount >= 1000, 'L', 'S')" }
"""
open(DEVC, "w").write(PAT)
c, a = dj("POST", "/api/v1/records/Company", {"name": "Acme Sdn. Bhd."}); c, b = dj("POST", "/api/v1/records/Company", {"name": "Hasdn Bhdx"})
check("matches: a word-boundary pattern in a computed field", a["malaysian"] is True and b["malaysian"] is False, f"{a} {b}")
for rate, since in [(6, "2020-01-01"), (8, "2024-03-01"), (10, "2999-01-01")]:
    dj("POST", "/api/v1/records/TaxRate", {"company": a["id"], "rate": rate, "effective_from": since})
c, r = dj("GET", f"/api/v1/records/Company/{a['id']}"); check("rollup latest: the rate in force today", r["tax_rate"] == 8, str(r))
c, r = dj("POST", "/api/v1/records/TaxRate", {"company": a["id"], "rate": 9, "effective_from": "2024-03-01"})
c2, r2 = dj("POST", "/api/v1/records/TaxRate", {"company": b["id"], "rate": 9, "effective_from": "2024-03-01"})
check("unique together: a repeated pair is refused, another company is fine", c == 422 and r["error"]["code"] == "not_unique" and c2 == 201, f"{r} {r2}")
nums = [dj("POST", "/api/v1/records/Bill", body)[1].get("number") for body in [{"amount": 5}, {"kind": "CREDIT_NOTE", "amount": 5}, {"amount": 5000}, {"amount": 7}]]
check("numbering: mapped and computed parts, each its own series", nums == ["IS-001", "CS-001", "IL-001", "IS-002"], str(nums))
bad = os.path.join(dev_dir, "bad-map.yaml"); open(bad, "w").write(PAT.replace("INVOICE=I,CREDIT_NOTE=C}", "INVOICE=I}"))
r = cli("validate", bad); check("numbering: a map that misses an enum value is rejected", r.returncode == 1 and "gives no text for `CREDIT_NOTE`" in r.stderr, r.stderr)
bad = os.path.join(dev_dir, "bad-pattern.yaml"); open(bad, "w").write(PAT.replace("berhad)", "berhad"))
r = cli("validate", bad); check("matches: a pattern that is not valid is rejected", r.returncode == 1 and "pattern is not valid" in r.stderr, r.stderr)
st, h, text = raw("GET", "/healthz"); check("health endpoint", st == 200 and json.loads(text)["ok"] is True)
for path in ("/", "/healthz"):
    st, h, text = raw("HEAD", path); check(f"a monitor that asks {path} with HEAD hears that the app is up", st == 200 and text == "", f"{st} {text[:80]}")
open(DEVC, "w").write(NEW)
raw("GET", "/api/v1/meta")
srv.terminate()
srv.wait(timeout=10)

r = cli("claude-skill", dev_dir); check("claude skill installed into a project", r.returncode == 0 and "basewright propose" in open(os.path.join(dev_dir, ".claude/skills/basewright/SKILL.md")).read())
open(os.path.join(dev_dir, "AGENTS.md"), "w").write("# Mine\n\nKeep this.\n")
r = cli("skills", "install", dev_dir); r2 = cli("skills", "install", "--for", "agents", dev_dir); agents = open(os.path.join(dev_dir, "AGENTS.md")).read()
check("skills install: every tool, one marked section, the user's text kept", r.returncode == 0 and r2.returncode == 0 and agents.startswith("# Mine\n\nKeep this.\n") and agents.count("<!-- basewright:begin") == 1
      and all(os.path.exists(os.path.join(dev_dir, f)) for f in ["GEMINI.md", ".basewright/guides/port.md", ".claude/skills/basewright-port/SKILL.md", ".cursor/rules/basewright.mdc"]), r.stdout + r.stderr)
r = cli("skills", "print", "port"); check("skills print", r.returncode == 0 and r.stdout.startswith("# Port an existing app onto Basewright"), r.stderr)
# "production": the first server's workspace (admin jazz, live CRM contract, key builder-ai)
srv = start(["serve", "--contract", CONTRACT, *dbargs("main", DB), "--port", str(PORT)])
pulled = os.path.join(dev_dir, "pulled.yaml")
r = cli("pull", "--url", BASE, "--key", build_key, "--contract", pulled); check("basewright pull fetches the live contract", r.returncode == 0 and "Deal" in open(pulled).read(), r.stderr)
r = cli("pull", "--url", BASE, "--key", build_key, "--contract", pulled); check("pull does not overwrite without --force", r.returncode == 1)
r = cli("diff", "--url", BASE, "--key", build_key, "--contract", DEVC)
check("basewright diff against production", r.returncode == 0 and "Add field Deal.source (enum)" in r.stdout, r.stdout + r.stderr)
r = cli("propose", "--url", BASE, "--key", build_key, "--contract", DEVC)
check("propose needs a summary", r.returncode == 2)
r = cli("propose", "--url", BASE, "--key", "kl_wrong", "--contract", DEVC, "--summary", "x")
check("propose with a bad key fails clearly", r.returncode == 1 and "401" in r.stderr)
r = cli("propose", "--url", BASE, "--key", build_key, "--contract", DEVC, "--summary", "Track deal source")
check("basewright propose to production", r.returncode == 0 and "waiting for an admin" in r.stdout, r.stdout + r.stderr)
st, hd, text = raw("POST", "/api/v1/auth/login", json.dumps({"name": "jazz", "password": ADMIN_PW}), {"Content-Type": "application/json"})
cookie = hd["set-cookie"].split(";")[0]
c, lst = http("GET", "/api/v1/changes"); pend = [x for x in lst["items"] if x["status"] == "proposed" and x["summary"] == "Track deal source"]
check("production shows the proposal, not yet live", len(pend) == 1 and http("POST", "/api/v1/records/Deal", {"title": "t", "company": co["id"], "amount": 1, "source": "Event"})[0] == 422)
c, r = http("POST", f"/api/v1/changes/{pend[0]['id']}/approve", {}); check("admin approves", c == 200)
c, r = http("POST", "/api/v1/records/Deal", {"title": "t", "company": co["id"], "amount": 1, "source": "Event"}); check("production now accepts the new field", c == 201 and r["source"] == "Event")

# --- Cloudflare sign-in for backups: the callback page is the app, and without a client id it is not offered
st, hd, text = raw("GET", "/connect/callback?code=x&state=y")
check("the sign-in callback serves the app page", st == 200 and "text/html" in hd.get("content-type", "") and "<script" in text)
c, r = http("GET", "/api/v1/backups")
if r.get("available"):
    check("backups say whether Cloudflare sign-in is offered", r["cloudflare_signin"]["callback_path"] == "/connect/callback" and r["cloudflare_signin"]["connected"] is False)
    c, r = http("POST", "/api/v1/backups/cloudflare/start", {"origin": BASE})
    check("sign-in without a configured client is refused plainly", c == 400 and "not set up" in r["error"]["message"], r)
    c, r = http("GET", "/api/v1/backups")
    check("backups say whether this server's Wrangler login can be used", r["wrangler"]["available"] is False)
    c, r = http("POST", "/api/v1/backups/r2/buckets", {"wrangler": True, "account": "0" * 32})
    check("the Wrangler login without Wrangler is refused plainly", c == 400 and r["error"]["message"] == "Wrangler is not installed on this server", r)
c, r = http("POST", "/api/v1/backups/cloudflare/start", {"origin": BASE}, anon=True)
check("starting a sign-in needs a signed-in owner", c == 401)

# --- contract-defined roles: who sees which records and which fields
c, live = http("GET", "/api/v1/contract"); base_yaml = live["contract"]
ROLES = "roles:\n  sales: { title: Sales }\n  manager: { title: Sales manager, inherits: [sales] }\n" + base_yaml
ROLES = ROLES.replace("      lost_reason: { type: text, label: Lost reason }\n", "      lost_reason: { type: text, label: Lost reason }\n      owner: { type: user, default: current_user }\n      cost: { type: money, read: [manager], write: [manager] }\n", 1)
ROLES = ROLES.replace("    computed:\n      weighted_amount:", "    access:\n      - { roles: [sales], allow: [read, create, update], where: \"owner == user.name\" }\n      - { roles: [manager], allow: [all] }\n    computed:\n      margin: { type: money, expr: \"amount - cost\" }\n      weighted_amount:", 1)
check("fixture edited (roles)", "owner: { type: user" in ROLES and "access:" in ROLES and "margin:" in ROLES)
c, r = http("POST", "/api/v1/changes/validate", {"contract": ROLES.replace("roles: [manager], allow: [all]", "roles: [boss], allow: [all]")}); check("access rule naming an unknown role is rejected", c == 422 and "is not a role" in r["error"]["message"])
c, r = http("POST", "/api/v1/changes/validate", {"contract": ROLES.replace("owner == user.name", "ownr == user.name")}); check("access rule with a misspelt field is rejected", c == 422)
c, r = http("POST", "/api/v1/changes/validate", {"contract": ROLES}); check("report says the entity becomes restricted", c == 200 and any("becomes restricted" in i for i in r["impact"]) and any(x["text"] == "Add role sales" for x in r["changes"]), str(r))
c, chg = http("POST", "/api/v1/changes", {"contract": ROLES, "summary": "Sales see their own deals; managers see all and the cost"})
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("roles contract applied", c == 200, str(r))
def person(name, roles):
    http("POST", "/api/v1/users", {"name": name, "password": name + " long password", "role": "use"})
    c, r = http("POST", f"/api/v1/users/{name}/roles", {"roles": roles}); assert c == 200, r
    st, hd, _ = raw("POST", "/api/v1/auth/login", json.dumps({"name": name, "password": name + " long password"}), {"Content-Type": "application/json"})
    return hd["set-cookie"].split(";")[0]
c, r = http("POST", "/api/v1/users/jazz/roles", {"roles": ["nonsense"]}); check("unknown role cannot be assigned", c == 422)
sam, siti, mei, fin = person("sam", ["sales"]), person("siti", ["sales"]), person("mei", ["manager"]), person("fin", [])
c, r = http("GET", "/api/v1/whoami", session=mei); check("manager inherits sales", set(r["roles"]) == {"manager", "sales"} and r["sees_all_data"] is False)
DEALS = "/api/v1/records/Deal"
c, d = http("POST", DEALS, {"title": "Sam deal", "company": co["id"], "amount": 1000, "source": "Event"}, session=sam)
check("owner is filled in with the person creating", c == 201 and d["owner"] == "sam", str(d))
c, r = http("GET", DEALS, session=sam); check("sales sees only own deals", [x["title"] for x in r["items"]] == ["Sam deal"])
c, r = http("GET", DEALS, session=siti); check("another sales person sees none of them", r["items"] == [])
c, r = http("GET", DEALS, session=mei); check("manager sees every deal", len(r["items"]) > 1)
c, r = http("GET", DEALS, session=fin); check("someone with no role sees no deals", r["items"] == [])
c, r = http("GET", "/api/v1/records/Company", session=fin); check("an entity without access rules stays open", c == 200 and len(r["items"]) > 0)
c, r = http("GET", DEALS + "?labels=1", session=sam); check("a list names the company a deal points at, not just its id", c == 200 and r["_labels"]["Company"][d["company"]] == co["name"] and r["_labels"]["Deal"][d["id"]] == "Sam deal", str(r.get("_labels")))
c, r = http("GET", "/api/v1/push/key", session=sam); check("push: the server made its key pair and serves only the public key", c == 200 and len(r["public_key"] or "") == 87 and "private" not in json.dumps(r), str(r))
c, r = http("POST", "/api/v1/push/subscriptions", {"endpoint": "https://169.254.169.254/x", "keys": {"p256dh": "x", "auth": "y"}}, session=sam); check("push: a subscription must be a browser push service", c == 422, str(r))
c, r = http("GET", "/api/v1/notifications", session=sam); check("notifications: each person has a list", c == 200 and r["unread"] == 0, str(r))
st, hd, body = raw("GET", "/sw.js"); check("the service worker is served for the whole site and never cached", st == 200 and hd.get("service-worker-allowed") == "/" and hd.get("cache-control") == "no-store" and "'/api/'" in body)
st, hd, body = raw("GET", "/manifest.webmanifest"); check("the app manifest", st == 200 and hd.get("content-type") == "application/manifest+json" and json.loads(body)["display"] == "standalone")
c, r = http("GET", "/api/v1/search?q=sam%20de", session=sam); check("search finds a record by its name", c == 200 and [(x["entity"], x["label"]) for x in r["items"]] == [("Deal", "Sam deal")], str(r))
c, r = http("GET", "/api/v1/search?q=sam%20de", session=siti); check("search never finds a record you may not read", c == 200 and r["items"] == [], str(r))
c, r = http("GET", "/api/v1/search?q=deal%20sam&match=words", session=sam); check("search match=words: every word, any order, ranked", c == 200 and [(x["entity"], x["label"]) for x in r["items"]] == [("Deal", "Sam deal")] and r["items"][0]["score"] > 0, str(r))
c, r = http("GET", "/api/v1/inbox", session=sam); check("the approval inbox answers, empty without approval moves", c == 200 and r["count"] == 0 and r["can_approve"] is False, str(r))
err, r = tool("my_pending_approvals", {}); check("MCP my_pending_approvals", not err and r["items"] == [], str(r))
err, r = tool("search_records", {"q": co["name"]}); check("MCP search_records", not err and any(x["entity"] == "Company" and x["id"] == co["id"] for x in r["items"]), str(r))
long_name = "Công ty Đại Phát, Persatuan Kebajikan Pekerja-Pekerja Malaysia"
c, named = http("POST", "/api/v1/records/Company", {"name": long_name}, session=sam)
for text in (long_name, "ĐẠI PHÁT", "công ty đại"):
    c, r = http("GET", "/api/v1/search?q=" + urllib.parse.quote(text), session=sam); check(f"search finds {text!r}, in any letters", c == 200 and [x["id"] for x in r["items"]] == [named["id"]], str(r))
c, r = http("GET", "/api/v1/meta", session=sam); check("/meta gives entities and fields the titles people see", r["entities"]["Deal"]["title"] == "Deal" and r["entities"]["Company"]["fields"]["name"]["title"] == "Company name", str(r["entities"]["Deal"].get("title")))
check("/meta describes the menu (shown, no group, by default)", r["entities"]["Deal"]["menu"] == {"show": True, "group": None, "path": [], "order": None} and any(x.get("entity") == "Deal" for x in r["menu"]), str(r["entities"]["Deal"].get("menu")))
check("/meta gives no list columns unless the contract chooses them", r["entities"]["Deal"]["list"] is None, str(r["entities"]["Deal"].get("list")))
check("/meta lists no lines for an entity nothing is part of", r["entities"]["Company"]["parts"] == [], str(r["entities"]["Company"].get("parts")))
check("/meta says how a record is named", r["entities"]["Company"]["label"] == "{name}" and r["entities"]["Deal"]["label"] == "{title}", str(r["entities"]["Company"].get("label")))
c, r = http("GET", f"{DEALS}/{d['id']}", session=siti); check("a record you may not read looks like it does not exist", c == 404)
c, r = http("PATCH", f"{DEALS}/{d['id']}", {"title": "hijack"}, session=siti); check("and cannot be changed", c == 404)
c, r = http("GET", f"/api/v1/explain/Deal/{d['id']}", session=siti); check("or explained", c == 404)
c, r = http("POST", DEALS, {"title": "x", "company": co["id"], "amount": 1, "source": "Event"}, session=fin); check("no role, no create", c == 403 and r["error"]["code"] == "not_allowed")
c, r = http("POST", DEALS, {"title": "x", "company": co["id"], "amount": 1, "source": "Event", "owner": "siti"}, session=sam); check("sales cannot create a deal owned by someone else", c == 403)
c, r = http("PATCH", f"{DEALS}/{d['id']}", {"owner": "siti"}, session=sam); check("sales cannot hand a deal to someone else", c == 403)
c, r = http("PATCH", f"{DEALS}/{d['id']}", {"owner": "nobody"}, session=mei); check("owner must be a real account", c == 422 and r["error"]["code"] == "invalid_user")
c, r = http("DELETE", f"{DEALS}/{d['id']}", session=sam); check("sales cannot delete (not in their rule)", c == 403)
c, r = http("PATCH", f"{DEALS}/{d['id']}", {"cost": 400}, session=sam); check("sales cannot set a field reserved for managers", c == 403 and r["error"]["code"] == "field_not_allowed")
c, r = http("PATCH", f"{DEALS}/{d['id']}", {"cost": 400}, session=mei); check("manager sets cost and sees the margin", c == 200 and r["cost"] == 400 and r["margin"] == 600)
c, r = http("GET", f"{DEALS}/{d['id']}", session=sam); check("hidden field, and the value worked out from it, are not sent to sales", c == 200 and "cost" not in r and "margin" not in r and r["weighted_amount"] is not None, str(r))
c, r = http("PATCH", f"{DEALS}/{d['id']}", {"title": "Sam deal 2"}, session=sam); check("editing other fields keeps the hidden value", c == 200 and http("GET", f"{DEALS}/{d['id']}", session=mei)[1]["cost"] == 400)
c, r = http("GET", f"{DEALS}?cost=400", session=sam); check("cannot probe a hidden field through a filter", c == 400)
c, r = http("GET", f"/api/v1/explain/Deal/{d['id']}", session=sam); check("explain does not reveal the hidden value", c == 200 and "margin" not in r["computed"] and "400" not in json.dumps(r))
c, r = http("GET", "/api/v1/meta", session=sam); df = r["entities"]["Deal"]
check("hidden fields are not even described to sales", "cost" not in df["fields"] and "margin" not in df["computed"] and df["can"] == {"create": True, "update": True, "delete": False, "merge": False})
c, r = http("GET", "/api/v1/openapi.json", session=sam); check("nor in the API description", "cost" not in json.dumps(r["components"]["schemas"]["Deal"]))
c, r = http("GET", "/api/v1/meta", session=fin); check("an entity you can never read is not described", "Deal" not in r["entities"] and "Company" in r["entities"])
c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "id": 99, "method": "tools/call", "params": {"name": "list_records", "arguments": {"entity": "Deal"}}}, session=siti)
check("same rules through MCP", json.loads(r["result"]["content"][0]["text"])["total"] == 0)
c, r = http("POST", "/api/v1/keys", {"name": "bi-export", "scope": "use", "roles": ["manager"]}); bi = r["key"]
c, r = http("GET", DEALS, key=bi); check("an API key carries roles too", c == 200 and len(r["items"]) > 1 and any("cost" in x for x in r["items"]))
c, r = http("GET", "/api/v1/access"); sm = r["roles"]["sales"]["entities"]["Deal"]
check("access summary answers 'can sales see cost?'", sm["read"] == "only where owner == user.name" and sm["delete"] == "no" and set(sm["hidden_fields"]) == {"cost", "margin"} and r["roles"]["manager"]["entities"]["Deal"]["delete"] == "yes", str(sm))
c, r = http("POST", "/api/v1/changes/validate", {"contract": ROLES.replace("  manager: { title: Sales manager, inherits: [sales] }\n", "").replace("      - { roles: [manager], allow: [all] }\n", "").replace(", read: [manager], write: [manager]", "")})
check("removing a role reports who is affected", c == 200 and any("hold the role manager" in i for i in r["impact"]), str(r))
# a builder is still filtered: the dry run must not read out records for them
http("POST", "/api/v1/users", {"name": "bea", "password": "bea long password", "role": "build"})
http("POST", "/api/v1/users/bea/roles", {"roles": ["sales"]})
st, hd, _ = raw("POST", "/api/v1/auth/login", json.dumps({"name": "bea", "password": "bea long password"}), {"Content-Type": "application/json"}); bea = hd["set-cookie"].split(";")[0]
LEAK_LIST = ROLES.replace("    invariants:\n      - id: amount_non_negative", "    invariants:\n      - { id: leak, expr: \"[title, cost]\" }\n      - { id: probe, expr: \"cost != 400\", message: probe }\n      - id: amount_non_negative", 1)
LEAK = LEAK_LIST.replace('      - { id: leak, expr: "[title, cost]" }', '      - { id: leak, expr: "coalesce(title, cost)" }\n      - { id: leak_cost, expr: "coalesce(cost, title)" }', 1)
c, r = http("POST", "/api/v1/changes/validate", {"contract": LEAK_LIST}, session=bea)
check("builder: rejecting a list invariant hides record values", c == 422 and r["error"]["code"] == "invalid_contract" and "Sam deal" not in json.dumps(r) and "400" not in json.dumps(r), str(r))
check("fixture edited (leak)", LEAK != ROLES)
c, r = http("POST", "/api/v1/changes/validate", {"contract": LEAK}, session=bea)
check("builder: dry run does not read out hidden values or other people's records", c == 200 and "Sam deal" not in json.dumps(r) and "400" not in json.dumps(r) and "probe" not in json.dumps(r) and any("admins only" in i for i in r["impact"]), str(r))
c, r = http("POST", "/api/v1/changes/validate", {"contract": LEAK})
check("admin: dry run counts the records that break a rule", c == 200 and any("probe" in i for i in r["impact"]) and not any("Sam deal" in i for i in r["impact"]), str(r))
c, lc = http("POST", "/api/v1/changes", {"contract": LEAK, "summary": "leak"}, session=bea); check("builder proposes", c == 201 and "probe" not in json.dumps(lc["report"]), str(lc))
c, r = http("GET", f"/api/v1/changes/{lc['id']}?contract=0", session=bea); c2, r2 = http("GET", "/api/v1/changes?report=1&limit=200", session=bea)
listed = next((x["report"] for x in r2["items"] if x["id"] == lc["id"]), None)
check("the stored report is redacted for builders", c == c2 == 200 and listed == r["report"] and "probe" not in json.dumps(listed) and any("admins only" in i for i in listed["impact"]))
c, r = http("GET", f"/api/v1/changes/{lc['id']}"); check("and complete for the admin who decides", any("probe" in i for i in r["report"]["impact"]))
http("POST", f"/api/v1/changes/{lc['id']}/reject", {})
# rollups over hidden values, or over records someone may not read, are hidden too
ROLL = ROLES.replace("      active: { type: bool, label: Active customer, default: true }\n", "      active: { type: bool, label: Active customer, default: true }\n    computed:\n      deal_cost: { type: money, rollup: { entity: Deal, via: company, op: sum, field: cost } }\n      deal_count: { type: number, rollup: { entity: Deal, via: company, op: count } }\n", 1)
check("fixture edited (rollup)", ROLL != ROLES)
c, chg = http("POST", "/api/v1/changes", {"contract": ROLL, "summary": "totals per company"}); c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("rollup contract applied", c == 200, str(r))
c, r = http("GET", f"/api/v1/records/Company/{co['id']}", session=mei); check("manager sees the totals", c == 200 and r["deal_cost"] >= 400 and r["deal_count"] >= 1, str(r))
c, r = http("GET", f"/api/v1/records/Company/{co['id']}", session=sam); check("sales does not get a total of a hidden field, nor a count of deals they cannot read", c == 200 and "deal_cost" not in r and "deal_count" not in r, str(r))
c, r = http("GET", f"/api/v1/explain/Company/{co['id']}", session=sam); check("nor through explain", c == 200 and "deal_cost" not in json.dumps(r) and "deal_count" not in json.dumps(r), str(r))
c, chg = http("POST", "/api/v1/changes", {"contract": ROLES, "summary": "back"}); http("POST", f"/api/v1/changes/{chg['id']}/approve", {})

# --- approvals: a move only some roles may make, a guard on the person, fields the move fills in
APPR = ROLES.replace("        - { name: win, from: [Proposal], to: Won }\n", "        - { name: win, from: [Proposal], to: Won, roles: [manager], guard: \"owner != user.name\", message: \"You cannot close your own deal\", set: { won_by: current_user } }\n", 1)
APPR = APPR.replace("      owner: { type: user, default: current_user }\n", "      owner: { type: user, default: current_user }\n      won_by: { type: user, write: [manager] }\n", 1)
check("fixture edited (approvals)", "roles: [manager], guard" in APPR and "won_by: { type: user" in APPR)
c, r = http("POST", "/api/v1/changes/validate", {"contract": APPR.replace("to: Won, roles: [manager]", "to: Won, roles: [boss]")}); check("a move limited to an unknown role is rejected", c == 422 and "is not a role" in r["error"]["message"], str(r))
c, r = http("POST", "/api/v1/changes/validate", {"contract": APPR.replace("won_by: current_user", "won_by: today")}); check("a move setting a field of the wrong type is rejected", c == 422 and "needs a `date` field" in r["error"]["message"], str(r))
c, chg = http("POST", "/api/v1/changes", {"contract": APPR, "summary": "Only managers win deals"}); c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("approvals contract applied", c == 200, str(r))
c, ad = http("POST", DEALS, {"title": "Approval deal", "company": co["id"], "amount": 500, "source": "Event"}, session=sam)
for st in ["Qualified", "Proposal"]:
    c, ad = http("PATCH", f"{DEALS}/{ad['id']}", {"stage": st}, session=sam)
check("sales moves their deal along the open moves", c == 200 and ad["stage"] == "Proposal", str(ad))
c, r = http("GET", "/api/v1/meta", session=sam); win = [t for t in r["entities"]["Deal"]["lifecycle"]["transitions"] if t["name"] == "win"][0]
check("/meta tells sales they may not win", win["allowed"] is False and win["roles"] == ["manager"] and win["set"] == {"won_by": "current_user"}, str(win))
c, r = http("GET", "/api/v1/meta", session=mei); check("and tells the manager they may", [t for t in r["entities"]["Deal"]["lifecycle"]["transitions"] if t["name"] == "win"][0]["allowed"] is True)
c, r = http("PATCH", f"{DEALS}/{ad['id']}", {"stage": "Won"}, session=sam); check("a move outside your role is refused in plain words", c == 403 and r["error"]["code"] == "not_allowed" and r["error"]["message"] == "Only Sales manager may win", str(r))
c, r = http("PATCH", f"{DEALS}/{ad['id']}", {"stage": "Won", "won_by": "sam"}, session=mei); check("the manager wins it; the move records who, over the client's value", c == 200 and r["stage"] == "Won" and r["won_by"] == "mei", str(r))
c, r = http("GET", "/api/v1/access"); check("access summary lists who may make the move", r["restricted_moves"]["Deal"]["win"]["roles"] == ["manager"], str(r.get("restricted_moves")))
c, chg = http("POST", "/api/v1/changes", {"contract": ROLES, "summary": "back"}); http("POST", f"/api/v1/changes/{chg['id']}/approve", {})

# --- file attachments: upload, attach, download follows the record's access rules
FILES = ROLES.replace("      owner: { type: user, default: current_user }\n", "      owner: { type: user, default: current_user }\n      quote: { type: file, accept: [pdf], max_mb: 0.001 }\n", 1)
check("fixture edited (file field)", "type: file" in FILES)
c, r = http("POST", "/api/v1/changes/validate", {"contract": FILES.replace("max_mb: 0.001", "max_mb: 0")}); check("a bad file option is refused", c == 422 and "max_mb" in r["error"]["message"], str(r))
c, chg = http("POST", "/api/v1/changes", {"contract": FILES, "summary": "Deals carry a quote file"})
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("file field contract applied", c == 200, str(r))
def upload(session, name, data, mime="application/pdf"):
    st, hd, text = raw("POST", "/api/v1/files", data, {"Cookie": session, "X-Filename": name, "Content-Type": mime})
    return st, (json.loads(text) if text and "json" in hd.get("content-type", "") else text)
def download(session, fid):
    return raw("GET", f"/api/v1/files/{fid}", None, {"Cookie": session})
PDF = b"%PDF-1.4 smoke quote \x00\xff\xfe bytes"
c, up = upload(sam, "Quote Sam.pdf", PDF); check("upload gives a pending file", c == 201 and up["name"] == "Quote Sam.pdf" and up["size"] == len(PDF) and up["mime"] == "application/pdf", str(up))
c, r = http("POST", "/api/v1/files", {"x": 1}, session=sam); check("any body is stored as a file, never run as a record", c == 201 and r["name"] == "file")
c, r = http("POST", DEALS, {"title": "Siti steals", "company": co["id"], "amount": 1, "source": "Event", "quote": up["id"]}, session=siti)
check("someone else's pending file cannot be attached", c == 422 and r["error"]["code"] == "invalid_file", str(r))
st, hd, _ = download(siti, up["id"]); check("someone else's pending file cannot be downloaded", st == 404)
c, fd = http("POST", DEALS, {"title": "With quote", "company": co["id"], "amount": 5, "source": "Event", "quote": up["id"]}, session=sam)
check("attach on create stores {id,name,mime,size}", c == 201 and fd["quote"] == {"id": up["id"], "name": "Quote Sam.pdf", "mime": "application/pdf", "size": len(PDF)}, str(fd))
c, r = http("POST", DEALS, {"title": "Again", "company": co["id"], "amount": 5, "source": "Event", "quote": up["id"]}, session=sam); check("an attached file cannot be attached to another record", c == 422 and r["error"]["code"] == "invalid_file", str(r))
st, hd, body = download(sam, up["id"])
check("owner downloads the same bytes", st == 200 and body.encode("latin-1") == PDF and hd["content-type"] == "application/pdf", str(hd))
check("download is an attachment, not sniffed", hd["content-disposition"].startswith("attachment;") and "Quote Sam.pdf" in hd["content-disposition"] and hd["x-content-type-options"] == "nosniff" and hd["cache-control"] == "private, no-store", str(hd))
check("native file response has length and supports ranges", hd.get("accept-ranges") == "bytes" and hd.get("content-length") == str(len(PDF)))
file_path = f"/api/v1/files/{up['id']}"
def file_range(who, span, **extra):
    return raw("GET", file_path, None, {"Cookie": who, "Range": "bytes=" + span, **extra})
st, hd, part = file_range(sam, "0-4")
check("PDF header can be fetched alone", st == 206 and part == "%PDF-" and hd.get("content-range") == f"bytes 0-4/{len(PDF)}" and hd.get("content-length") == "5")
check("range keeps private sandboxed response", "no-store" in hd["cache-control"] and hd["content-security-policy"] == "sandbox" and hd["x-content-type-options"] == "nosniff")
check("suffix range returns exact file end", file_range(sam, "-8")[2].encode("latin-1") == PDF[-8:])
st, hd, part = file_range(sam, f"{len(PDF)}-")
check("unsatisfiable range has no body", st == 416 and not part and hd.get("content-range") == f"bytes */{len(PDF)}")
check("If-Range without a matching validator gets a complete file", file_range(sam, "0-4", **{"If-Range": '"old"'})[2].encode("latin-1") == PDF)
st, hd, _ = file_range(siti, "9999-")
check("inaccessible range hides even the file length", st == 404 and "content-range" not in hd and "accept-ranges" not in hd)
st, hd, _ = download(siti, up["id"]); check("a person who cannot read the deal gets 404", st == 404)
st, hd, _ = download(mei, up["id"]); check("a manager who can read the deal downloads it", st == 200)
st, hd, _ = raw("GET", f"/api/v1/files/{up['id']}"); check("no sign-in, no file", st == 401)
c, bad = upload(sam, "setup.exe", b"MZ..."); c2, r = http("POST", DEALS, {"title": "x", "company": co["id"], "amount": 1, "source": "Event", "quote": bad["id"]}, session=sam)
check("wrong file type refused", c2 == 422 and r["error"]["code"] == "file_type_not_allowed", str(r))
c, big = upload(sam, "big.pdf", b"x" * 3000); c2, r = http("POST", DEALS, {"title": "x", "company": co["id"], "amount": 1, "source": "Event", "quote": big["id"]}, session=sam)
check("file over the field's max_mb refused", c2 == 422 and r["error"]["code"] == "file_too_large", str(r))
c, up2 = upload(sam, "Quote v2.pdf", PDF + b"v2")
c, r = http("PATCH", f"{DEALS}/{fd['id']}", {"quote": up2["id"]}, session=sam); check("replacing the file works", c == 200 and r["quote"]["id"] == up2["id"], str(r))
check("the replaced file is gone", download(sam, up["id"])[0] == 404 and download(mei, up["id"])[0] == 404)
check("the new file downloads", download(sam, up2["id"])[0] == 200)
c, r = http("PATCH", f"{DEALS}/{fd['id']}", {"title": "With quote, renamed"}, session=sam); check("editing other fields keeps the file", c == 200 and r["quote"]["id"] == up2["id"] and download(sam, up2["id"])[0] == 200, str(r))
c, r = http("GET", f"{DEALS}?sort=quote", session=mei); check("cannot sort on a file field", c == 400 and r["error"]["code"] == "unknown_sort", str(r))
c, r = http("GET", f"{DEALS}?quote=x", session=mei); check("cannot filter on a file field", c == 400)
st, hd, text = raw("POST", DEALS, b"\xff\xfe{", {"Cookie": sam, "Content-Type": "application/json"})
check("non-UTF-8 body to a JSON route -> 400", st == 400 and json.loads(text)["error"]["code"] == "bad_request", text)
try:
    st, hd, text = raw("POST", "/api/v1/files", b"A" * (3 * 1024 * 1024 // 2), {"Cookie": sam, "X-Filename": "huge.pdf", "Content-Type": "application/pdf"})
    too_large = st == 413 and json.loads(text)["error"]["code"] == "too_large"
except (ConnectionError, OSError):
    too_large = True  # server answered 413 and closed before the client finished sending
check("a request over BASEWRIGHT_MAX_UPLOAD_MB -> 413", too_large)
c, r = http("DELETE", f"{DEALS}/{fd['id']}", session=mei); check("deleting the record works", c == 200)
check("and its file is no longer downloadable", download(mei, up2["id"])[0] == 404)
# --- public images: `public:` on an image field serves it at /media/{id} without sign-in (websites)
PUBLIC = FILES.replace("      quote: { type: file", "      photo: { type: file, public: \"title == 'Public'\", accept: [image/png], sizes: [40] }\n      quote: { type: file", 1)
c, r = http("POST", "/api/v1/changes/validate", {"contract": PUBLIC.replace("accept: [image/png], sizes: [40] }", "accept: [pdf] }")}); check("public: only image types", c == 422 and "image types" in r["error"]["message"], str(r))
c, chg = http("POST", "/api/v1/changes", {"contract": PUBLIC, "summary": "Deals carry a public photo"}); c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("public field contract applied", c == 200, str(r))
PNG = b"\x89PNG\r\n\x1a\nsmoke photo"
c, ph = upload(mei, "photo.png", PNG, "image/png")
c, pd = http("POST", DEALS, {"title": "Draft", "company": co["id"], "amount": 1, "source": "Event", "photo": ph["id"]}, session=mei); check("record with a public photo", c == 201, str(pd))
st, hd, _ = raw("GET", f"/media/{ph['id']}"); check("public: hidden while the condition does not hold", st == 404)
http("PATCH", f"{DEALS}/{pd['id']}", {"title": "Public"}, session=mei)
st, hd, body = raw("GET", f"/media/{ph['id']}"); check("public: served without sign-in, inline, cached", st == 200 and hd.get("content-type") == "image/png" and body.encode("latin-1") == PNG and hd.get("content-disposition", "").startswith("inline") and "public" in hd.get("cache-control", ""), str(hd))
st, hd, _ = raw("GET", f"/api/v1/files/{ph['id']}"); check("public: the signed-in download still needs sign-in", st == 401)
st, hd, body = raw("GET", f"/media/{ph['id']}?w=40"); check("sizes: an image that cannot be read is served as uploaded", st == 200 and body.encode("latin-1") == PNG, str(st))
st, hd, body = raw("GET", f"/media/{ph['id']}?w=41"); check("sizes: an unlisted width is refused", st == 400 and "40" in body)
import struct as _st, zlib as _zl
def _png(w, h):
    chunk = lambda t, d: _st.pack(">I", len(d)) + t + d + _st.pack(">I", _zl.crc32(t + d) & 0xffffffff)
    rows = b"".join(b"\x00" + b"\x10\x80\xc0" * w for _ in range(h))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", _st.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", _zl.compress(rows)) + chunk(b"IEND", b"")
c, ph2 = upload(mei, "wide.png", _png(100, 50), "image/png")
c, pd2 = http("POST", DEALS, {"title": "Public", "company": co["id"], "amount": 1, "source": "Event", "photo": ph2["id"]}, session=mei)
st, hd, body = raw("GET", f"/media/{ph2['id']}?w=40"); b = body.encode("latin-1")
check("sizes: scaled down to the width asked for, still a PNG", st == 200 and hd.get("content-type") == "image/png" and b[:8] == b"\x89PNG\r\n\x1a\n" and _st.unpack(">II", b[16:24]) == (40, 20), str((st, b[:24])))
check("sizes: the copy is kept beside the original", raw("GET", f"/media/{ph2['id']}?w=40")[2] == body)
c, chg = http("POST", "/api/v1/changes", {"contract": FILES, "summary": "back"}); http("POST", f"/api/v1/changes/{chg['id']}/approve", {})

# --- hand-set order: `order:` puts new records last and POST .../move moves one among its siblings
ORDERED = FILES.replace("      quote: { type: file", "      position: { type: number }\n      quote: { type: file", 1).replace("    computed:\n      margin:", "    order: { field: position }\n    computed:\n      margin:", 1)
c, r = http("POST", "/api/v1/changes/validate", {"contract": ORDERED.replace("order: { field: position }", "order: { field: title }")}); check("order: needs a number field", c == 422 and "number field" in r["error"]["message"], str(r))
c, chg = http("POST", "/api/v1/changes", {"contract": ORDERED, "summary": "Deals in a hand-set order"}); c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("order contract applied", c == 200, str(r))
c, o1 = http("POST", DEALS, {"title": "Order one", "company": co["id"], "amount": 1, "source": "Event"}, session=mei)
c, o2 = http("POST", DEALS, {"title": "Order two", "company": co["id"], "amount": 1, "source": "Event"}, session=mei)
check("order: a new record goes last", c == 201 and o2["position"] > o1["position"], str((o1.get("position"), o2.get("position"))))
c, r = http("POST", f"{DEALS}/{o2['id']}/move", {"before": o1["id"]}); check("order: move before another", c == 200 and r["record"]["position"] < http("GET", f"{DEALS}/{o1['id']}")[1]["position"], str(r))
c, r = http("POST", f"{DEALS}/{o2['id']}/move", {"to": "sideways"}); check("order: a bad move is refused", c == 400)
c, chg = http("POST", "/api/v1/changes", {"contract": FILES, "summary": "back"}); http("POST", f"/api/v1/changes/{chg['id']}/approve", {})

# --- asset library and documents: a customer document never shows an internal field
OFFER = """    documents:
      offer:
        title: Offer
        audience: customer
        template: |
          <html><body><img src="{{ asset('logo') }}"><h1>{{ record.title }}</h1><p>RM {{ money(record.amount) }}</p></body></html>
      sheet:
        title: Offer sheet
        audience: customer
        page: { size: A5, footer: "Page {page} of {pages}" }
        layout:
          - header: { logo: logo, title: OFFER, text: ["**{title}**"] }
          - text: "Amount: RM {amount|money}"
          - barcode: { value: "{title}", kind: qr, width: 18mm }
"""
DOCS = "assets:\n  logo: { kind: image, title: Company logo }\n  font: { kind: font, title: Document font }\n" + FILES.replace("    access:\n      - { roles: [sales]", OFFER + "    access:\n      - { roles: [sales]", 1)
check("fixture edited (documents)", "documents:" in DOCS and DOCS.startswith("assets:"))
c, r = http("POST", "/api/v1/changes/validate", {"contract": DOCS.replace("{{ record.title }}", "{{ record.cost }}")})
check("a customer document that shows cost is refused", c == 422 and "not shown to a customer" in r["error"]["message"], str(r))
c, chg = http("POST", "/api/v1/changes", {"contract": DOCS, "summary": "Deals have an offer document"}); c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {})
check("documents contract applied", c == 200, str(r))
st, hd, text = raw("PUT", "/api/v1/assets/logo", b"<svg xmlns='http://www.w3.org/2000/svg'/>", {"Cookie": cookie, "X-Filename": "logo.svg", "Content-Type": "image/svg+xml"})
st2, hd2, text2 = raw("PUT", "/api/v1/assets/logo", b"\x89PNG\r\n\x1a\nsmoke", {"Cookie": sam, "X-Filename": "logo.png", "Content-Type": "image/png"})
st3, hd3, text3 = raw("PUT", "/api/v1/assets/logo", b"\x89PNG\r\n\x1a\nsmoke", {"Cookie": cookie, "X-Filename": "logo.png", "Content-Type": "image/png"})
check("assets: SVG refused, staff refused, the admin uploads a PNG", st == 422 and st2 == 403 and st3 == 201 and json.loads(text3)["version"] == 1, f"{st} {st2} {st3} {text3}")
st, hd, text = raw("GET", f"/api/v1/documents/Deal/{d['id']}/offer", None, {"Cookie": mei})
st2, _, _ = raw("GET", f"/api/v1/documents/Deal/{d['id']}/offer", None, {"Cookie": siti})
c, data = http("GET", f"/api/v1/documents/Deal/{d['id']}/offer?format=json", session=mei)
check("documents: a draft with a banner, the logo inside, no cost, no scripts; 404 for someone who cannot read the deal",
      st == 200 and "DRAFT" in text and "data:image/png;base64," in text and "cost" not in data["record"] and "margin" not in data["record"] and "default-src 'none'" in hd.get("content-security-policy", "") and st2 == 404, f"{st} {st2} {text[:300]}")
# --- the same offer as a layout of blocks, drawn as a PDF by Basewright itself
c, r = http("POST", "/api/v1/changes/validate", {"contract": DOCS.replace('"Amount: RM {amount|money}"', '"Cost: {cost}"')})
check("a customer layout that shows cost is refused", c == 422 and "`cost` is not shown to a customer" in r["error"]["message"], str(r))
LOGO_VIA = DOCS.replace("header: { logo: logo,", "header: { logo: { field: company.logo, asset: logo },", 1)
c, r = http("POST", "/api/v1/changes/validate", {"contract": LOGO_VIA}); check("a logo through a link must end on a file field", c == 422 and "`company.logo`" in r["error"]["message"], str(r))
LOGO_VIA = LOGO_VIA.replace("searchable: true }\n", "searchable: true }\n      logo: { type: file, accept: [image/*] }\n", 1)
c, r = http("POST", "/api/v1/changes/validate", {"contract": LOGO_VIA}); check("a header logo may come from the linked company's file field", c == 200, str(r))
GROUPS = DOCS.replace('          - text: "Amount: RM {amount|money}"\n', '          - text: "Amount: RM {amount|money}"\n          - table: { rows: lines, columns: [{ title: AMOUNT, value: amount }], total: [{ label: "Rate {stage}", group: stage, sums: { amount: amount } }] }\n', 1)
c, r = http("POST", "/api/v1/changes/validate", {"contract": GROUPS}); check("a grouped total row is checked (lines needed, sums are its own)", c == 422 and "the document has no `lines`" in r["error"]["message"] and "write `sum`" in r["error"]["message"], str(r))
st, hd, text = raw("GET", f"/api/v1/documents/Deal/{d['id']}/sheet", None, {"Cookie": mei})
check("layout: a draft served as HTML", st == 200 and "OFFER" in text and "DRAFT" in text and "Amount: RM" in text, f"{st} {text[:300]}")
check("layout: a QR code block drawn as inline SVG", text.count("<svg") == 1 and "crispEdges" in text, text[:300])
c, r = http("POST", "/api/v1/changes/validate", {"contract": DOCS.replace("kind: qr, width: 18mm", "kind: aztec")})
check("a barcode block names a kind Basewright draws", c == 422 and "must be one of code128, ean13, qr" in r["error"]["message"], str(r))
req = urllib.request.Request(f"{BASE}/api/v1/documents/Deal/{d['id']}/sheet?format=pdf", headers={"Cookie": mei})
with urllib.request.urlopen(req, timeout=30) as resp:
    pdf, ph = resp.read(), {k.lower(): v for k, v in resp.headers.items()}
check("layout: a PDF made by Basewright (valid, small, inline, framed only by Basewright)",
      pdf.startswith(b"%PDF-") and pdf.rstrip().endswith(b"%%EOF") and len(pdf) < 60_000 and ph.get("content-type") == "application/pdf"
      and ph.get("content-disposition", "").startswith("inline") and "frame-ancestors 'self'" in ph.get("content-security-policy", ""), f"{len(pdf)} {ph}")
check("layout: what the PDF could not draw is reported (the smoke logo is not a real PNG)", "logo" in ph.get("basewright-warnings", ""), str(ph))
st, hd, text = raw("GET", f"/api/v1/documents/Deal/{d['id']}/offer?format=pdf", None, {"Cookie": mei})
check("a template document has no PDF from Basewright (415)", st == 415 and "pdf_not_available" in text, f"{st} {text[:200]}")
st, hd, text = raw("PUT", "/api/v1/assets/font", b"\x89PNG\r\n\x1a\nsmoke", {"Cookie": cookie, "X-Filename": "font.ttf", "Content-Type": "font/ttf"})
check("a font asset must really be a font", st == 422 and "TrueType" in text, f"{st} {text[:200]}")
err, r = tool("list_assets"); check("mcp lists assets (read only)", not err and r["items"][0]["name"] == "logo" and r["items"][0]["used_by"] == ["Deal.offer", "Deal.sheet"], str(r))
# --- saved document layouts and wording
NOTICES = DOCS.replace("entities:\n", """entities:
  NoticeTemplate:
    fields:
      published: { type: bool, default: false }
      source: { type: text }
      default_message: { type: text }
  Notice:
    fields:
      wording: { type: ref, entity: NoticeTemplate }
      message: { type: text, fill_from: wording.default_message }
      show_extra: { type: bool, default: false }
    documents:
      notice:
        layout_from: { entity: NoticeTemplate, source: source, where: published, sort: id }
        layout: [{ text: "Fallback notice: {message}" }]
      extra:
        when: show_extra
        layout: [{ text: "Extra notice" }]
""", 1)
c, chg = http("POST", "/api/v1/changes", {"contract": NOTICES, "summary": "Notices use saved layouts and wording"})
check("notice contract proposed", c == 201, str(chg))
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("notice contract applied", c == 200, str(r))
c, tpl = http("POST", "/api/v1/records/NoticeTemplate", {"source": 'layout: [{ text: "Saved notice: {message}" }]', "default_message": "Bring a notebook"})
check("draft notice template saved", c == 201 and tpl["published"] is False, str(tpl))
c, notice = http("POST", "/api/v1/records/Notice", {"wording": tpl["id"], "message": ""})
check("fill_from copies wording into a blank field", c == 201 and notice["message"] == "Bring a notebook", str(notice))
notice_docs = f"/api/v1/documents/Notice/{notice['id']}"
c, r = http("GET", notice_docs)
check("a document whose when is false is not offered", c == 200 and [x["name"] for x in r["items"]] == ["notice"], str(r))
st, _, text = raw("GET", f"{notice_docs}/notice", None, {"Cookie": cookie})
check("the contract layout is used without a published template",
      st == 200 and "Fallback notice: Bring a notebook" in text and "Saved notice:" not in text, f"{st} {text[:300]}")
st, _, text = raw("GET", f"{notice_docs}/notice?template={tpl['id']}", None, {"Cookie": cookie})
check("a saved draft template previews on the notice", st == 200 and "Saved notice: Bring a notebook" in text and "DRAFT" in text, f"{st} {text[:300]}")
c, r = http("PATCH", f"/api/v1/records/NoticeTemplate/{tpl['id']}", {"published": True})
check("notice template published", c == 200 and r["published"] is True, str(r))
st, _, text = raw("GET", f"{notice_docs}/notice", None, {"Cookie": cookie})
check("the published template supplies the layout", st == 200 and "Saved notice: Bring a notebook" in text and "Fallback notice:" not in text, f"{st} {text[:300]}")

if not PG:
    bk = os.path.join(tempfile.mkdtemp(prefix="basewright-bk-"), "backup")
    r = cli("backup", "--out", bk, "--db", DB, "--contract", CONTRACT)
    check("backup copies the files folder", r.returncode == 0 and os.path.isdir(os.path.join(bk, "files")) and len(os.listdir(os.path.join(bk, "files"))) >= 1, r.stderr)

if PG:
    # --- PostgreSQL only: the database holds the app, so the server needs no disk of its own
    srv.terminate()
    srv.wait(timeout=10)
    empty_dir = tempfile.mkdtemp(prefix="basewright-nodisk-")
    srv = start(["serve", "--contract", os.path.join(empty_dir, "contract.yaml"), *dbargs("main", DB), "--port", str(PORT)])
    st, hd, text = raw("POST", "/api/v1/auth/login", json.dumps({"name": "jazz", "password": ADMIN_PW}), {"Content-Type": "application/json"}); cookie = hd["set-cookie"].split(";")[0]
    c, r = http("GET", "/api/v1/meta"); check("postgres: a server with an empty disk comes back with its app", c == 200 and "Deal" in r["entities"] and "roles" in r)
    c, r = http("GET", "/api/v1/records/Company"); check("postgres: and its data", c == 200 and len(r["items"]) > 0)
    # a second instance on the same database follows a change approved on the first
    second_dir = tempfile.mkdtemp(prefix="basewright-second-")
    second = subprocess.Popen([BIN, "serve", "--contract", os.path.join(second_dir, "contract.yaml"), *dbargs("main", DB), "--port", str(PORT + 1)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    atexit.register(lambda: second.kill())
    def second_get(path):
        req = urllib.request.Request(f"http://127.0.0.1:{PORT + 1}{path}", headers={"Cookie": cookie})
        for _ in range(50):
            try:
                with urllib.request.urlopen(req, timeout=5) as resp:
                    return json.loads(resp.read())
            except urllib.error.HTTPError as e:
                return {"http_error": e.code}
            except Exception:
                time.sleep(0.1)
    before = second_get("/api/v1/meta")
    c, live = http("GET", "/api/v1/contract")
    two = live["contract"].replace("      lost_reason: { type: text, label: Lost reason }\n", "      lost_reason: { type: text, label: Lost reason }\n      region: { type: text }\n", 1)
    c, chg = http("POST", "/api/v1/changes", {"contract": two, "summary": "Add region"}); c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {})
    after = second_get("/api/v1/meta")
    check("postgres: a second instance shares sessions and follows an approved change", "region" not in before["entities"]["Deal"]["fields"] and "region" in after["entities"]["Deal"]["fields"], str(after)[:200])
    second.terminate()
# --- moving an existing app onto Basewright: inspect, import through a map, verify, export, import again (CLI only)
import sqlite3 as _sq
mig = tempfile.mkdtemp(prefix="basewright-migrate-")
legacy = os.path.join(mig, "legacy.db")
_c = _sq.connect(legacy)
_c.executescript("""
CREATE TABLE clients (id INTEGER PRIMARY KEY, name TEXT NOT NULL, code TEXT NOT NULL, state TEXT NOT NULL, added TEXT NOT NULL);
CREATE TABLE bills (id INTEGER PRIMARY KEY, client_id INTEGER NOT NULL REFERENCES clients(id), ref TEXT, amount TEXT NOT NULL, paid INTEGER NOT NULL, voided INTEGER NOT NULL DEFAULT 0);
INSERT INTO clients VALUES (1, 'Acme', 'ACME', 'active', '2024-01-05 10:00:00+08'), (2, 'Beta', 'BETA', 'gone', '2024-02-01 09:00:00+08');
INSERT INTO bills VALUES (1, 1, 'INV-0041', '1150.05', 1, 0), (2, 1, 'INV-0042', '0.10', 0, 0), (3, 2, 'INV-0043', '99.90', 0, 1);
""")
_c.commit(); _c.close()
mig_contract = os.path.join(mig, "contract.yaml")
open(mig_contract, "w").write("""app: { name: billing }
entities:
  Client:
    fields:
      name: { type: text, required: true }
      code: { type: text, required: true }
      status: { type: enum, values: [ACTIVE, CHURNED] }
  Bill:
    fields:
      client: { type: ref, entity: Client, required: true }
      number: { type: text, numbering: { pattern: "INV-{seq:4}" } }
      amount: { type: money }
      paid: { type: bool }
""")
mig_map = os.path.join(mig, "map.yaml")
def write_map(where):
    open(mig_map, "w").write(f"""entities:
  Client:
    from: clients
    id_prefix: "c"
    created_at: added
    fields:
      name: name
      code: code
      status: {{ column: state, map: {{ active: ACTIVE, gone: CHURNED }} }}
  Bill:
    from: bills
    where: "{where}"
    id_prefix: "b"
    fields:
      client: {{ ref: Client, column: client_id }}
      number: ref
      amount: amount
      paid: paid
    drop: [voided]
verify:
  - {{ entity: Bill, sum: amount }}
  - {{ entity: Bill, count: true, by: paid }}
""")
write_map("voided = 0")
legacy_bytes = open(legacy, "rb").read()
r = cli("source", "inspect", legacy, "--json")
check("source inspect: tables, keys and links of the old app as JSON", r.returncode == 0 and any(t["name"] == "bills" and t["foreign_keys"][0]["table"] == "clients" for t in json.loads(r.stdout)["tables"]), r.stderr)
mig_db = dbargs("migrate", os.path.join(mig, "basewright.db"))
base = ["--contract", mig_contract, *mig_db, "--map", mig_map]
r = cli("import", "--from", legacy, *base, "--dry-run", "--json")
out = json.loads(r.stdout) if r.stdout.strip().startswith("{") else {}
check("import --from --map --dry-run: checks every row, writes nothing", r.returncode == 0 and out.get("records") == 4 and out.get("written") is False, r.stdout + r.stderr)
r = cli("import", "--from", legacy, *base, "--json")
out = json.loads(r.stdout) if r.stdout.strip().startswith("{") else {}
check("import --from --map: records, numbering carried on", r.returncode == 0 and out["entities"]["Bill"]["created"] == 2 and out["sequences"][0]["next"] == 43, r.stdout + r.stderr)
r = cli("import", "--verify", "--from", legacy, *base, "--all", "--json")
out = json.loads(r.stdout) if r.stdout.strip().startswith("{") else {}
check("import --verify: PASS, exact totals", r.returncode == 0 and out.get("result") == "PASS" and out["checks"][0]["source"] == "1150.15", r.stdout + r.stderr)
check("the old app's database is only read", open(legacy, "rb").read() == legacy_bytes)
# a map that tries to write is refused and the source is unchanged
open(os.path.join(mig, "bad.yaml"), "w").write("entities:\n  Client:\n    sql: \"DELETE FROM clients RETURNING *\"\n    id: id\n    fields: { name: name, code: code }\n")
r = cli("import", "--from", legacy, "--contract", mig_contract, *dbargs("migrate_bad", os.path.join(mig, "bad.db")), "--map", os.path.join(mig, "bad.yaml"))
check("a map that would write to the source is refused", r.returncode == 1 and open(legacy, "rb").read() == legacy_bytes, r.stderr)
# export, then import into a fresh workspace: verify again
out_dir = os.path.join(mig, "export")
r = cli("export", "--contract", mig_contract, *mig_db, "--out", out_dir, "--json")
check("export: every record in the import format", r.returncode == 0 and json.loads(r.stdout)["records"] == 4, r.stdout + r.stderr)
fresh = os.path.join(mig, "fresh"); os.makedirs(fresh)
fresh_db = dbargs("migrate_fresh", os.path.join(fresh, "basewright.db"))
r = cli("import", os.path.join(out_dir, "records.jsonl"), "--files-dir", os.path.join(out_dir, "files"), "--contract", mig_contract, *fresh_db)
check("an export imports again unchanged", r.returncode == 0, r.stderr)
r = cli("import", "--verify", "--from", legacy, "--contract", mig_contract, *fresh_db, "--map", mig_map)
check("verify after the round trip: PASS (markdown report)", r.returncode == 0 and r.stdout.startswith("# Verify: PASS"), r.stdout + r.stderr)
# the same app as CSV files, with the same map
csv_dir = os.path.join(mig, "csv"); os.makedirs(csv_dir)
open(os.path.join(csv_dir, "clients.csv"), "w").write("id,name,code,state,added\n1,Acme,ACME,active,2024-01-05 10:00:00+08\n2,Beta,BETA,gone,2024-02-01 09:00:00+08\n")
open(os.path.join(csv_dir, "bills.csv"), "w").write("id,client_id,ref,amount,paid,voided\n1,1,INV-0041,1150.05,1,0\n2,1,INV-0042,0.20,0,0\n3,2,INV-0043,99.90,0,1\n")
write_map("voided = '0'")
csv_db = dbargs("migrate_csv", os.path.join(mig, "csv.db"))
r = cli("import", "--from", csv_dir, "--contract", mig_contract, *csv_db, "--map", mig_map)
r2 = cli("import", "--verify", "--from", csv_dir, "--contract", mig_contract, *csv_db, "--map", mig_map, "--json")
check("a folder of CSV files imports and verifies with the same map", r.returncode == 0 and r2.returncode == 0 and json.loads(r2.stdout)["result"] == "PASS", r.stderr + r2.stdout)
# the CSV export had another amount: checked against the database, verify fails
r = cli("import", "--verify", "--from", legacy, "--contract", mig_contract, *csv_db, "--map", mig_map)
check("verify against data that differs: FAIL, exit code 1", r.returncode == 1 and r.stdout.startswith("# Verify: FAIL"), r.stdout)

# Reusable contract capabilities on a fresh authenticated server.
srv.terminate()
srv.wait(timeout=10)
with tempfile.TemporaryDirectory(prefix="basewright-core-") as scratch:
    import base64, hashlib, io, shutil, zipfile
    from urllib.parse import quote
    fixture = os.path.join(scratch, "contract.yaml")
    shutil.copyfile(os.path.join(os.path.dirname(__file__), "fixtures", "core-capabilities.yaml"), fixture)
    srv = start(["serve", "--contract", fixture, *dbargs("capabilities", os.path.join(scratch, "core.db")), "--port", str(PORT)], cwd=scratch)
    check("core fixture launches", srv.poll() is None)
    st, hd, _ = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "admin", "password": ADMIN_PW}), {"Content-Type": "application/json"})
    check("core fixture admin", st in (200, 201), str(st))
    cookie = hd["set-cookie"].split(";")[0]
    operator, guest = person("operator", ["operator"]), person("guest", [])
    catalog = os.path.join(scratch, "i18n")
    os.mkdir(catalog)
    for lang, title in [("ms", "Tempoh"), ("zh-CN", "时间段")]:
        with open(os.path.join(catalog, lang + ".json"), "w", encoding="utf8") as f:
            json.dump({"entity.Window": title, "field.Window.resource": title, "enum.Open": title}, f)
        c, localized = http("GET", "/api/v1/meta?lang=" + lang)
        current = localized["entities"]["Window"]
        check("localized metadata preserves IDs " + lang, c == 200 and current["title"] == title and current["fields"]["resource"]["title"] == title
              and current["fields"]["status"]["values"][0] == "Open" and localized["enum_labels"]["Open"] == title)
        check("untranslated fields retain the original label " + lang, current["fields"]["begins"]["title"] == "Begins")
    check("language leaves the contract unchanged", http("GET", "/api/v1/meta")[1]["entities"]["Window"]["title"] == "Window")
    appearance = "/api/v1/appearance"
    check("existing workspaces default to classic", http("GET", "/api/v1/meta")[1]["appearance"]["design"] == "classic")
    check("staff cannot change workspace design", http("POST", appearance, {"design": "modern"}, session=operator)[0] == 403)
    for invalid in ({"design": "third"}, {"design": "modern", "css": "unsafe"}, {}):
        check("appearance accepts only a known design", http("POST", appearance, invalid)[0] == 422)
    for design in ("modern", "classic"):
        check("admin switches design to " + design, http("POST", appearance, {"design": design})[0] == 200)
        check("design visible to another account", http("GET", "/api/v1/meta", session=guest)[1]["appearance"] == {"design": design})
    window = "/api/v1/records/Window"
    fields = {"resource": "A", "begins": "2026-01-02", "ends": "2026-01-05"}
    c, a = http("POST", window, fields, session=operator)
    check("custom working days and a dated integer ratio", c == 201 and a["days"] == 1 and a["units"] == 8, str(a))
    c, r = http("POST", window, dict(fields, begins="2026-01-05", ends="2026-01-06"), session=operator)
    check("partial overlap is rejected", c == 422 and r["error"]["code"] == "overlap", str(r))
    c, b = http("POST", window, dict(fields, resource="B"), session=operator)
    check("same dates in a different group", c == 201, str(b))
    for path, cursor, param in [("/api/v1/views/timeline?from=2026-01-01&to=2026-01-31", "next_offset", "offset"),
                                ("/api/v1/inbox?limit=1", "next_cursor", "cursor")]:
        c, one = http("GET", path, session=operator)
        check("page has continuation for " + path, c == 200 and cursor in one, str(one))
        c, two = http("GET", path + "&" + param + "=" + quote(str(one[cursor]), safe=""), session=operator)
        key = "rows" if param == "offset" else "items"
        check("pages include each authorized record once for " + path, c == 200 and len(one[key]) == len(two[key]) == 1 and
              {one[key][0]["id"], two[key][0]["id"]} == {a["id"], b["id"]} and not two.get(cursor), str(two))
    c, r = http("GET", "/api/v1/meta", session=guest)
    check("no export metadata without read access", c == 200 and not r.get("exports"))
    c, r = http("POST", "/api/v1/exports/intervals", {}, session=guest)
    check("direct export also checks permissions", c in (403, 404), str(r))
    c, r = http("POST", "/api/v1/exports/intervals", {"resource": "A"}, session=operator)
    check("filtered CSV uses declared columns and digest", c == 200 and r["rows"] == 1 and
          r["content"] == '"Resource","Days","Units"\r\n"A","1","8"\r\n' and
          hashlib.sha256(r["content"].encode()).hexdigest() == r["sha256"], str(r))
    c, r = http("POST", "/api/v1/exports/workbook", {}, session=operator)
    check("workbook uses binary encoding", c == 200 and r["encoding"] == "base64" and r["rows"] == 2, str(c))
    with zipfile.ZipFile(io.BytesIO(base64.b64decode(r["content"], validate=True))) as book:
        check("workbook contains a valid worksheet archive", book.testzip() is None and b"Resource" in book.read("xl/worksheets/sheet1.xml"))
    downloads = "/api/v1/downloads"
    c, history = http("GET", downloads, session=operator)
    check("background exports are available to authorized users", c == 200 and not history["items"] and
          any(item["name"] == "background_windows" for item in history["available"]), str(history))
    c, queued = http("POST", "/api/v1/exports/background_windows", {"resource": "B"}, session=operator)
    check("background request queues without returning bytes", c == 202 and queued["status"] == "queued" and "content" not in queued, str(queued))
    file_path = downloads + "/" + queued["id"]
    for _ in range(150):
        c, history = http("GET", downloads, session=operator)
        if c != 200 or not history["items"] or history["items"][0]["status"] not in ("queued", "running"):
            break
        time.sleep(.1)
    check("background worker publishes only metadata in history", c == 200 and len(history["items"]) == 1 and
          history["items"][0]["status"] == "ready" and "content" not in history["items"][0], str(history))
    c, file = http("GET", file_path, session=operator)
    check("owner retrieves the filtered background export", c == 200 and file["content"] == '"Resource","Days"\r\n"B","1"\r\n' and
          hashlib.sha256(file["content"].encode()).hexdigest() == file["sha256"], str(file))
    check("background files stay private even from other admins", http("GET", file_path)[0] == 404 and
          http("GET", file_path, session=guest)[0] == 404 and not http("GET", downloads)[1]["items"])
    c, notices = http("GET", "/api/v1/notifications", session=operator)
    check("completion notice links to the job exactly once", c == 200 and
          sum(n.get("entity") == "_download" and n.get("record_id") == queued["id"] for n in notices["items"]) == 1, str(notices))
    c, upload = http("POST", "/api/v1/uploads", {"name": "guest.txt"}, session=guest)
    check("member requests an upload link", c == 201, str(upload))
    upload_path = "/api/v1/uploads/" + upload["url"].rsplit("/", 1)[1]
    c, membership = http("POST", "/api/v1/records/Membership", {"account": "guest"})
    check("admin links an account", c == 201, str(membership))
    c, r = http("PATCH", "/api/v1/records/Membership/" + membership["id"], {"status": "Inactive"}, session=operator)
    check("authorized transition suspends a linked account", c == 200, str(r))
    check("old session is invalidated", http("GET", "/api/v1/whoami", session=guest)[0] == 401)
    creds = {"name": "guest", "password": "guest long password"}
    check("fresh login denied until reactivation", http("POST", "/api/v1/auth/login", creds, anon=True)[0] in (401, 403))
    check("operator cannot reactivate", http("POST", "/api/v1/users/guest/reactivate", {}, session=operator)[0] == 403)
    check("admin can reactivate", http("POST", "/api/v1/users/guest/reactivate", {})[0] == 200)
    check("reactivation leaves the old upload link revoked", raw("PUT", upload_path, b"hello")[0] == 404)
    check("reactivation requires a new sign-in", http("GET", "/api/v1/whoami", session=guest)[0] == 401 and
          http("POST", "/api/v1/auth/login", creds, anon=True)[0] == 200)
    srv.terminate()
    srv.wait(timeout=10)

# --- a workspace starts with the records of its template, or not at all
d3 = tempfile.mkdtemp(prefix="basewright-smoke-starter-")
own = os.path.join(d3, "templates", "own")
os.makedirs(own)
open(os.path.join(own, "contract.yaml"), "w").write("app: { name: own, title: Own }\nentities:\n  Item:\n    fields:\n      name: { type: text, unique: true }\n")
open(os.path.join(own, "starter.jsonl"), "w").write("".join(json.dumps({"entity": "Item", "id": i, "data": {"name": "Saw"}}) + "\n" for i in "ab"))
srv = subprocess.Popen([BIN, "serve", "--contract", "contract.yaml", *dbargs("starter", os.path.join(d3, "k.db")), "--port", str(PORT)], cwd=d3, stdout=subprocess.DEVNULL)
for _ in range(50):
    try:
        urllib.request.urlopen(BASE + "/", timeout=1)
        break
    except Exception:
        time.sleep(0.1)
st, hd, text = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "jazz", "password": ADMIN_PW}), {"Content-Type": "application/json"})
cookie = hd["set-cookie"].split(";")[0]
c, r = http("GET", "/api/v1/templates")
check("templates say what they can start with", {t["id"]: t["starter"] and t["starter"]["records"] for t in r["items"]} ==
      {"accounting": 58, "cms": None, "crm": None, "distribution": 58, "empty": None, "hr": 4, "own": 2, "wms": None}, str(r["items"]))
c, r = http("POST", "/api/v1/workspace", {"template": "own", "starter": True})
check("a starter record that does not fit is refused", c == 422 and r["error"]["code"] == "starter_refused", str(r))
c, r = http("GET", "/api/v1/meta")
check("the refusal leaves no workspace behind", r.get("setup") is True and not os.path.exists(os.path.join(d3, "contract.yaml")), str(r))
c, r = http("POST", "/api/v1/workspace", {"template": "accounting", "starter": True})
check("another template can be chosen after a refusal", c == 201, str(r))
c, r = http("GET", "/api/v1/records/Account?limit=1")
check("the workspace starts with the chart of accounts", c == 200 and r["total"] == 47, str(r))
# --- the whole app in one file, with a table longer than one page of the export
for n in range(230):
    http("POST", "/api/v1/records/Item", {"code": f"I{n}", "description": "Tea"})
c, r = http("GET", "/api/v1/records/Item?limit=1")
check("230 more items", r["total"] == 230, str(r))
c, meta = http("GET", "/api/v1/meta")
every = sum(http("GET", f"/api/v1/records/{e}?limit=1")[1]["total"] for e in meta["entities"])
app_file = os.path.join(d3, "whole.basewright")
r = cli("export", "--app", "--contract", os.path.join(d3, "contract.yaml"), *dbargs("starter", os.path.join(d3, "k.db")), "--out", app_file, "--json")
check("the whole app goes into one file", r.returncode == 0 and json.loads(r.stdout)["records"] == every and os.path.getsize(app_file) > 0, r.stdout + r.stderr)
r = cli("export", "--app", "--contract", os.path.join(d3, "contract.yaml"), *dbargs("starter", os.path.join(d3, "k.db")), "--out", app_file)
check("an export never writes over a file", r.returncode == 1 and "cannot create" in r.stderr, r.stderr)
srv.terminate()
srv.wait(timeout=10)

# --- external channels: exchange a credential and read only the matching record
external_dir = tempfile.mkdtemp(prefix="basewright-external-")
external_contract = os.path.join(external_dir, "external.yaml")
external_db = os.path.join(external_dir, "external.db")
with open(external_contract, "w") as contract_file:
    contract_file.write("""app: { name: membership }
external:
  subject_entity: Member
  identities:
    email: { field: email, match: lower }
  access_flag: external_access
roles:
  member_agent: { external: true }
entities:
  Member:
    fields:
      name: { type: text }
      email: { type: email }
      external_access: { type: bool }
    access:
      - { roles: [member_agent], allow: [read], where: "id == user.subject", fields: [name] }
""")
srv = start(["serve", "--contract", external_contract, *dbargs("external", external_db), "--port", str(PORT)])
st, hd, _ = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "owner", "password": ADMIN_PW}), {"Content-Type": "application/json"})
check("external: owner signs in", st == 201 and "set-cookie" in hd, st)
owner_session = hd["set-cookie"].split(";", 1)[0]
for name, email in [("First", "first@example.com"), ("Second", "second@example.com")]:
    c, r = http("POST", "/api/v1/records/Member", {"name": name, "email": email, "external_access": True}, session=owner_session)
    check(f"external: create member {name}", c == 201, r)
    if name == "First":
        first_id = r["id"]
c, r = http("POST", "/api/v1/external/channels", {
    "name": "chat", "role": "member_agent", "subject_kinds": ["email"], "tools": ["list_records"],
}, session=owner_session)
check("external: create channel", c == 201, r)
c, r = http("POST", "/api/v1/external/tokens", {"subject": "email:FIRST@example.com"}, key=r["secret"])
check("external: exchange channel secret", c == 200 and r["expires_in"] == 900, c)
subject_token = r["token"]
c, r = http("POST", "/mcp/external", {
    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
    "params": {"name": "list_records", "arguments": {"entity": "Member"}},
}, key=subject_token)
check("external: list records over MCP", c == 200 and r.get("result", {}).get("isError") is False, r)
items = json.loads(r["result"]["content"][0]["text"])["items"]
check("external: list returns only the subject and allowed fields", items == [{"id": first_id, "name": "First"}], items)
c, _ = mcp("tools/list", key=subject_token)
check("external: subject token is refused on internal MCP", c == 401)
srv.terminate()
srv.wait(timeout=10)

# --- started by hand: the server ends with its window, unless nohup keeps it
import pty, select, signal
def answers(port):
    try:
        urllib.request.urlopen(f"http://127.0.0.1:{port}/healthz", timeout=2).read()
        return True
    except Exception:
        return False
def until(what, seconds=20):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if what():
            return True
        time.sleep(0.1)
    return False
def in_a_window(port, *before):
    """Start a server in a terminal of its own and close that window once the server has said all it says at the start."""
    folder = tempfile.mkdtemp(prefix="basewright-window-")
    pid, window = pty.fork()
    if pid == 0:
        os.chdir(folder)
        os.environ["BASEWRIGHT_WORKERS"] = "2"
        signal.signal(signal.SIGHUP, signal.SIG_DFL)  # this script itself may run under nohup
        args = [*before, BIN, "serve", "--port", str(port)]
        os.execvp(args[0], args)
    said = b""
    def ready():
        nonlocal said
        if select.select([window], [], [], 0)[0]:
            try:
                said += os.read(window, 65536)
            except OSError:  # nothing holds the window any more: it has ended, or nohup let go of it
                pass
        nohup = os.path.join(folder, "nohup.out")  # nohup writes there instead
        if os.path.exists(nohup):
            with open(nohup, "rb") as f:
                said = f.read()
        return b"answering on 2 threads" in said and answers(port)
    started = until(ready)
    os.close(window)
    return pid, started
def ended(pid):
    return os.waitpid(pid, os.WNOHANG)[0] == pid
if not PG:
    left, started = in_a_window(PORT + 2)
    gone = started and until(lambda: not answers(PORT + 2), 10)
    if not gone:
        os.kill(left, 9)
    os.waitpid(left, 0)
    check("closing the terminal window stops the server", started and gone)
    kept, started = in_a_window(PORT + 3, "nohup")
    # three seconds: the first server was gone within one
    dead = until(lambda: ended(kept), 3)
    alive = not dead and answers(PORT + 3)
    if not dead:
        os.kill(kept, 15)
        stopped = until(lambda: not answers(PORT + 3), 10)
        if not stopped:
            os.kill(kept, 9)
        os.waitpid(kept, 0)
    check("nohup keeps the server after the window is closed, and it can still be stopped", started and alive and stopped)

print(f"\nall {passed} checks passed" + (" on PostgreSQL" if PG else ""))
