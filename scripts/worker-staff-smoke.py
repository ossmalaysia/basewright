#!/usr/bin/env python3
"""End-to-end test of digital employees on the Cloudflare Worker build, in Cloudflare's
local runtime, against stand-ins for the model providers that this script runs itself.
Nothing leaves this machine.
Usage, from crates/basewright-worker after `worker-build --release`:
  python3 ../../scripts/worker-staff-smoke.py <wrangler> [PORT]
It starts and stops wrangler itself: one test ends the server in the middle of a task."""
import base64, hashlib, json, os, pathlib, re, signal, sqlite3, subprocess, sys, tempfile, time, urllib.parse
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Thread

WRANGLER, PORT = sys.argv[1], int(sys.argv[2]) if len(sys.argv) > 2 else 8790
KEY = "sk-made-up-key-4711"
WORK = pathlib.Path(tempfile.mkdtemp(prefix="staff-smoke-"))
STATE, LOG = WORK / "state", WORK / "wrangler.log"
CONFIG = pathlib.Path("wrangler.staff.toml")
passed = 0

def check(name, cond, detail=""):
    global passed
    if not cond:
        print(f"FAIL {name} {str(detail)[:1500]}")
        print(LOG.read_text()[-3000:])
        sys.exit(1)
    passed += 1
    print(f"ok   {name}")

# ---- the stand-ins: OpenAI's wire at /v1, Anthropic's at the root

class Model:
    script = []      # what it answers next: ("say", text), ("call", tool, args), ("fail", status, body), ("hold",)
    seen = []        # (path, headers, body)
    held = Event()   # a request is being held
    go = Event()     # lets it go

class Plan:
    n, refresh, nonce, lasts, forms = 0, None, None, 3600, []

def reply(openai, what):
    usage = {"prompt_tokens": 100, "completion_tokens": 10} if openai else {"input_tokens": 100, "output_tokens": 10}
    text, call = (what[1], None) if what[0] == "say" else (None, what)
    if openai:
        m = {"content": text}
        if call: m["tool_calls"] = [{"id": f"c{len(Model.seen)}", "type": "function", "function": {"name": call[1], "arguments": json.dumps(call[2])}}]
        return {"choices": [{"finish_reason": "tool_calls" if call else "stop", "message": m}], "usage": usage}
    content = [{"type": "tool_use", "id": f"t{len(Model.seen)}", "name": call[1], "input": call[2]}] if call else [{"type": "text", "text": text}]
    return {"stop_reason": "tool_use" if call else "end_turn", "content": content, "usage": usage}

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass
    def out(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def token(self):
        form = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers["Content-Length"])).decode()))
        Plan.forms.append(form)
        if form["grant_type"] == "refresh_token" and form["refresh_token"] != Plan.refresh:
            return self.out(400, {"error": "invalid_grant"})
        Plan.n += 1; Plan.refresh = f"plan-refresh-{Plan.n}"
        claims = {"iss": "https://auth.openai.com", "aud": form["client_id"], "nonce": Plan.nonce, "exp": int(time.time()) + 600, "email": "jo@example.com"}
        part = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
        self.out(200, {"access_token": f"plan-access-{Plan.n}", "refresh_token": Plan.refresh, "id_token": f"e30.{part}.c2ln", "expires_in": Plan.lasts, "scope": "openid email chatgpt.tokens.use.direct"})
    def plan(self, what):
        events = [{"type": "response.created"}]
        if what[0] == "fail": events.append({"type": "response.failed", "response": {"error": {"code": what[1], "message": "limit"}}})
        else:
            item = {"type": "message", "content": [{"type": "output_text", "text": what[1]}]} if what[0] == "say" else \
                {"type": "function_call", "call_id": f"p{len(Model.seen)}", "namespace": "app", "name": what[1], "arguments": json.dumps(what[2])}
            events += [{"type": "response.output_item.done", "item": item}, {"type": "response.completed", "response": {"model": "plan-1", "output": [item], "usage": {"input_tokens": 50, "output_tokens": 5}}}]
        data = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()
        self.send_response(200); self.send_header("Content-Type", "text/event-stream"); self.send_header("Content-Length", str(len(data))); self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if self.path == "/plan/models":
            return self.out(200, {"models": [{"slug": "plan-1", "display_name": "Plan 1", "visibility": "list"}, {"slug": "secret", "visibility": "hide"}]})
        Model.seen.append((self.path, dict(self.headers), None))
        self.out(200, {"data": [{"id": "stand-in-2"}, {"id": "stand-in-1"}]})
    def do_POST(self):
        if self.path == "/api/accounts/oauth/token": return self.token()
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        Model.seen.append((self.path, dict(self.headers), body))
        what = Model.script.pop(0) if Model.script else ("say", "Nothing to do.")
        try:
            if what[0] == "hold":
                Model.held.set(); Model.go.wait(60); Model.go.clear()
                what = what[1]
            if self.path == "/plan/responses":
                return self.plan(what)
            if what[0] == "fail":
                return self.out(what[1], what[2])
            self.out(200, reply(self.path.startswith("/v1/chat"), what))
        except (BrokenPipeError, ConnectionResetError):
            pass

class Server(ThreadingHTTPServer):
    daemon_threads = True
    def handle_error(self, *a): pass  # a caller that went away
stand_in = Server(("127.0.0.1", 0), Handler)
MODEL = f"http://127.0.0.1:{stand_in.server_port}"
Thread(target=stand_in.serve_forever, daemon=True).start()

# ---- the server

BASE = CONFIG.with_name("wrangler.toml").read_text()
BASE = re.sub(r"^\[build\]\n.*?\n\n", "", BASE, flags=re.S | re.M)
def start(secrets_key=True):
    global server
    CONFIG.write_text(BASE + '\n[[r2_buckets]]\nbinding = "FILES"\nbucket_name = "basewright-files-ci"\n\n[vars]\nBASEWRIGHT_SETUP_CODE = "STAFF-TEST"\n'
                      + f'BASEWRIGHT_CHATGPT_SIGNIN = "1"\nBASEWRIGHT_TEST_CHATGPT_AUTH_URL = "{MODEL}"\nBASEWRIGHT_TEST_CHATGPT_API_URL = "{MODEL}/plan"\n'
                      + ('BASEWRIGHT_SECRETS_KEY = "made-up-secrets-key-for-this-test-only"\n' if secrets_key else ""))
    server = subprocess.Popen([WRANGLER, "dev", "-c", str(CONFIG), "--port", str(PORT), "--inspector-port", str(PORT + 1000), "--ip", "127.0.0.1", "--persist-to", str(STATE)],
                              stdout=LOG.open("a"), stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, start_new_session=True, env={**os.environ, "CI": "1", "WRANGLER_SEND_METRICS": "false"})
    for _ in range(120):
        try:
            c = HTTPConnection("127.0.0.1", PORT, timeout=5); c.request("GET", "/healthz")
            if c.getresponse().status == 200: return
        except OSError: pass
        time.sleep(.5)
    check("the server starts", False)

def stop():
    # all at once, as when the object's machine goes away
    try: os.killpg(server.pid, signal.SIGKILL)
    except ProcessLookupError: pass
    server.wait()

cookies = {}
def http(method, path, body=None, who="owner", data=None, headers=None):
    c = HTTPConnection("127.0.0.1", PORT, timeout=60)
    h = {"Content-Type": "application/json", **({"Cookie": cookies[who]} if who in cookies else {}), **(headers or {})}
    c.request(method, "/api/v1" + path, data if data is not None else None if body is None else json.dumps(body), h)
    r = c.getresponse(); text = r.read()
    if path in ("/auth/setup", "/auth/login") and r.status < 300: cookies[who] = r.headers["Set-Cookie"].split(";")[0]
    return r.status, json.loads(text) if text else None

def wait(name, look, seconds=30):
    end = time.time() + seconds
    while time.time() < end:
        got = look()
        if got: break
        time.sleep(.2)
    check(name, got, (http("GET", "/agents/runs")[1], Model.seen[-1:]))
    return got

def run(id): return http("GET", f"/agents/runs/{id}")[1]
def ends(name, id, status="done"): return wait(name, lambda: (r := run(id))["status"] == status and r)
def task(text):
    c, r = http("POST", "/agents/employees/joey/runs", {"task": text}); assert c == 201, r
    return r["id"]
def tickets(): return http("GET", "/records/Ticket?limit=100")[1]["items"]
def runs(origin): return [r for r in http("GET", "/agents/runs?limit=100")[1]["items"] if r["origin"] == origin]

CONTRACT = """
app: { title: Staff test, timezone: "+08:00" }
roles:
  clerk: { title: Clerk }
entities:
  Ticket:
    fields:
      title: { type: text, required: true }
      note: { type: text }
      papers: { type: file, multiple: true }
    access:
      - { roles: [clerk], allow: [read, create, update] }
  Order:
    fields:
      title: { type: text }
    access:
      - { roles: [clerk], allow: [read, create, update] }
"""
try:
    # ---- without a key to protect secrets with
    start(secrets_key=False)
    c, r = http("POST", "/auth/setup", {"name": "owner", "password": "correct horse battery", "setup_code": "STAFF-TEST"}); assert c < 300, r
    c, r = http("POST", "/workspace", {"template": "empty"}); assert c == 201, r
    c, r = http("POST", "/changes", {"contract": CONTRACT, "summary": "Tickets"}); assert c == 201, r
    c, r = http("POST", f"/changes/{r['id']}/approve", {}); assert c == 200, r
    c, r = http("GET", "/meta"); check("the app says it has digital employees", r["employees"] is True and r["background_jobs"] is False, r)
    OPENAI = {"mode": "api", "kind": "openai", "base_url": MODEL + "/v1", "model": "stand-in-1", "api_key": KEY}
    c, r = http("PUT", "/agents/providers/main", OPENAI)
    check("an API key is refused while nothing protects it", c == 409 and r["error"]["code"] == "no_secrets_key" and "BASEWRIGHT_SECRETS_KEY" in r["error"]["message"], r)
    stop(); start()

    # ---- the provider
    c, r = http("GET", "/agents"); check("only API providers are offered", c == 200 and r["modes"] == ["api"], r)
    c, r = http("PUT", "/agents/providers/cli", {"mode": "claude_code"}); check("a command line is refused", c == 422 and r["error"]["code"] == "mode_unavailable", r)
    c, r = http("PUT", "/agents/providers/main", OPENAI); check("a provider with an API key", c == 200, r)
    c, r = http("POST", "/agents/providers/main/check", {}); check("the check asks the model", c == 200 and r["ok"] and len(Model.seen) == 1, r)
    check("with the key", Model.seen[0][0] == "/v1/chat/completions" and {k.lower(): v for k, v in Model.seen[0][1].items()}["authorization"] == f"Bearer {KEY}", Model.seen)
    Model.seen.clear()
    for _ in range(2):
        c, r = http("GET", "/agents/providers/main/models"); check("the provider's models", [m["id"] for m in r["models"]] == ["stand-in-1", "stand-in-2"] and r["source"] == "provider", r)
    check("asked for once, then remembered", len(Model.seen) == 1, Model.seen)
    Model.script = [("fail", 401, {"error": {"message": f"Incorrect API key provided: {KEY}"}})]
    c, r = http("POST", "/agents/providers/main/check", {}); check("a refused key is said plainly, without the key", r["ok"] is False and "refused the key (401)" in r["error"] and KEY not in json.dumps(r), r)

    # ---- tasks
    c, r = http("PUT", "/agents/employees/joey", {"title": "Joey", "manager": "owner", "provider": "main", "roles": ["clerk"], "instructions": "Keep tickets tidy."}); check("an employee", c == 200, r)
    Model.seen.clear(); Model.script = [("call", "create_record", {"entity": "Ticket", "data": {"title": "Printer"}}), ("say", "I opened it.")]
    began = time.time(); r = ends("a task is worked through", task("Open a ticket for the printer")); took = time.time() - began
    check("soon", took < 8, took)
    check("with its tools and its answer", r["result"] == "I opened it." and [t["title"] for t in tickets()] == ["Printer"] and r["tokens_in"] == 200, r)
    check("the tool's result went back to the model", Model.seen[1][2]["messages"][-1]["role"] == "tool", Model.seen[-1])

    c, up = http("POST", "/files", data=b"The code word is heron.", headers={"X-Filename": "note.txt", "Content-Type": "text/plain"}); assert c == 201, up
    c, r = http("POST", "/records/Ticket", {"title": "Papers", "papers": [up["id"]]}); assert c == 201, r
    stop(); start()  # so the file is only in R2
    Model.seen.clear(); Model.script = [("call", "read_file", {"id": up["id"]}), ("say", "Read.")]
    ends("a task that reads a file", task("Read the note")); check("the model got what the file says", "heron" in json.dumps(Model.seen[-1][2]["messages"][-1]), Model.seen[-1])

    Model.script = [("call", "ask_manager", {"question": "Refund or credit?"})]
    id = task("Answer the refund request"); ends("it asks its manager and waits", id, "waiting")
    c, r = http("GET", "/agents/questions"); q = r["items"][0]; check("the manager sees the question", q["question"] == "Refund or credit?", r)
    Model.script = [("say", "Offered credit.")]; Model.seen.clear()
    c, r = http("POST", f"/agents/questions/{q['id']}/answer", {"answer": "Store credit.", "remember": True}); assert c == 200, r
    ends("and goes on with the answer", id); check("which the model was given", "Store credit." in json.dumps(Model.seen[0][2]["messages"][-1]), Model.seen)

    Model.script = [("fail", 500, {"error": {"message": "down"}})]
    id = task("Fails"); r = ends("a provider that is down fails the task", id, "failed"); check("with the reason", "500" in r["problem"], r)
    Model.script = [("say", "Second try.")]
    c, r = http("POST", f"/agents/runs/{id}/retry", {}); assert c == 201, r
    ends("which can be tried again", r["id"])

    # ---- while a model thinks
    Model.held.clear(); Model.script = [("hold", ("say", "Slow."))]
    id = task("Think"); check("a model that takes its time", Model.held.wait(20))
    began = time.time(); c, r = http("POST", "/records/Order", {"title": "Meanwhile"}); check("holds nobody up", c == 201 and time.time() - began < 2, r)
    check("and the task shows as running", run(id)["status"] == "running")
    Model.go.set(); ends("until it answers", id)
    Model.held.clear(); Model.script = [("hold", ("call", "create_record", {"entity": "Order", "data": {"title": "Never"}}))]
    id = task("Stop me"); assert Model.held.wait(20)
    c, r = http("POST", f"/agents/runs/{id}/stop", {}); check("a person can stop it", c == 200, r)
    Model.go.set(); time.sleep(2); r = run(id)
    check("its late answer does nothing", r["status"] == "stopped" and "Never" not in json.dumps(http("GET", "/records/Order")[1]), r)

    # ---- chat
    Model.script = [("say", "Good morning.")]
    c, r = http("POST", "/agents/employees/joey/chat", {"message": "Hello", "new": True}); check("a message to it", c == 200, r)
    wait("is answered", lambda: "Good morning." in json.dumps(http("GET", "/agents/employees/joey/chat")[1]))

    # ---- jobs
    c, r = http("POST", "/agents/employees/joey/jobs", {"kind": "watch", "entity": "Order", "event": "created", "task": "Look at this order"}); check("a job for new records", c == 201, r)
    c, r = http("POST", "/agents/employees/joey/jobs", {"kind": "schedule", "every_minutes": 60, "task": "Chase tickets"}); check("a job on a schedule", c == 201, r)
    Model.script = [("call", "create_record", {"entity": "Order", "data": {"title": "Its own"}}), ("say", "Looked.")]
    c, order = http("POST", "/records/Order", {"title": "Wake up"}); assert c == 201, order
    r = wait("a new record wakes it", lambda: [x for x in runs("watch") if x["status"] == "done"])
    time.sleep(3); check("once, and its own record does not", len(runs("watch")) == 1, runs("watch"))

    # ---- the server ends in the middle of a task
    Model.held.clear(); Model.script = [("call", "create_record", {"entity": "Ticket", "data": {"title": "Before the end"}}), ("hold", ("say", "Lost."))]
    id = task("Survive"); check("a task is under way", Model.held.wait(20))
    stop(); Model.go.set()
    # the schedule's hour passes meanwhile
    db = next(p for p in STATE.rglob("*.sqlite") if "metadata" not in p.name and "Workspace" in str(p))
    with sqlite3.connect(db) as s:
        by = {r[0] for r in s.execute("SELECT actor || '/' || surface FROM _audit WHERE entity = 'Ticket' AND action = 'create'")}
        check("its records are in its own name", by == {"joey/agent", "owner/ui"}, by)
        s.execute("UPDATE _agent_jobs SET next_due = 1 WHERE kind = 'schedule'")
    s.close()
    Model.script = [("say", "Finished."), ("say", "Chased.")]
    start()
    ends("it is finished after a restart", id); check("nothing was done twice", [t["title"] for t in tickets()].count("Before the end") == 1, tickets())
    wait("the job on a schedule ran", lambda: [x for x in runs("schedule") if x["status"] == "done"])
    time.sleep(2); check("once", len(runs("schedule")) == 1, runs("schedule"))

    # ---- the other wire
    c, r = http("PUT", "/agents/providers/claude", {"mode": "api", "kind": "anthropic", "base_url": MODEL, "model": "stand-in", "api_key": KEY}); assert c == 200, r
    c, r = http("PUT", "/agents/employees/joey", {"provider": "claude"}); assert c == 200, r
    Model.seen.clear(); Model.script = [("call", "list_records", {"entity": "Ticket"}), ("say", "Two kinds.")]
    ends("a task with the other kind of provider", task("Count")); check("at its own address", {s[0] for s in Model.seen} == {"/v1/messages"}, Model.seen)

    # ---- a person's own ChatGPT plan
    C = "/agents/chatgpt"
    check("the app says a ChatGPT plan can be used", http("GET", "/meta")[1]["chatgpt"] is True)
    def sign_in():
        c, r = http("POST", C + "/start", {}); assert c == 200, r
        q = dict(urllib.parse.parse_qsl(urllib.parse.urlparse(r["url"]).query)); Plan.nonce = q["nonce"]
        return q, f"http://127.0.0.1:1455/auth/callback?code=code-1&client_id=oaiapp_1&state={q['state']}"
    q, address = sign_in(); check("the first sign-in registers this server", q["client_id"] == "dynamic_agent_client" and q["ext_agent_host_id"].startswith("urn:uuid:") and q["agent_name_hint"] == "Basewright", q)
    c, r = http("POST", C + "/finish", {"address": address.replace(q["state"], "other")}); check("the address of another sign-in is refused", c == 422 and not Plan.forms, r)
    c, r = http("POST", C + "/finish", {"address": address}); check("signed in with ChatGPT", c == 200 and r["signed_in"] and r["on"] and not r["tasks"] and r["email"] == "jo@example.com", r)
    check("the code was used once, with its proof", len(Plan.forms) == 1 and Plan.forms[0]["client_id"] == "oaiapp_1" and
          base64.urlsafe_b64encode(hashlib.sha256(Plan.forms[0]["code_verifier"].encode()).digest()).decode().rstrip("=") == q["code_challenge"], Plan.forms)
    c, r = http("POST", C + "/finish", {"address": address}); check("the address works once", c == 409, r)
    c, r = http("GET", C + "/models"); check("the plan's models", [m["id"] for m in r["models"]] == ["plan-1"], r)
    c, r = http("PUT", C, {"model": "plan-1"}); assert c == 200, r
    def say(text):
        c, r = http("POST", "/agents/employees/joey/chat", {"message": text, "new": True}); assert c == 200, r
    def chat(): return http("GET", "/agents/employees/joey/chat")[1]
    Model.seen.clear(); Model.script = [("call", "list_records", {"entity": "Ticket"}), ("say", "On your plan.")]
    say("What is open?"); wait("a chat runs on the plan", lambda: "On your plan." in json.dumps(chat()))
    a, b = Model.seen[0], Model.seen[-1]
    check("at OpenAI's own address, with the person's token", {s[0] for s in Model.seen} == {"/plan/responses"} and {k.lower(): v for k, v in a[1].items()}["authorization"] == "Bearer plan-access-1", Model.seen)
    check("as the plan wants it", a[2]["store"] is False and a[2]["stream"] is True and a[2]["model"] == "plan-1" and a[2]["tools"][0]["type"] == "namespace" and "max_output_tokens" not in a[2], a)
    check("with the tool's result", [i["type"] for i in b[2]["input"]][-2:] == ["function_call", "function_call_output"], b)
    check("and says so", "ChatGPT" in json.dumps(chat()), chat())
    Model.seen.clear(); Model.script = [("say", "On the key.")]; ends("a task does not, without the person's yes", task("Count")); check("it uses the app's key", Model.seen[0][0] == "/v1/messages", Model.seen)
    http("PUT", C, {"tasks": True}); Model.seen.clear(); Model.script = [("say", "On the plan.")]; ends("with it, a task does too", task("Count")); check("through the plan", Model.seen[0][0] == "/plan/responses", Model.seen)
    Model.seen.clear(); Model.script = [("say", "Looked.")]; before = len(runs("watch")); http("POST", "/records/Order", {"title": "For the job"})
    wait("a job still works", lambda: len([x for x in runs("watch") if x["status"] == "done"]) > before); check("and never uses a person's plan", {s[0] for s in Model.seen} == {"/v1/messages"}, Model.seen)
    Model.script = [("fail", "subscription_sharing_usage_limit_exceeded")]; id = task("Too much"); r = ends("a plan at its limit fails the task", id, "failed"); check("and says so", "reached its limit" in r["problem"], r)
    Plan.lasts = 1; q, address = sign_in(); check("signing in again keeps the registration", q["client_id"] == "oaiapp_1" and "agent_name_hint" not in q, q)
    c, r = http("POST", C + "/finish", {"address": address}); assert c == 200 and r["tasks"], r
    Plan.lasts = 3600; Plan.forms.clear(); Model.seen.clear(); ends("a token that ran out is renewed", task("Later")); check("once", [f["grant_type"] for f in Plan.forms] == ["refresh_token"] and "plan-access-3" in json.dumps(Model.seen[0][1]), (Plan.forms, Model.seen))
    everything = json.dumps([http("GET", p)[1] for p in (C, "/agents", "/agents/runs", "/meta")]); check("no token is ever shown", "plan-access" not in everything and "plan-refresh" not in everything)
    Plan.lasts = 1; q, address = sign_in(); http("POST", C + "/finish", {"address": address}); Plan.refresh = "revoked"
    Model.seen.clear(); r = ends("a sign-in that was revoked fails the task", task("Gone"), "failed"); check("asks to sign in again, and does not use the app's key", "Sign in again" in r["problem"] and not Model.seen, r)
    check("the page says it ended", http("GET", C)[1]["ended"] is True)
    c, r = http("DELETE", C); check("signed out", c == 200 and not r["signed_in"], r)
    Model.script = [("say", "Back on the key.")]; ends("then the app's key is used again", task("Back"))

    # ---- the key stays where it is
    everything = json.dumps([http("GET", p)[1] for p in ("/agents", "/agents/employees/joey", "/agents/runs", "/meta")])
    check("the key is never shown", KEY not in everything)
    c, r = http("PUT", "/agents/employees/joey", {"enabled": False}); assert c == 200, r
    Model.seen.clear(); http("POST", "/records/Order", {"title": "Nobody looks"}); time.sleep(3)
    check("a paused employee does nothing", not Model.seen, Model.seen)
    c, r = http("DELETE", "/agents/providers/main"); check("a provider is removed", c == 200, r)
finally:
    stop()
    CONFIG.unlink(missing_ok=True)
stored = [p.read_bytes() for p in STATE.rglob("*") if p.is_file()]
check("nor stored in the clear", any(b"_agent_private" in b for b in stored) and not any(x in b for b in stored for x in (KEY.encode(), b"plan-access", b"plan-refresh")))
check("no error in the log", not re.search(r"basewright: (?!no admin account yet)", LOG.read_text()), LOG.read_text()[-2000:])
print(f"\nall {passed} checks passed")
