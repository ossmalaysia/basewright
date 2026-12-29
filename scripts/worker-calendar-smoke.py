#!/usr/bin/env python3
"""End-to-end test of pushing records to a calendar on the Cloudflare Worker build, against a
stand-in for Microsoft that this script runs itself. Nothing leaves this machine.
Usage: python3 scripts/worker-calendar-smoke.py http://127.0.0.1:8787 <SETUP-CODE> <PORT> [STATE-DIR]
The workspace must be new, with BASEWRIGHT_SECRETS_KEY set, and
BASEWRIGHT_TEST_LOGIN_URL and BASEWRIGHT_TEST_GRAPH_URL at http://127.0.0.1:<PORT>,
and BASEWRIGHT_PRODUCTION=1. CALENDAR_PUSH=off in this script's environment: the app is a copy
(no BASEWRIGHT_PRODUCTION, or one that sends its email to a test address), and the test is that
the calendar is never written to.
STATE-DIR (wrangler's --persist-to): also check that no secret is stored in the clear."""
import datetime, json, os, pathlib, sys, time, urllib.parse
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

BASE, SETUP_CODE, PORT = sys.argv[1].rstrip("/"), sys.argv[2], int(sys.argv[3])
STATE = pathlib.Path(sys.argv[4]) if len(sys.argv) > 4 else None
OWNER, GUEST, CALENDAR = "academy@example.com", "trainer@example.net", "A+B/C="
EVENTS = f"/me/calendars/{CALENDAR}/events"
DAY = (datetime.date.today() + datetime.timedelta(days=40)).isoformat()
passed = 0

def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {str(detail)[:1500]}")
        sys.exit(1)
    passed += 1
    print(f"ok   {name}", flush=True)

# ---- the stand-in

class M:
    signed_in = False
    user = "user-1"
    refresh = 0            # the only refresh token it accepts now is refresh-<this>
    refused = False
    events = {}
    made = 0
    writes = []            # (method, title)
    reads = 0
    answers = []           # how it answers the next writes; then as it should

def given(event):
    """As Microsoft answers: times in the zone asked for (UTC), whatever zone they were written in."""
    def utc(t):
        at = datetime.datetime.fromisoformat(t["dateTime"]) - datetime.timedelta(hours=8 if t["timeZone"] == "Singapore Standard Time" else 0)
        return {"dateTime": at.strftime("%Y-%m-%dT%H:%M:%S.0000000"), "timeZone": "UTC"}
    return {**event, "start": utc(event["start"]), "end": utc(event["end"])}

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def out(self, status, body=None, headers=()):
        data = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        for k, v in headers: self.send_header(k, v)
        if status != 204: self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def body(self): return self.rfile.read(int(self.headers["Content-Length"] or 0)).decode()
    def sign_in(self, form):
        if self.path.endswith("/devicecode"):
            assert "Calendars.ReadWrite" in form["scope"], form
            return self.out(200, {"device_code": "device-1", "user_code": "ABCD-1234", "verification_uri": "https://microsoft.com/devicelogin", "expires_in": 900, "interval": 1})
        if form["grant_type"] == "refresh_token":
            if M.refused or form["refresh_token"] != f"refresh-{M.refresh}":
                return self.out(400, {"error": "invalid_grant", "error_codes": [50173]})
        elif not M.signed_in:
            return self.out(400, {"error": "authorization_pending"})
        M.refresh += 1
        self.out(200, {"token_type": "Bearer", "expires_in": 2, "access_token": "access", "refresh_token": f"refresh-{M.refresh}", "scope": "User.Read Calendars.ReadWrite"})
    def write(self, method):
        body = self.body()
        if self.path.startswith("/organizations/"):
            return self.sign_in(dict(urllib.parse.parse_qsl(body)))
        path = urllib.parse.unquote(self.path)
        assert self.headers["Authorization"] == "Bearer access" and "ImmutableId" in self.headers["Prefer"], self.headers
        assert path.startswith(EVENTS), path
        sent = json.loads(body) if body else {}
        id = path[len(EVENTS) + 1:]
        M.writes.append((method, sent.get("subject") or M.events[id]["subject"]))
        answer = M.answers.pop(0) if M.answers else 200
        if answer not in (200, "drop"):
            return self.out(answer, {"error": {"code": "TooManyRequests"}}, [("Retry-After", "1")])
        if method == "POST":
            M.made += 1; id = f"ev+{M.made}"
            M.events[id] = {"id": id, "isCancelled": False, **sent}
        elif method == "PATCH": M.events[id].update(sent)
        else: del M.events[id]
        if answer == "drop":  # carried out, but the answer is lost
            self.close_connection = True
            return self.connection.close()
        self.out(204) if method == "DELETE" else self.out(201 if method == "POST" else 200, given(M.events[id]))
    def do_POST(self): self.write("POST")
    def do_PATCH(self): self.write("PATCH")
    def do_DELETE(self): self.write("DELETE")
    def do_GET(self):
        path, _, query = self.path.partition("?")
        path, query = urllib.parse.unquote(path), urllib.parse.unquote(query)
        if self.headers["Authorization"] != "Bearer access":
            return self.out(401, {"error": {"code": "InvalidAuthenticationToken"}})
        if path == "/me": return self.out(200, {"id": M.user, "mail": OWNER})
        if path == "/me/calendars":
            return self.out(200, {"value": [{"id": CALENDAR, "name": "Training", "canEdit": True, "owner": {"address": OWNER}},
                                            {"id": "other", "name": "Not hers", "canEdit": True, "owner": {"address": "boss@example.com"}}]})
        M.reads += 1
        if path == EVENTS:
            return self.out(200, {"value": [given(e) for e in M.events.values() if f"p/value eq '{e['singleValueExtendedProperties'][0]['value']}'" in query]})
        event = M.events.get(path[len(EVENTS) + 1:])
        return self.out(200, given(event)) if event else self.out(404, {"error": {"code": "ErrorItemNotFound"}})

class Server(ThreadingHTTPServer):
    daemon_threads = True
Thread(target=Server(("127.0.0.1", PORT), Handler).serve_forever, daemon=True).start()

# ---- the app

host = urllib.parse.urlparse(BASE).netloc
cookie = None
def http(method, path, body=None, raw=False, session=True, prefix="/api/v1", headers={}):
    c = HTTPConnection(host, timeout=60)
    c.request(method, prefix + path, None if body is None else json.dumps(body), {"Content-Type": "application/json", **headers, **({"Cookie": cookie} if session and cookie else {})})
    r = c.getresponse(); data = r.read()
    if raw: return r, data
    return r.status, json.loads(data) if data else None

def wait(name, look, seconds=30):
    end = time.time() + seconds
    while time.time() < end:
        got = look()
        if got: break
        time.sleep(.3)
    check(name, got, (M.writes, http("GET", "/calendars")[1], http("GET", "/calendars/events")[1]))
    return got

CONTRACT = """
app: { title: Academy, timezone: "+08:00" }
entities:
  Session:
    fields:
      title: { type: text }
      day: { type: date }
      status: { type: enum, values: [HELD, CONFIRMED, CANCELLED] }
      trainer: { type: email }
    calendar_push:
      calendar: training
      where: "status in ['HELD', 'CONFIRMED']"
      event: { title: title, date: day, start_time: "'09:00'", end_time: "'17:00'", attendee: trainer }
"""
r, _ = http("POST", "/auth/setup", {"name": "owner", "password": "correct horse battery", "setup_code": SETUP_CODE}, raw=True)
cookie = r.headers["Set-Cookie"].split(";")[0]
c, r = http("POST", "/workspace", {"template": "empty"}); assert c == 201, r
c, r = http("POST", "/changes", {"contract": CONTRACT, "summary": "Sessions"}); check("a contract that pushes to a calendar is accepted", c == 201, r)
c, r = http("POST", f"/changes/{r['id']}/approve", {}); assert c == 200, r

def session(title, **more):
    c, r = http("POST", "/records/Session", {"title": title, "day": DAY, "status": "CONFIRMED", "trainer": GUEST, **more}); assert c == 201, r
    return r["id"]
def change(id, **fields):
    c, r = http("PATCH", "/records/Session/" + id, fields); assert c == 200, r
def row(id): return next((e for e in http("GET", "/calendars/events?limit=100")[1]["items"] if e["record"] == id), None)
def state(id, want): return lambda: (r := row(id)) and r["state"] == want and r
def status(): return http("GET", "/calendars")[1]

s = status(); check("calendars can be set up here", s["available"] and s["unset"] == ["training"], s)
check("a sign-in needs a sign-in to the app", http("POST", "/calendars/accounts", {}, session=False)[0] == 401)
c, r = http("POST", "/calendars/accounts", {}); check("a sign-in starts with a code", c == 200 and r["state"] == "pending" and r["user_code"] == "ABCD-1234", r)
account = r["id"]; connect = f"/calendars/accounts/{account}/connect"
time.sleep(1.1); c, r = http("GET", connect); check("it waits for the person", c == 200 and r["state"] == "pending", r)
M.signed_in = True; time.sleep(1.1)
c, r = http("GET", connect); check("signed in", c == 200 and r == {"id": account, "state": "connected", "address": OWNER}, r)
c, r = http("GET", f"/calendars/accounts/{account}/choices"); check("only her own calendars", r == {"items": [{"id": CALENDAR, "name": "Training"}]}, r)
c, r = http("PUT", "/calendars/training", {"account": account, "calendar_id": "other"}); check("another's calendar is refused", c == 400, r)
to = {"account": account, "calendar_id": CALENDAR}
c, r = http("PUT", "/calendars/training", to); check("a calendar is chosen, and is off", c == 200 and r["enabled"] is False and r["calendar_name"] == "Training", r)
first = session("First")
c, r = http("GET", "/calendars/training/preview"); item = r["items"][0]
check("the preview shows what would happen", c == 200 and item["action"] == "create" and item["would_email"] == [GUEST], r)
send = {"entity": "Session", "record": first, "expected_event": item["event"], **to}

if os.environ.get("CALENDAR_PUSH") == "off":
    s = status(); check("the screen says the app is not in use", s["production"] is False and "production" in s["calendars"][0]["reason"], s)
    c, r = http("PUT", "/calendars/training", {**to, "enabled": True}); check("it cannot be switched on", c == 409, r)
    c, r = http("POST", "/calendars/training/send", send); check("nor one event sent", c == 409, r)
    change(first, title="Changed"); session("Second"); time.sleep(8)
    check("nothing was written to the calendar", not M.writes, M.writes)
    print(f"\nall {passed} checks passed against {BASE}")
    sys.exit()

time.sleep(5); check("nothing is written while it is off", not M.writes and row(first) is None, M.writes)
c, r = http("POST", "/calendars/training/send", {**send, "expected_event": {**item["event"], "title": "Other"}}); check("an event that is not the one shown is refused", c == 409 and not M.writes, r)
c, r = http("POST", "/calendars/training/send", send); check("one event is sent as a test", c == 200 and r["state"] == "synced" and M.writes == [("POST", "First")], (r, M.writes))
event = M.events["ev+1"]
check("with its time, guest and note", event["start"] == {"dateTime": DAY + "T09:00:00.000", "timeZone": "Singapore Standard Time"} and event["attendees"][0]["emailAddress"]["address"] == GUEST
      and event["body"]["content"] == "Managed in Academy. Change it there, not here.", event)

second = session("Second")
c, r = http("PUT", "/calendars/training", {**to, "enabled": True}); check("switched on", c == 200 and r["enabled"], r)
wait("the others follow by themselves", state(second, "synced")); check("each once", M.writes == [("POST", "First"), ("POST", "Second")], M.writes)
change(second, title="Second, moved"); wait("a change follows", lambda: ("PATCH", "Second, moved") in M.writes)
wait("and is noted", state(second, "synced"))
change(first, status="CANCELLED"); wait("a cancelled session leaves the calendar", lambda: "ev+1" not in M.events and ("DELETE", "First") in M.writes)

M.writes.clear(); M.answers = [429]; busy = session("Busy")
wait("Microsoft is busy: tried again later", state(busy, "error"))
M.answers = ["drop"]; lost = session("Lost")
wait("an event whose answer was lost", lambda: ("POST", "Lost") in M.writes)

headers = {"Accept": "application/json, text/event-stream"}
c, r = http("POST", "/keys", {"name": "assistant", "scope": "owner"}); assert c in (200, 201), r
key = r.get("key") or r.get("token"); headers["Authorization"] = "Bearer " + key
def tool(name, args={}):
    r, data = http("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}, raw=True, session=False, prefix="", headers=headers)
    return data.decode()
got = tool("calendar_choices", {"account": account}); check("an assistant can list calendars", "Training" in got and "asking_calendar" not in got, got)
got = tool("calendar_set", {"name": "training", **to, "enabled": True}); check("but not switch one on", "screen_only" in got or "Settings > Calendars" in got, got)

wait("the lost one is found by its tag", state(lost, "synced"), 60); check("and was made once", M.writes.count(("POST", "Lost")) == 1, M.writes)
wait("the busy one came through", state(busy, "synced"), 90); check("once", [e["subject"] for e in M.events.values()].count("Busy") == 1, M.writes)

M.events["ev+2"]["attendees"].append({"emailAddress": {"address": "extra@example.net"}, "type": "optional"})
change(second, title="With an extra guest"); r = wait("an extra guest needs a decision", state(second, "attention"))
check("and nothing is changed until then", M.events["ev+2"]["subject"] == "Second, moved", M.events["ev+2"])
c, r = http("POST", f"/calendars/events/{r['id']}/resolve", {"action": "approve"}); check("approved", c == 200 and r["state"] == "synced" and len(M.events["ev+2"]["attendees"]) == 2, r)

M.refused = True; time.sleep(2.1); M.writes.clear()  # the access token has run out
change(busy, title="While signed out")
wait("a refused sign-in stops the calendar", lambda: status()["accounts"][0]["signed_in"] is False)
check("the admins are told", any(n["title"] == "Calendar sign-in stopped" for n in http("GET", "/notifications")[1]["items"]))
M.refused = False
c, r = http("POST", connect, {}); assert c == 200, r
M.user = "user-2"; time.sleep(1.1); c, r = http("GET", connect); check("another person cannot take it over", c == 409 and r["error"]["code"] == "different_user", r)
c, r = http("POST", connect, {}); M.user = "user-1"; time.sleep(1.1); c, r = http("GET", connect); check("the same one can", r["state"] == "connected", r)
wait("what waited is sent", lambda: M.writes == [("PATCH", "While signed out")])

c, r = http("PUT", "/calendars/training", {"enabled": False}); check("switched off", c == 200 and r["enabled"] is False, r)
M.writes.clear(); change(busy, title="Off"); time.sleep(5); check("then nothing is written", not M.writes, M.writes)
c, r = http("DELETE", f"/calendars/accounts/{account}", {}); check("removing the account asks first", c == 409 and r["error"]["code"] == "confirm_required", r)
if STATE:
    stored = [p.read_bytes() for p in STATE.rglob("*") if p.is_file()]
    check("no secret is stored in the clear", any(b"_connector_private" in b for b in stored) and not any(x in b for b in stored for x in (b"refresh-", b"device-1", b'"access_token"')))
c, r = http("DELETE", f"/calendars/accounts/{account}", {"confirm": True}); check("then it is gone, the events stay", c == 200 and r["removed"] and len(M.events) == 3, r)
print(f"\nall {passed} checks passed against {BASE}")
