#!/usr/bin/env python3
"""End-to-end test of reading and sending mail on the Cloudflare Worker build, against a
stand-in for Microsoft that this script runs itself. Nothing leaves this machine.
Usage: python3 scripts/worker-mail-smoke.py http://127.0.0.1:8787 <SETUP-CODE> <PORT> [STATE-DIR]
The workspace must be new, with BASEWRIGHT_SECRETS_KEY set, and
BASEWRIGHT_TEST_LOGIN_URL and BASEWRIGHT_TEST_GRAPH_URL at http://127.0.0.1:<PORT>,
BASEWRIGHT_PRODUCTION=1, and sign-in links with BASEWRIGHT_LINK_KEY, which this
script's environment has too. MAIL_SENDS=off in this script's environment: the
Worker has no BASEWRIGHT_PRODUCTION, and the only test is that nothing is sent.
STATE-DIR (wrangler's --persist-to): also check that no secret is stored in the clear."""
import base64, json, os, pathlib, sys, time, urllib.parse
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from basewright_env import basewright_env, link_token

BASE, SETUP_CODE, PORT = sys.argv[1].rstrip("/"), sys.argv[2], int(sys.argv[3])
STATE = pathlib.Path(sys.argv[4]) if len(sys.argv) > 4 else None
GRAPH = f"http://127.0.0.1:{PORT}"
SHARED, GROUP, SECRET = "shared@example.com", "team@example.com", "made-up-client-secret"
PDF = b"%PDF-1.4 a made-up file " * 4000
passed = 0

def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {str(detail)[:1500]}")
        sys.exit(1)
    passed += 1
    print(f"ok   {name}")

# ---- the stand-in

class Microsoft:
    signed_in = False
    refresh = "refresh-0"        # the only refresh token it accepts now
    refused = False
    throttle = 0
    broken = set()               # messages it cannot give now
    delta = {}                   # answers to a saved link
    messages = {}
    seen = []
    can_send = True              # the sign-in allows sending
    sent = []                    # what it took: (address, content type, body)
    answers = []                 # how it answers the next sends; then 202
    sent_items = []

def message(n, **more):
    m = {"id": f"m{n}", "subject": f"Mail {n}", "from": {"emailAddress": {"name": "Ann", "address": "ann@example.org"}},
         "toRecipients": [{"emailAddress": {"address": SHARED}}], "ccRecipients": [], "receivedDateTime": f"2026-12-0{1 + n // 10}T00:00:{n % 10:02}Z",
         "sentDateTime": "2026-12-01T00:00:00Z", "conversationId": f"c{n}", "internetMessageId": f"<{n}@example.org>", "webLink": "https://example.org/m",
         "hasAttachments": False, "parentFolderId": "fold-inbox", "bodyPreview": "Hi", "body": {"content": f"Hello {n}"}, "internetMessageHeaders": []}
    return {**m, **more}

M = Microsoft
M.messages = {f"m{n}": message(n) for n in range(23)}
M.messages["m3"]["hasAttachments"] = True
FILES = [{"@odata.type": "#microsoft.graph.fileAttachment", "id": "a1", "name": "quote.pdf", "contentType": "application/pdf", "size": len(PDF), "isInline": False},
         {"@odata.type": "#microsoft.graph.fileAttachment", "id": "a2", "name": "video.mov", "contentType": "video/quicktime", "size": 30_000_000, "isInline": False}]
POST = {"id": "p1", "body": {"contentType": "text", "content": "To the team"}, "from": {"emailAddress": {"name": "Bob", "address": "bob@example.org"}},
        "receivedDateTime": "2026-12-02T00:00:00Z", "hasAttachments": True, "conversationId": "gc1"}
THREAD = {"id": "t1", "topic": "Group mail", "lastDeliveredDateTime": "2026-12-02T00:00:00Z", "toRecipients": [], "ccRecipients": []}

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def out(self, status, body, headers=()):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        for k, v in headers: self.send_header(k, v)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"])).decode()
        if self.path.endswith("/sendMail"):
            return self.send_mail(urllib.parse.unquote(self.path), body)
        form = dict(urllib.parse.parse_qsl(body))
        M.seen.append(("POST", self.path, form))
        if self.path.endswith("/devicecode"):
            return self.out(200, {"device_code": "device-1", "user_code": "ABCD-1234", "verification_uri": "https://microsoft.com/devicelogin", "expires_in": 900, "interval": 1})
        token = {"token_type": "Bearer", "expires_in": 2, "access_token": "access"}
        kind = form["grant_type"]
        if kind == "client_credentials":
            return self.out(200, token) if form["client_secret"] == SECRET else self.out(401, {"error": "invalid_client", "error_codes": [7000215]})
        if kind == "refresh_token":
            if M.refused or form["refresh_token"] != M.refresh:
                return self.out(400, {"error": "invalid_grant", "error_codes": [50173]})
        elif not M.signed_in:
            return self.out(400, {"error": "authorization_pending"})
        M.refresh = "refresh-" + str(int(M.refresh.split("-")[1]) + 1)
        return self.out(200, {**token, "refresh_token": M.refresh, "scope": ("Mail.Send.Shared " if M.can_send else "") + "Mail.Read.Shared User.Read GroupMember.Read.All Group-Conversation.Read.All openid profile offline_access"})
    def send_mail(self, path, body):
        assert self.headers["Authorization"] == "Bearer access"
        M.sent.append((path.split("/")[2], self.headers["Content-Type"], body))
        answer = M.answers.pop(0) if M.answers else 202
        if answer in (202, "drop"):  # taken; "drop": the answer is lost
            tag = json.loads(body)["message"]["internetMessageHeaders"][0]["value"] if body.startswith("{") else \
                base64.b64decode(body).decode().split("X-Keelson-Send: ")[1].split("\r\n")[0]
            M.sent_items.append({"id": f"s{len(M.sent)}", "sentDateTime": "2026-12-28T00:00:00Z", "internetMessageId": f"<s{len(M.sent)}@example.com>",
                                 "internetMessageHeaders": [{"name": "X-Keelson-Send", "value": tag}]})
        if answer == "drop":
            self.close_connection = True
            return self.connection.close()
        self.out(answer, b"" if answer == 202 else {"error": {"code": "ErrorAccessDenied", "message": "Access is denied"}}, [("Retry-After", "1")] if answer == 429 else [])
    def do_GET(self):
        path, _, query = self.path.partition("?")
        path = urllib.parse.unquote(path)
        M.seen.append(("GET", path, query))
        if self.headers["Authorization"] != "Bearer access":
            return self.out(401, {"error": {"code": "InvalidAuthenticationToken"}})
        if M.throttle:
            M.throttle -= 1
            return self.out(429, {"error": {"code": "TooManyRequests"}}, [("Retry-After", "1")])
        if path == "/me":
            return self.out(200, {"displayName": "Jo", "mail": "jo@example.com"})
        if path == "/me/memberOf":
            return self.out(200, {"value": [{"id": "g1", "displayName": "Team", "mail": GROUP, "groupTypes": ["Unified"]}]})
        if path == "/groups":
            return self.out(200, {"value": [{"id": "g1"}] if GROUP in urllib.parse.unquote(query) else []})
        if path == "/groups/g1/conversations": return self.out(200, {"value": []})
        if path == "/groups/g1/threads": return self.out(200, {"value": [THREAD]})
        if path == "/groups/g1/threads/t1": return self.out(200, THREAD)
        if path == "/groups/g1/threads/t1/posts": return self.out(200, {"value": [POST]})
        if path == "/groups/g1/threads/t1/posts/p1": return self.out(200, {**POST, "attachments": [{"id": "ga", "name": "team.txt", "contentType": "text/plain", "size": 5, "isInline": False}]})
        if path == "/groups/g1/threads/t1/posts/p1/attachments/ga/$value": return self.out(200, b"hello")
        user = f"/users/{SHARED}/"
        if not path.startswith(user):
            return self.out(404, {"error": {"code": "ErrorInvalidUser"}})
        parts = path[len(user):].split("/")
        if parts[-1] == "delta":
            q = dict(urllib.parse.parse_qsl(query))
            link = lambda to: f"{GRAPH}{urllib.parse.quote(path)}?{to}"
            if "delta" in q:
                return self.out(200, {"value": M.delta.pop(parts[1], []), "@odata.deltaLink": link("delta=1")})
            if parts[1] != "inbox":
                return self.out(200, {"value": [], "@odata.deltaLink": link("delta=1")})
            # pages as large as asked for
            size = int(self.headers["Prefer"].split("maxpagesize=")[1])
            at = int(q.get("skip", 0)); ids = [f"m{n}" for n in range(23)]
            more = {"@odata.nextLink": link(f"skip={at + size}")} if at + size < len(ids) else {"@odata.deltaLink": link("delta=1")}
            return self.out(200, {"value": [{"id": i} for i in ids[at:at + size]], **more})
        if parts[:2] == ["mailFolders", "SentItems"] and "filter" in query:
            return self.out(200, {"value": M.sent_items})
        if parts[0] == "mailFolders":
            return self.out(200, {"value": [{"id": "m0"}]} if len(parts) == 3 else {"id": "fold-" + parts[1]})
        if parts[1] in M.broken: return self.out(500, {"error": {"code": "ErrorInternalServerError"}})
        if parts[1] not in M.messages: return self.out(404, {"error": {"code": "ErrorItemNotFound"}})
        if len(parts) == 2: return self.out(200, M.messages[parts[1]])
        if len(parts) == 3: return self.out(200, {"value": FILES})
        return self.out(200, {**FILES[0], "contentBytes": base64.b64encode(PDF).decode()})

class Server(ThreadingHTTPServer):
    daemon_threads = True
Thread(target=Server(("127.0.0.1", PORT), Handler).serve_forever, daemon=True).start()

# ---- the app

host = urllib.parse.urlparse(BASE).netloc
cookie = None
def http(method, path, body=None, raw=False, session=True):
    c = HTTPConnection(host, timeout=60)
    c.request(method, "/api/v1" + path, None if body is None else json.dumps(body), {"Content-Type": "application/json", **({"Cookie": cookie} if session and cookie else {})})
    r = c.getresponse(); data = r.read()
    if raw: return r, data
    return r.status, json.loads(data) if data else None

def wait(name, look, seconds=40):
    end = time.time() + seconds
    while time.time() < end:
        got = look()
        if got: break
        time.sleep(.3)
    check(name, got, http("GET", "/connectors")[1])
    return got

def status(entity="Mail"):
    c, r = http("GET", "/connectors"); assert c == 200, r
    return next(x for x in r["connectors"] if x["entity"] == entity)

def synced(name, after=None):
    return wait(name, lambda: (s := status()) and not s["running"] and s["last_run"] != after and s["last_run"] and s)

def sync():
    before = status()["last_run"]
    time.sleep(1.1)  # the last run's time is kept to the second
    c, r = http("POST", "/connectors/Mail/sync", {}); check("sync asked for", c == 200 and r["started"], r)
    return before

def mails(): return http("GET", "/records/Mail?limit=100")[1]["items"]

CONTRACT = """
app: { title: Mail test, timezone: "+08:00" }
roles:
  system: { title: System }
entities:
  Mail:
    source: { connector: microsoft365.mail, folders: [inbox, sent] }
    fields:
      subject: { type: text, from: subject }
      body: { type: text, from: text }
      sender: { type: email, from: from }
      at: { type: datetime, from: at }
      files: { type: file, multiple: true, from: attachments }
      file_names: { type: text, from: attachment_names }
      mailbox: { type: email, from: mailbox }
      removed: { type: bool, from: removed }
      message_id: { type: text, from: internet_message_id }
      seen: { type: text }
  OutgoingMail:
    send:
      connector: microsoft365.mail
      on: send
      results: { sent: Sent, failed: Failed, unknown: Unknown }
      recipients: { entity: Recipient, address: email, kind: kind }
    fields:
      stage: { type: enum, default: Draft, values: [Draft, Sending, Sent, Failed, Unknown] }
      mailbox: { type: email, to: from }
      subject: { type: text, to: subject }
      body: { type: text, to: text }
      files: { type: file, multiple: true, to: attachments }
      original: { type: ref, entity: Mail, to: reply_to }
      error: { type: text, from: error }
    lifecycle:
      field: stage
      initial: Draft
      lock_states: [Sending, Unknown]
      transitions:
        - { name: send, from: [Draft, Failed], to: Sending }
        - { name: sent, from: [Sending], to: Sent, roles: [connector] }
        - { name: failed, from: [Sending], to: Failed, roles: [connector] }
        - { name: unknown, from: [Sending], to: Unknown, roles: [connector] }
        - { name: found, from: [Unknown], to: Sent, roles: [connector] }
        - { name: not_found, from: [Unknown], to: Failed, roles: [connector] }
  Recipient:
    fields:
      mail: { type: ref, entity: OutgoingMail, required: true, part_of: true }
      email: { type: email }
      kind: { type: enum, values: [TO, CC] }
automations:
  mark:
    run_as: system
    when: { entity: Mail, created: true }
    do:
      - update: { set: { seen: "'yes'" } }
"""
r, _ = http("POST", "/auth/setup", {"name": "owner", "password": "correct horse battery", "setup_code": SETUP_CODE}, raw=True)
cookie = r.headers["Set-Cookie"].split(";")[0]
c, r = http("POST", "/workspace", {"template": "empty"}); assert c == 201, r
c, r = http("POST", "/changes", {"contract": CONTRACT, "summary": "Mail"}); check("a contract that reads mail is accepted", c == 201, r)
c, r = http("POST", f"/changes/{r['id']}/approve", {}); assert c == 200, r

TO = "customer@example.net"
APP = {"auth": "app", "tenant_id": "tenant-1", "client_id": "client-1", "client_secret": SECRET}
def outgoing(subject, **more):
    c, r = http("POST", "/records/OutgoingMail", {"mailbox": SHARED, "subject": subject, "body": "Hello", **more}); assert c == 201, r
    c, x = http("POST", "/records/Recipient", {"mail": r["id"], "kind": "TO", "email": TO}); assert c == 201, x
    c, x = http("PATCH", "/records/OutgoingMail/" + r["id"], {"stage": "Sending"}); assert c == 200, x
    return r["id"]
def ends(name, id, stage):
    return wait(name, lambda: (r := http("GET", "/records/OutgoingMail/" + id)[1])["stage"] == stage and r)
def attempts(id): return [x for x in http("GET", "/connectors/OutgoingMail/sends")[1]["items"] if x["record"] == id]

if os.environ.get("MAIL_SENDS") == "off":
    c, r = http("PUT", "/connectors/OutgoingMail/settings", {**APP, "mailboxes": [{"address": SHARED, "known_only": False}], "send_from": [SHARED]}); assert c == 200, r
    s = status("OutgoingMail"); check("the screen says it does not send yet", s["send_status"] == "not_set_up" and "not set up to send" in s["reason"], s)
    r = ends("an email from an app that is not in use yet fails", outgoing("Not yet"), "Failed")
    check("it says why, and nothing left", "not set up to send" in r["error"] and not M.sent, r)
    print(f"\nall {passed} checks passed against {BASE}")
    sys.exit()

s = status(); check("it can be set up here", s["syncs"] and s["reason"] == "not set up yet: sign in with Microsoft", s)
check("background jobs stay off", http("GET", "/meta")[1]["background_jobs"] is False)
for path in ("connect", "check", "sync"):
    check(f"{path} needs a sign-in to the app", http("POST", f"/connectors/Mail/{path}", {}, session=False)[0] == 401)

c, r = http("POST", "/connectors/Mail/connect", {}); check("a sign-in starts with a code", c == 200 and r["state"] == "waiting" and r["user_code"] == "ABCD-1234", r)
c, r = http("POST", "/connectors/Mail/connect", {}); check("the same code is given again", r["user_code"] == "ABCD-1234" and sum(p.endswith("/devicecode") for _, p, _ in M.seen) == 1, r)
time.sleep(2.5); check("it waits for the person", http("GET", "/connectors/Mail/connect")[1]["state"] == "waiting")
M.signed_in = True
wait("signed in", lambda: http("GET", "/connectors/Mail/connect")[1]["state"] == "connected")
s = status(); check("as whom", s["account"] == {"name": "Jo", "address": "jo@example.com"} and s["reason"] == "no mailbox chosen yet", s)
c, r = http("GET", "/connectors/Mail/mailboxes"); check("mailboxes to choose from", [x["address"] for x in r["choices"]] == ["jo@example.com", GROUP], r)
c, r = http("GET", "/connectors/Mail/mailboxes?verify=" + SHARED); check("a shared mailbox is checked", c == 200 and r["kind"] == "user", r)
c, r = http("PUT", "/connectors/Mail/settings", {"mailboxes": ["nobody@example.com"]}); check("one that is not there is refused", c == 422, r)
box = lambda a: {"address": a, "known_only": False}
c, r = http("PUT", "/connectors/Mail/settings", {"mailboxes": [box(SHARED), box(GROUP)], "start_date": "2026-12-01", "interval_minutes": 60, "enabled": True})
check("settings saved", c == 200 and r["entity"] == "Mail" and r["reason"] is None, r)

s = synced("the first sync ends")
check("every mail came in, over several pages", s["last_counts"]["created"] == 24 and s["totals"]["failed"] == 0, s)
rows = {m["subject"]: m for m in mails()}
check("one record each", len(rows) == 24 and rows["Mail 22"]["body"] == "Hello 22" and rows["Mail 0"]["sender"] == "ann@example.org", len(rows))
check("group mail too", rows["Group mail"]["mailbox"] == GROUP and rows["Group mail"]["sender"] == "bob@example.org", rows["Group mail"])
m = rows["Mail 3"]; check("a large attachment is only named", m["file_names"] == "quote.pdf, video.mov" and len(m["files"]) == 1, m)
fid = m["files"][0]["id"] if isinstance(m["files"][0], dict) else m["files"][0]
r, data = http("GET", "/files/" + fid, raw=True); check("the other is stored whole", r.status == 200 and data == PDF, (r.status, data[:200]))
wait("automations ran on the new mail", lambda: all(x["seen"] == "yes" for x in mails()))
check("the next sync is planned", s["next_run"] and s["reason"] is None, s)
check("two mailboxes read", all(b["last_success"] and not b["error"] for b in s["mailboxes"]), s["mailboxes"])

M.messages["m1"] = message(1, subject="Mail 1 changed"); M.messages["m50"] = message(50, receivedDateTime="2026-12-09T00:00:00Z"); del M.messages["m2"]
M.delta["inbox"] = [{"id": "m1"}, {"id": "m50"}, {"id": "m51"}, {"id": "m2", "@removed": {"reason": "deleted"}}]
M.messages["m51"] = message(51, receivedDateTime="2026-12-09T00:00:00Z", hasAttachments=True); M.broken = {"m51"}; M.throttle = 1
s = synced("a later sync reads only what changed", sync())
check("a new, a changed, a removed and a failed one", {k: s["last_counts"][k] for k in ("created", "updated", "removed", "failed")} == {"created": 1, "updated": 1, "removed": 1, "failed": 1}, s["last_counts"])
check("the failed one is listed", s["failed_count"] == 1 and "500" in s["failed_items"][0]["error"], s["failed_items"])
rows = {m["subject"]: m for m in mails()}; check("the removed one is kept and marked", rows["Mail 2"]["removed"] is True and "Mail 1 changed" in rows)
M.broken = set()
s = synced("the next sync tries it again", sync()); check("and it came in", s["failed_count"] == 0 and s["last_counts"]["created"] == 1, s)
c, r = http("POST", "/connectors/Mail/reread", {}); check("read all again", c == 200 and r["marked"] == 25, r)
s = synced("read again", sync()); check("without a change", s["rereading"] == 0 and s["last_counts"]["unchanged"] >= 25 and not any(s["last_counts"][k] for k in ("created", "updated", "removed", "failed")), s["last_counts"])
c, r = http("POST", "/connectors/Mail/check", {}); check("the connection is checked", r["ok"] and SHARED in r["message"], r)

M.refused = True
s = synced("a refused sign-in stops the sync", sync()); check("and says so", s["reconnect_needed"] and "the password was changed or reset" in s["last_error"], s)
c, r = http("GET", "/notifications"); check("the admins are told", any("sign in to Microsoft again" in n["title"] for n in r["items"]), r)
M.refused = False
c, r = http("POST", "/connectors/Mail/connect", {}); check("signing in again", c == 200 and r["state"] == "waiting", r)
before = s["last_run"]
wait("connected again", lambda: http("GET", "/connectors/Mail/connect")[1]["state"] == "connected")
s = synced("the sync goes on by itself", before); check("without an error", s["last_error"] is None and not s["reconnect_needed"], s)

c, r = http("PUT", "/connectors/Mail/settings", {"auth": "app", "tenant_id": "tenant-1", "client_id": "client-1", "client_secret": SECRET})
check("access approved by an admin, with the business's own app", c == 200 and r["auth"] == "app" and r["settings"]["client_secret_set"] and r["reason"] is None, r)
before = s["last_run"]; M.messages["m60"] = message(60, receivedDateTime="2026-12-09T00:00:00Z"); M.delta["inbox"] = [{"id": "m60"}]
c, r = http("POST", "/connectors/Mail/disconnect", {}); check("the personal sign-in is forgotten", c == 200, r)
wait("mail comes in without any person's sign-in", lambda: any(x["subject"] == "Mail 60" for x in mails()))
s = status(); check("both mailboxes", all(not b["error"] for b in s["mailboxes"]) and not s["connected"], s)
check("no secret is ever shown", SECRET not in json.dumps(http("GET", "/connectors")[1]))
if STATE:
    stored = [p.read_bytes() for p in STATE.rglob("*") if p.is_file()]
    check("no secret is stored in the clear", any(b"_connector_private" in b for b in stored) and not any(x in b for b in stored for x in (SECRET.encode(), b"refresh-", b"device-1")))

# ---- sending, with a person's own sign-in

M.signed_in = False
c, r = http("POST", "/connectors/OutgoingMail/connect", {}); check("a sign-in to send", c == 200 and r["state"] == "waiting", r)
M.signed_in = True
wait("signed in to send", lambda: http("GET", "/connectors/OutgoingMail/connect")[1]["state"] == "connected")
no = outgoing("Not chosen"); r = ends("an address that was not chosen is refused", no, "Failed")
check("nothing left", not M.sent, M.sent)
c, r = http("PUT", "/connectors/OutgoingMail/settings", {"mailboxes": [box(SHARED)], "send_from": [SHARED]}); check("addresses to send from", c == 200 and r["settings"]["send_from"] == [SHARED], r)
s = status("OutgoingMail"); check("ready to send", s["reason"] is None and s["send_status"] == "ready", s)

one = outgoing("First"); ends("an email is sent", one, "Sent")
box_, kind, body = M.sent[0]; m = json.loads(body)["message"]
check("once, from the shared mailbox, to the customer", len(M.sent) == 1 and box_ == SHARED and m["toRecipients"] == [{"emailAddress": {"address": TO}}] and m["subject"] == "First", M.sent)
c, r = http("GET", "/records/Mail?limit=100"); source = next(x for x in r["items"] if x["subject"] == "Mail 3")
M.sent.clear(); two = outgoing("Answer", original=source["id"]); ends("an answer is sent", two, "Sent")
mime = base64.b64decode(M.sent[0][2]).decode()
check("in its thread", M.sent[0][1] == "text/plain" and "In-Reply-To: <3@example.org>" in mime and "Subject: RE: Mail 3" in mime, mime[:600])

c = HTTPConnection(host, timeout=60); c.request("POST", "/api/v1/files", PDF, {"X-Filename": "price.pdf", "Content-Type": "application/pdf", "Cookie": cookie})
r = c.getresponse(); up = json.loads(r.read()); assert r.status == 201, up
M.sent.clear(); ends("an email with a file is sent", outgoing("With a file", files=[up["id"]]), "Sent")
a = json.loads(M.sent[0][2])["message"]["attachments"]; check("the file is whole", a[0]["name"] == "price.pdf" and base64.b64decode(a[0]["contentBytes"]) == PDF, a[0]["name"])
M.sent.clear(); M.answers = ["drop"]; lost = outgoing("Answer lost"); ends("an email whose answer was lost is found in Sent Items", lost, "Sent")
check("and was sent once", len(M.sent) == 1 and len(attempts(lost)) == 1, attempts(lost))
M.sent.clear(); M.answers = [503]; busy = outgoing("Busy")
wait("Microsoft is busy: a second try is planned", lambda: len(attempts(busy)) == 2 and len(M.sent) == 1)
M.sent.clear(); M.answers = [403]; denied = outgoing("Denied"); r = ends("a refused email fails", denied, "Failed")
check("with the reason", len(M.sent) == 1 and r["error"], r)

M.refused = True; M.sent.clear(); time.sleep(2.1)  # the access token has run out
off = outgoing("Signed out"); ends("a lost sign-in fails the email", off, "Failed")
wait("the admins are told", lambda: any(n["title"] == "Email sending stopped" for n in http("GET", "/notifications")[1]["items"]))
check("nothing left", not M.sent)
s = status("OutgoingMail"); check("and the screen says so", s["send_status"] != "ready", s)
M.refused = False
c, r = http("POST", "/connectors/OutgoingMail/connect", {}); check("signing in to send again", c == 200, r)
ends("the email then leaves by itself", off, "Sent"); check("once", [json.loads(x[2])["message"]["subject"] for x in M.sent if x[2].startswith("{")].count("Signed out") == 1, M.sent)

# ---- sending, with access approved by an admin

M.refused = True; M.sent.clear(); time.sleep(2.1)
off = outgoing("Before the switch"); ends("the sign-in is lost once more", off, "Failed"); M.refused = False
c, r = http("PUT", "/connectors/OutgoingMail/settings", {**APP, "mailboxes": [{"address": SHARED, "known_only": False}], "send_from": [SHARED]}); check("sending with the business's own app", c == 200 and r["auth"] == "app", r)
check("nobody is asked to sign in any more", r["send_status"] == "ready" and r["reason"] is None and not r["reconnect_needed"], r)
ends("what the lost sign-in stopped leaves by itself", off, "Sent"); check("and once", len(M.sent) == 1, M.sent)
c, r = http("POST", "/connectors/OutgoingMail/disconnect", {}); check("the sign-in to send is forgotten", c == 200, r)
M.sent.clear(); own = outgoing("By the app"); ends("an email is sent without any person's sign-in", own, "Sent"); check("once", len(M.sent) == 1)

# ---- paused by the trusted site

def pause(on):
    t = link_token(basewright_env("LINK_KEY"), BASE, "pause", int(time.time()), paused=on)
    return http("POST", "/auth/link/pause", {"t": t}, session=False)

M.answers = [503]; waiting = outgoing("Waiting")  # its second try falls due while the app is paused
wait("an email waits for its second try", lambda: len(attempts(waiting)) == 2)
c, r = pause(True); check("the app is paused", c == 200 and r == {"applied": True, "paused": True}, r)
M.sent.clear(); held = outgoing("Held")
M.messages["m70"] = message(70, receivedDateTime="2026-12-09T00:00:00Z"); M.delta["inbox"] = [{"id": "m70"}]
c, r = http("POST", "/connectors/Mail/sync", {}); check("people can still ask for a sync", c == 200, r)
asked = len(M.seen); time.sleep(65)
check("nothing is read or sent for over a minute", len(M.seen) == asked and not M.sent, (M.seen[asked:], M.sent))
check("the email waits", http("GET", "/records/OutgoingMail/" + held)[1]["stage"] == "Sending")
c, r = pause(False); check("the app goes on", c == 200 and r == {"applied": True, "paused": False}, r)
for x in (held, waiting): ends("an email that waited leaves by itself", x, "Sent")
left = [json.loads(x[2])["message"]["subject"] for x in M.sent]
check("each once", left.count("Held") == left.count("Waiting") == 1 and len(set(left)) == len(left), left)
wait("the mail that came meanwhile is read, and its automation runs", lambda: any(x["subject"] == "Mail 70" and x["seen"] == "yes" for x in mails()))

c, r = http("PUT", "/connectors/Mail/settings", {"enabled": False}); check("turned off", r["reason"] == "turned off" and r["next_run"] is None, r)
c, r = http("POST", "/connectors/Mail/sync", {}); check("then nothing syncs", c == 409, r)
print(f"\nall {passed} checks passed against {BASE}")
