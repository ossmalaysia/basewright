#!/usr/bin/env python3
"""End-to-end test of a running Basewright that can only be reached over HTTP
(the Cloudflare Worker build under `wrangler dev`, or any fresh deployment).
Usage: python3 scripts/worker-smoke.py http://127.0.0.1:8787 <SETUP-CODE>
The workspace must be new: no admin account and no contract yet."""
from basewright_env import basewright_env, check_links
import base64, hashlib, json, os, sys, time, urllib.parse
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread
from http.client import HTTPConnection, HTTPSConnection

BASE = sys.argv[1].rstrip("/")
SETUP_CODE = sys.argv[2]
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
u = urllib.parse.urlparse(BASE)
passed = 0
cookie = None

def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {detail}")
        sys.exit(1)
    passed += 1
    print(f"ok   {name}")

def raw(method, path, body=None, headers=None):
    c = (HTTPSConnection if u.scheme == "https" else HTTPConnection)(u.netloc, timeout=60)
    c.request(method, path, body=body, headers=headers or {})
    r = c.getresponse()
    return r.status, dict((k.lower(), v) for k, v in r.getheaders()), r.read().decode("latin-1")

def http(method, path, body=None, key=None, anon=False, session=None):
    h = {"Content-Type": "application/json"}
    if key:
        h["Authorization"] = "Bearer " + key
    elif not anon and (session or cookie):
        h["Cookie"] = session or cookie
    st, hd, text = raw(method, path, json.dumps(body) if body is not None else None, h)
    return st, (json.loads(text) if text and "json" in hd.get("content-type", "") else text)

def login(name, pw):
    st, hd, text = raw("POST", "/api/v1/auth/login", json.dumps({"name": name, "password": pw}), {"Content-Type": "application/json"})
    assert st == 200, text
    return hd["set-cookie"].split(";")[0]

def tool(name, args=None, **kw):
    c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args or {}}}, **kw)
    res = r["result"]; text = res["content"][0]["text"]
    try:
        text = json.loads(text)
    except ValueError:
        pass
    return res["isError"], text

J = {"Content-Type": "application/json"}
c, r = http("GET", "/healthz", anon=True); check("health", c == 200 and r["ok"] is True)
for path in ("/", "/healthz"):
    st, h, text = raw("HEAD", path); check(f"a monitor that asks {path} with HEAD hears that the app is up", st == 200 and text == "", f"{st} {text[:80]}")
c, r = http("GET", "/api/v1/auth/state", anon=True); check("new workspace: unclaimed, setup code needed", r["claimed"] is False and r["setup_code_required"] is True)
c, r = http("GET", "/api/v1/meta", anon=True); check("nothing readable before sign-in", c == 401)
c, r = http("POST", "/api/v1/auth/setup", {"name": "jazz", "password": "correct horse battery"}, anon=True); check("admin cannot be created without the setup code", c == 403)
t0 = time.time()
st, hd, text = raw("POST", "/api/v1/auth/setup", json.dumps({"name": "jazz", "password": "correct horse battery", "setup_code": SETUP_CODE}), J)
check(f"first admin created with the setup code ({time.time() - t0:.1f}s incl. password hashing)", st == 201 and "HttpOnly" in hd.get("set-cookie", ""), text)
cookie = hd["set-cookie"].split(";")[0]
if not basewright_env("LINK_KEY"):
    check("links off by default", raw("GET", "/auth/start")[0] == 404 and raw("GET", "/auth/link?t=bad")[0] == 404 and raw("POST", "/api/v1/auth/link/end", "{}", J)[0] == 404)
c, r = http("GET", "/assets/icon.png", anon=True); check("portal assets served", c == 200)
c, r = http("GET", "/api/v1/templates"); check("templates listed", {t["id"] for t in r["items"]} >= {"crm", "empty"})
# an assistant can send a first version while the app is empty; a ready-made app chosen instead closes it
c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "first_app_guide", "arguments": {}}})
guide = r["result"]["content"][0]["text"]; check("the guide to a first app", c == 200 and "```yaml" in guide, guide[:200])
c, r = http("POST", "/api/v1/changes", {"contract": guide.split("```yaml\n")[1].split("```")[0], "summary": "A first version"}); check("first version proposed", c == 201, str(r)[:200])
first = r.get("id")
c, r = http("GET", "/api/v1/first-app"); check("the first version waits", c == 200 and r["version"]["id"] == first, str(r)[:200])
c, r = http("POST", "/api/v1/workspace", {"template": "crm"}); check("workspace created from the CRM template", c == 201, str(r)[:200])
c, r = http("POST", "/api/v1/workspace", {"template": "empty"}); check("workspace not overwritten", c == 409)
c, r = http("GET", f"/api/v1/changes/{first}"); check("the waiting first version is closed", r["status"] == "rejected", str(r)[:200])

c, r = http("GET", "/api/v1/meta")
check("first admin session reads the workspace with background exports off", c == 200 and r.get("background_exports") is False)
c, r = http("GET", "/api/v1/downloads")
check("the native download queue is unavailable on Workers", c == 404)

# records and rules
if basewright_env("LINK_KEY"):
    check_links(raw, check, BASE, basewright_env("LINK_KEY"), http)
c, co = http("POST", "/api/v1/records/Company", {"name": "Acme Sdn Bhd"}); check("create a record", c == 201 and co["id"], str(co))
c, deal = http("POST", "/api/v1/records/Deal", {"title": "Server refresh", "company": co["id"], "amount": 60000, "probability": 40})
check("computed field, default, ISO timestamp", c == 201 and deal["weighted_amount"] == 24000 and deal["stage"] == "Lead" and deal["created_at"].endswith("Z"), str(deal))
D = f"/api/v1/records/Deal/{deal['id']}"
c, r = http("PATCH", D, {"stage": "Won"}); check("lifecycle enforced", c == 422 and r["error"]["code"] == "transition_not_allowed")
c, r = http("PATCH", D, {"stage": "Lost"}); check("guard refuses with its message", c == 422 and r["error"]["message"] == "Give a lost reason before marking a deal Lost")
c, r = http("PATCH", D, {"amount": -1}); check("invariant enforced", c == 422 and r["error"]["code"] == "invariant_failed")
c, r = http("PATCH", D, {"stage": "Qualified", "version": 1}); check("valid change with version check", c == 200 and r["version"] == 2)
c, r = http("PATCH", D, {"probability": 50, "version": 1}); check("stale version refused", c == 409)
c, r = http("POST", "/api/v1/records/Deal", {"title": "x", "company": "nope", "amount": 1}); check("reference must exist", c == 422 and r["error"]["code"] == "invalid_reference")
c, r = http("GET", "/api/v1/records/Deal?stage=Qualified"); check("list filter", c == 200 and len(r["items"]) == 1)
c, r = http("DELETE", f"/api/v1/records/Company/{co['id']}"); check("a record others refer to cannot be deleted", c == 409)
c, r = http("GET", f"/api/v1/explain/Deal/{deal['id']}"); check("explain trace", r["computed"]["weighted_amount"]["trace"])

# MCP
c, r = http("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}})
check("mcp initialize", c == 200 and r["result"]["protocolVersion"] == "2025-06-18")
err, r = tool("list_records", {"entity": "Deal"}); check("mcp tool reads records", not err and r["total"] == 1)
err, r = tool("update_record", {"entity": "Deal", "id": deal["id"], "data": {"stage": "Won"}}); check("same rules through MCP", err and r["code"] == "transition_not_allowed")

# change flow: totals, locking, roles
c, live = http("GET", "/api/v1/contract"); base_yaml = live["contract"]
NEW = "roles:\n  sales: { title: Sales }\n  manager: { title: Sales manager, inherits: [sales] }\n" + base_yaml
NEW = NEW.replace("      lost_reason: { type: text, label: Lost reason }\n", "      lost_reason: { type: text, label: Lost reason }\n      owner: { type: user, default: current_user }\n      cost: { type: money, read: [manager], write: [manager] }\n", 1)
NEW = NEW.replace("    computed:\n      weighted_amount:", "    access:\n      - { roles: [sales], allow: [read, create, update], where: \"owner == user.name\" }\n      - { roles: [manager], allow: [all] }\n    computed:\n      quote_total: { type: money, rollup: { entity: Quote, via: deal, op: sum, field: amount } }\n      margin: { type: money, expr: \"amount - cost\" }\n      weighted_amount:", 1)
NEW += """  Quote:
    fields:
      number: { type: text, required: true, unique: true, label: "Quote number" }
      deal: { type: ref, entity: Deal, required: true }
      amount: { type: money, required: true }
      status: { type: enum, values: [Draft, Accepted], default: Draft }
      pdf: { type: file, label: Quote PDF, accept: [pdf] }
    lifecycle:
      field: status
      initial: Draft
      states: [Draft, Accepted]
      terminal: [Accepted]
      lock_terminal: true
      transitions:
        - { name: accept, from: [Draft], to: Accepted }
"""
check("fixture edited", "owner: { type: user" in NEW and "quote_total" in NEW)
c, r = http("POST", "/api/v1/changes/validate", {"contract": NEW.replace("roles: [manager], allow", "roles: [boss], allow")}); check("invalid contract refused", c == 422)
c, rep = http("POST", "/api/v1/changes/validate", {"contract": NEW}); check("impact report", c == 200 and any("becomes restricted" in i for i in rep["impact"]), str(rep)[:300])
c, chg = http("POST", "/api/v1/changes", {"contract": NEW, "summary": "Roles, quotes and totals"}); check("change proposed", c == 201 and chg["status"] == "proposed", str(chg)[:200])
c, r = http("POST", "/api/v1/records/Quote", {"number": "Q-1", "deal": deal["id"], "amount": 100}); check("not live before approval", c == 404)
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}); check("approved: live with no restart", c == 200 and r["status"] == "applied", str(r)[:200])
c, q = http("POST", "/api/v1/records/Quote", {"number": "Q-1", "deal": deal["id"], "amount": 1500}); check("new entity usable", c == 201, str(q))
c, r = http("POST", "/api/v1/records/Quote", {"number": "Q-1", "deal": deal["id"], "amount": 5}); check("unique field, using its label", c == 422 and "Quote number" in r["error"]["message"])
http("POST", "/api/v1/records/Quote", {"number": "Q-2", "deal": deal["id"], "amount": 500})
c, r = http("GET", D); check("total across child records", r["quote_total"] == 2000, str(r))
c, r = http("PATCH", f"/api/v1/records/Quote/{q['id']}", {"status": "Accepted"}); check("accept quote", c == 200)
c, r = http("PATCH", f"/api/v1/records/Quote/{q['id']}", {"amount": 1}); check("final record is locked", c == 409 and r["error"]["code"] == "record_locked")

def person(name, roles):
    c, r = http("POST", "/api/v1/users", {"name": name, "password": name + " long password", "role": "use"}); assert c == 201, r
    c, r = http("POST", f"/api/v1/users/{name}/roles", {"roles": roles}); assert c == 200, r
    return login(name, name + " long password")
sam, mei = person("sam", ["sales"]), person("mei", ["manager"])
c, mine = http("POST", "/api/v1/records/Deal", {"title": "Sam deal", "company": co["id"], "amount": 1000}, session=sam); check("owner filled in", c == 201 and mine["owner"] == "sam", str(mine))
c, r = http("GET", "/api/v1/records/Deal", session=sam); check("sales sees only own records", [x["title"] for x in r["items"]] == ["Sam deal"])
c, r = http("GET", D, session=sam); check("another person's record looks absent", c == 404)
c, r = http("PATCH", f"/api/v1/records/Deal/{mine['id']}", {"cost": 400}, session=sam); check("reserved field cannot be set", c == 403)
c, r = http("PATCH", f"/api/v1/records/Deal/{mine['id']}", {"cost": 400}, session=mei); check("manager sets it and sees the margin", c == 200 and r["margin"] == 600)
c, r = http("GET", f"/api/v1/records/Deal/{mine['id']}", session=sam); check("hidden field and derived value withheld", "cost" not in r and "margin" not in r)
c, r = http("GET", "/api/v1/access"); check("who-can-do-what summary", r["roles"]["sales"]["entities"]["Deal"]["delete"] == "no")

# attachments, stored in the R2 bucket bound as FILES (set BASEWRIGHT_SMOKE_FILES=0 for a Worker without one)
def upload(name, data, mime="application/pdf", session=None):
    st, hd, text = raw("POST", "/api/v1/files", data, {"X-Filename": urllib.parse.quote(name), "Content-Type": mime, "Cookie": session or cookie})
    return st, (json.loads(text) if "json" in hd.get("content-type", "") else text)
FILES = basewright_env("SMOKE_FILES", "1") != "0"
if FILES:
    PDF = b"%PDF-1.4 basewright worker test \x00\xff\x10 end"
    c, f = upload("sebut harga.pdf", PDF); check("upload stored in R2", c == 201 and f["size"] == len(PDF), str(f))
    c, q3 = http("POST", "/api/v1/records/Quote", {"number": "Q-3", "deal": deal["id"], "amount": 10, "pdf": f["id"]})
    check("file attached to a record", c == 201 and q3["pdf"]["name"] == "sebut harga.pdf", str(q3))
    st, hd, body = raw("GET", "/api/v1/files/" + f["id"], None, {"Cookie": cookie})
    check("download returns the same bytes from R2", st == 200 and body.encode("latin-1") == PDF and hd.get("content-disposition", "").startswith("attachment"), str(hd))
    check("and says how long it is, so a browser notices when a part is missing", hd.get("content-length") == str(len(PDF)), str(hd))
    c, other = upload("other.pdf", b"%PDF other")
    st, _, _ = raw("GET", "/api/v1/files/" + other["id"], None, {"Cookie": mei}); check("someone else's pending upload looks absent", st == 404)
    c, r = http("PATCH", f"/api/v1/records/Quote/{q3['id']}", {"pdf": other["id"]}, session=mei); check("and cannot be attached by them", c == 422 and r["error"]["code"] == "invalid_file", str(r))
    c, exe = upload("tool.exe", b"MZ", "application/octet-stream")
    c, r = http("PATCH", f"/api/v1/records/Quote/{q3['id']}", {"pdf": exe["id"]}); check("wrong file type refused", c == 422 and r["error"]["code"] == "file_type_not_allowed")
    c, r = http("PATCH", f"/api/v1/records/Quote/{q3['id']}", {"pdf": other["id"]}); check("file replaced", c == 200 and r["pdf"]["id"] == other["id"])
    st, _, _ = raw("GET", "/api/v1/files/" + f["id"], None, {"Cookie": cookie}); check("the replaced file is gone", st == 404)
    st, _, text = raw("POST", "/api/v1/files", b"%PDF" + b"0" * (1024 * 1024 + 512 * 1024), {"X-Filename": "big.pdf", "Content-Type": "application/pdf", "Cookie": cookie})
    check("upload over BASEWRIGHT_MAX_UPLOAD_MB refused", st == 413, text[:200])

# API key
c, k = http("POST", "/api/v1/keys", {"name": "builder-ai", "scope": "build"}); key = k["key"]
c, r = http("POST", f"/api/v1/changes/{chg['id']}/approve", {}, key=key); check("a build key can never approve", c == 403)
c, r = http("GET", "/api/v1/meta", key="kl_wrong"); check("wrong key refused", c == 401)

# OAuth for MCP clients
FORM = {"Content-Type": "application/x-www-form-urlencoded"}
st, h, _ = raw("POST", "/mcp", "{}", J); check("401 points to OAuth metadata", st == 401 and "resource_metadata=" in h.get("www-authenticate", ""))
c, asm = http("GET", "/.well-known/oauth-authorization-server", anon=True); check("OAuth metadata", "S256" in asm["code_challenge_methods_supported"])
CB = "https://claude.ai/api/mcp/auth_callback"
c, cl = http("POST", "/oauth/register", {"client_name": "Claude", "redirect_uris": [CB]}, anon=True); check("dynamic client registration", c == 201)
verifier = "v" * 50
challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
q = {"response_type": "code", "client_id": cl["client_id"], "redirect_uri": CB, "state": "s1", "code_challenge": challenge, "code_challenge_method": "S256"}
st, h, page = raw("GET", "/oauth/authorize?" + urllib.parse.urlencode(q)); check("sign-in page", st == 200 and 'name="password"' in page)
# a browser submitting this page's form sends `Origin: null` under `Referrer-Policy: no-referrer`
policy = h.get("referrer-policy", "")
OWN_FORM = {**FORM, "Origin": "null" if policy == "no-referrer" else f"{u.scheme}://{u.netloc}", "Sec-Fetch-Site": "same-origin"}
st, h, page = raw("POST", "/oauth/authorize", urllib.parse.urlencode({**q, "username": "sam", "password": "sam long password", "grant_scope": "use", "action": "allow"}), OWN_FORM)
check("sign-in redirects back with a code", st == 302 and h["location"].startswith(CB), page[:200])
code = urllib.parse.parse_qs(urllib.parse.urlparse(h["location"]).query)["code"][0]
st, h, body = raw("POST", "/oauth/token", urllib.parse.urlencode({"grant_type": "authorization_code", "code": code, "client_id": cl["client_id"], "redirect_uri": CB, "code_verifier": verifier}), FORM)
tok = json.loads(body); check("token exchange with PKCE", st == 200 and tok["access_token"].startswith("kat_"), body[:200])
err, r = tool("list_records", {"entity": "Deal"}, key=tok["access_token"]); check("AI client sees exactly what its person sees", not err and r["total"] == 1)

# versions, rollback, audit
c, vs = http("GET", "/api/v1/versions"); check("contract versions kept", vs["current"] == 2)
c, r = http("POST", "/api/v1/versions/1/rollback", {}); check("rollback", c == 200)
c, r = http("GET", "/api/v1/meta"); check("rolled back contract is live", "Quote" not in r["entities"])
c, r = http("POST", "/api/v1/versions/2/rollback", {}); c, r = http("GET", "/api/v1/records/Quote"); check("data survived the rollback and return", c == 200 and len(r["items"]) == (3 if FILES else 2))
c, r = http("GET", "/api/v1/audit"); acts = [(a["actor"], a["surface"]) for a in r["items"]]
check("audit names the person and the surface", ("sam", "mcp") in acts or ("sam", "ui") in acts and ("jazz", "ui") in acts)
check("audit is newest first", r["items"][0]["at"] >= r["items"][-1]["at"])

# text in any letters, and longer than the 50 bytes that D1 and Durable Objects allow a LIKE pattern
LONG = "Công ty Đại Phát, Persatuan Kebajikan Pekerja-Pekerja Malaysia"
c, named = http("POST", "/api/v1/records/Company", {"name": LONG})
for text in (LONG, "ĐẠI PHÁT", "đại phát", "công ty đại"):
    for words in ("", "&match=words"):
        c, r = http("GET", "/api/v1/search?q=" + urllib.parse.quote(text) + words); check(f"search finds {text!r}{words}", c == 200 and named["id"] in [x["id"] for x in r["items"]], str(r))
c, r = http("GET", "/api/v1/audit?q=" + urllib.parse.quote(named["id"] + " " * 60 + "x")); check("a long text in the audit log's search", c == 200 and r["items"] == [], str(r))
c, r = http("GET", "/api/v1/versions?q=" + urllib.parse.quote(LONG)); check("a long text in the version list's search", c == 200 and r["items"] == [], str(r))
c, r = http("DELETE", f"/api/v1/records/Company/{named['id']}"); check("the company with the long name is gone again", c in (200, 204), str(r))

def check_automations(receiver, posts):
    contract = NEW + """  Batch:
    fields:
      label: { type: text, required: true }
      owner: { type: user, default: current_user }
    access:
      - { roles: [manager], allow: [all] }
  BatchItem:
    fields:
      batch: { type: ref, entity: Batch, required: true }
      label: { type: text, required: true }
    access:
      - { roles: [manager], allow: [all] }
webhooks:
  receipt: { url: "http://127.0.0.1:PORT/hook" }
automations:
  look_again_at_earlier_companies:
    run_as: manager
    when: { entity: Company, created: true }
    do:
      - create: { entity: BatchItem, data: { batch: "'missing'", label: "'invalid'" } }
  announce:
    run_as: manager
    when: { entity: Batch, created: true }
    do:
      - webhook: { to: receipt, fields: [label] }
      - notify: { to: owner, title: "Batch ready" }
      - create: { entity: BatchItem, data: { batch: "id", label: "'first'" } }
  revise:
    run_as: manager
    when: { entity: Batch, changed: [label] }
    do:
      - if: "false"
        update: { set: { label: "'unexpected'" } }
      - for_each:
          entity: BatchItem
          via: batch
          do:
            - update: { set: { label: "label + '!'" } }
""".replace(":PORT/", f":{receiver.server_port}/")
    c, change = http("POST", "/api/v1/changes", {"contract": contract, "summary": "Batch notices"})
    assert c == 201, change
    c, result = http("POST", f"/api/v1/changes/{change['id']}/approve", {})
    assert c == 200, result

    def wait_for_run(name):
        for _ in range(100):
            c, runs = http("GET", "/api/v1/automations/runs?automation=" + name)
            assert c == 200, runs
            if runs["items"] and runs["items"][0]["status"] in ("done", "failed"):
                break
            time.sleep(.1)
        return runs["items"]

    existing = "/api/v1/automations/look_again_at_earlier_companies/existing"
    c, first = http("POST", existing, {})
    c2, again = http("POST", existing, {})
    check("one existing record queued once", c == c2 == 200 and first["seen"] == first["queued"] == 1
          and again["queued"] == 0, (first, again))
    # the name is long on purpose: with its hash it was over the 50 bytes of a LIKE pattern
    check("runs on existing records are counted", sum(first["runs"].values()) == sum(again["runs"].values()) == 1, (first, again))
    failed = wait_for_run("look_again_at_earlier_companies")
    c, alerts = http("GET", "/api/v1/notifications")
    check("invalid reference fails once and alerts the admin", c == 200 and len(failed) == 1
          and failed[0]["status"] == "failed" and failed[0]["attempts"] == 1
          and sum(n["id"].startswith("automation-failed-" + failed[0]["id"] + "-") for n in alerts["items"]) == 1, failed)
    c, batch = http("POST", "/api/v1/records/Batch", {"label": "ready"})
    assert c == 201, batch
    runs = wait_for_run("announce")
    for _ in range(50):
        c, deliveries = http("GET", "/api/v1/webhooks/deliveries")
        assert c == 200, deliveries
        if deliveries["items"] and deliveries["items"][0]["status"] == "sent":
            break
        time.sleep(.1)
    check("one webhook received and marked sent on the first attempt",
          len(posts) == deliveries["total"] == 1 and posts[0]["id"] == batch["id"] and
          posts[0]["data"] == {"label": "ready"} and deliveries["items"][0]["record_id"] == batch["id"]
          and deliveries["items"][0]["status"] == "sent" and deliveries["items"][0]["attempts"] == 1, deliveries)
    c, notices = http("GET", "/api/v1/notifications")
    check("notification step recorded once", c == 200 and len(runs) == 1 and runs[0]["step"] >= 2 and
          sum(n["title"] == "Batch ready" for n in notices["items"]) == 1, runs)
    c, items = http("GET", "/api/v1/records/BatchItem")
    check("one record created and run completed without retry", c == 200 and len(items["items"]) == 1
          and runs[0]["status"] == "done" and runs[0]["attempts"] == 0 and runs[0]["step"] == 3, runs)
    c, result = http("PATCH", "/api/v1/records/Batch/" + batch["id"], {"label": "changed"})
    assert c == 200, result
    runs = wait_for_run("revise")
    check("false condition advances past the skipped step", len(runs) == 1 and runs[0]["step"] >= 1 and runs[0]["attempts"] == 0 and
          http("GET", "/api/v1/records/Batch/" + batch["id"])[1]["label"] == "changed", runs)
    c, items = http("GET", "/api/v1/records/BatchItem")
    check("linked record updated once and loop completed", c == 200 and [i["label"] for i in items["items"]] == ["first!"]
          and runs[0]["status"] == "done" and runs[0]["attempts"] == 0 and runs[0]["step"] == 2
          and runs[0]["children"]["done"] == 1, runs)

if u.hostname in ("localhost", "127.0.0.1", "::1"):
    posts = []
    class Receiver(BaseHTTPRequestHandler):
        def do_POST(self):
            posts.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(204)
            self.end_headers()

    with HTTPServer(("127.0.0.1", 0), Receiver) as receiver:
        thread = Thread(target=receiver.serve_forever, daemon=True)
        thread.start()
        try:
            check_automations(receiver, posts)
        finally:
            receiver.shutdown()
            thread.join()

print(f"\nall {passed} checks passed against {BASE}")
