"""Run the embedded app with the official MCP Apps host in a sandboxed iframe.

npm install --prefix /tmp/mcp-sdk @modelcontextprotocol/ext-apps@1.7.5 @modelcontextprotocol/sdk@1 esbuild
python3 scripts/mcp-apps-smoke.py [path/to/keelson]
Requires Playwright for Python and Chromium. Set MCP_SDK_DIR to change the npm
prefix and KEELSON_SCREENSHOTS for optional local chat preview captures.
"""

import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug/keelson"
SDK = Path(os.environ.get("MCP_SDK_DIR", "/tmp/mcp-sdk")).resolve()
OUTPUT = os.environ.get("KEELSON_SCREENSHOTS")
PASSWORD = secrets.token_urlsafe(24)

# The surrounding chat is a local illustration. Everything inside the frame
# comes from resources/read, with tools/call routed to a real Keelson session.
HOST = """
import { AppBridge, PostMessageTransport } from '@modelcontextprotocol/ext-apps/app-bridge';
window.mount = async ({html,tool,args,result,theme,interactive}) => {
  const frame = document.querySelector("iframe");
  const bridge = new AppBridge(null, {name:'Local test',version:'1'},
    interactive ? {serverTools:{}} : {}, {hostContext:interactive ? {theme,toolInfo:{tool}} : {theme}});
  bridge.oninitialized = async () => {
    await bridge.sendToolInput({arguments:args});
    await bridge.sendToolResult(result);
  };
  bridge.onsizechange = ({height}) => { frame.style.height = height + 'px'; };
  if (interactive) bridge.oncalltool = async params => {
    const response = await fetch('/mcp',{method:'POST',headers:{'Content-Type':'application/json'},
      body:JSON.stringify({jsonrpc:'2.0',id:1,method:'tools/call',params})});
    const {result,error} = await response.json();
    if (error) throw Error(error.message);
    return result;
  };
  await bridge.connect(new PostMessageTransport(frame.contentWindow,frame.contentWindow));
  frame.srcdoc = html;
  window.bridge = bridge;
};
"""
CHAT = """<!doctype html><style>
body{margin:0;background:#faf9f6;color:#34312d;font:15px system-ui}
main{max-width:740px;margin:auto;padding:22px}
small{display:block;color:#726d64;font:12px system-ui;margin-bottom:22px}
p{margin:0 0 22px auto;background:#efede8;padding:12px 16px;border-radius:17px;width:fit-content}
iframe{border:1px solid #dedbd4;border-radius:15px;width:100%;display:block;box-sizing:border-box}
</style><main><small>Claude-style preview  /  Local MCP Apps test</small><p></p>
<iframe title="Keelson" sandbox="allow-scripts"></iframe></main>"""


def post(api, path, data):
    r = api.post("/api/v1/" + path, data=data)
    assert r.ok, (path, r.text())
    return r.json()


def mcp(api, method, params):
    r = api.post("/mcp", data={"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    assert r.ok and "result" in r.json(), r.text()[:500]
    return r.json()["result"]


def patch(api, entity, record, **data):
    r = api.patch("/api/v1/records/" + entity + "/" + record["id"], data=data)
    assert r.ok, r.text()
    return r.json()


@contextmanager
def workspace(browser, template):
    with tempfile.TemporaryDirectory() as wd, socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        sock.close()
        shutil.copy(ROOT / "templates" / template / "contract.yaml", Path(wd) / "contract.yaml")
        env = {k: v for k, v in os.environ.items() if not k.startswith("KEELSON") and k != "DATABASE_URL"}
        proc = subprocess.Popen(
            [BIN, "serve", "--host", "127.0.0.1", "--port", str(port)],
            cwd=wd,
            env=env,
            stdout=subprocess.DEVNULL,
        )
        try:
            for _ in range(200):
                if proc.poll() is not None:
                    raise RuntimeError("server failed")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            url = f"http://127.0.0.1:{port}"
            ctx = browser.new_context(base_url=url, viewport={"width": 800, "height": 780})
            post(ctx.request, "auth/setup", {"name": "admin", "password": PASSWORD})
            yield ctx, url
            ctx.close()
        finally:
            proc.terminate()
            proc.wait(timeout=20)


class Preview:
    def __init__(self, ctx, bundle):
        self.api = ctx.request
        self.page = ctx.new_page()
        self.errors = []
        self.calls = []
        self.page.on("pageerror", lambda err: self.errors.append(str(err)))
        self.page.route("**/test-host", lambda route: route.fulfill(content_type="text/html", body=CHAT))
        self.page.on(
            "request",
            lambda req: (
                self.calls.append(req.post_data_json["params"]["name"]) if req.url.endswith("/mcp") else None
            ),
        )
        self.bundle = bundle
        tools = mcp(self.api, "tools/list", {})["tools"]
        self.tools = {t["name"]: t for t in tools}
        self.uri = self.tools["list_records"]["_meta"]["ui"]["resourceUri"]
        self.resource = mcp(self.api, "resources/read", {"uri": self.uri})["contents"][0]
        assert self.resource["mimeType"] == "text/html;profile=mcp-app"
        assert self.resource["_meta"]["ui"]["csp"]["connectDomains"] == []

    def call(self, name, args):
        self.calls.append(name)
        return mcp(self.api, "tools/call", {"name": name, "arguments": args})

    def show(self, prompt, name, args, theme="light", interactive=True):
        tool = self.tools[name]
        assert tool["_meta"]["ui"]["resourceUri"] == self.uri
        result = self.call(name, args)
        assert not result["isError"], result
        assert json.loads(result["content"][0]["text"]) == result["structuredContent"]
        if not interactive:
            # A minimal host may pass only the text content and tool arguments.
            result = {"content": result["content"]}
        self.page.goto("/test-host")
        self.page.locator("p").evaluate("(p, text) => p.textContent=text", prompt)
        self.page.add_script_tag(content=self.bundle)
        self.page.evaluate(
            "x => mount(x)",
            {
                "html": self.resource["text"],
                "tool": tool,
                "result": result,
                "args": args,
                "theme": theme,
                "interactive": interactive,
            },
        )
        self.frame = self.page.frame_locator("iframe")
        expect(self.frame.locator("h1")).to_be_visible(timeout=6000)
        expect(self.frame.locator("html")).to_have_attribute("data-theme", theme)
        assert not self.errors, self.errors
        return json.loads(result["content"][0]["text"])

    def click(self, name):
        self.frame.get_by_role("button", name=name, exact=True).first.click(timeout=15000)

    def capture(self, name):
        self.page.wait_for_timeout(150)
        assert not self.errors, self.errors
        assert self.frame.locator("body").evaluate("b=>b.scrollWidth<=b.clientWidth")
        assert self.page.locator("iframe").bounding_box()["height"] > 160
        if OUTPUT:
            Path(OUTPUT).mkdir(parents=True, exist_ok=True)
            self.page.locator("main").screenshot(path=Path(OUTPUT) / ("mcp-" + name + ".png"))


def crm(ctx, bundle):
    ui = Preview(ctx, bundle)
    api = ctx.request
    titles = [
        "Warehouse refresh",
        "Regional rollout",
        "Field service pilot",
        "Annual support",
        "Store expansion",
        "Partner onboarding",
    ]
    for i, title in enumerate(titles):
        co = post(
            api,
            "records/Company",
            {
                "name": [
                    "Cedar Works",
                    "Penang Studio",
                    "Kota Labs",
                    "Bay Logistics",
                    "Orchid Retail",
                    "Permai Foods",
                ][i]
            },
        )
        deal = post(
            api,
            "records/Deal",
            {"company": co["id"], "title": title, "amount": [72000, 18400, 9400, 32000, 48200, 15000][i]},
        )
        if i in [0, 2, 4, 5]:
            patch(api, "Deal", deal, stage="Qualified")
        if i == 5:
            patch(api, "Deal", deal, stage="Proposal")
    args = {"entity": "Deal", "fields": ["title", "stage", "company", "amount"], "labels": True, "limit": 5}
    rows = ui.show("Show me my sales opportunities and their value.", "list_records", args)
    ui.capture("records")
    ui.page.evaluate("() => window.bridge.setHostContext({theme:'dark'})")
    expect(ui.frame.locator("html")).to_have_attribute("data-theme", "dark")
    ui.page.evaluate("() => window.bridge.setHostContext({theme:'light'})")
    expect(ui.frame.locator("html")).to_have_attribute("data-theme", "light")
    first = rows["items"][0]
    ui.frame.locator("[type=search]").fill(first["title"])
    expect(ui.frame.locator("tbody tr")).to_have_count(1)
    ui.click(first["title"])
    expect(ui.frame.locator("h1")).to_have_text(first["title"])
    ui.click("Edit field")
    ui.frame.locator("select").first.select_option("amount")
    ui.frame.locator("input[type=number]").fill("31250")
    ui.click("Review changes")
    assert "update_record" not in ui.calls
    ui.capture("review")
    ui.click("Confirm")
    expect(ui.frame.locator("#status")).to_contain_text("Saved")
    assert ui.calls.count("update_record") == 1
    ui.click("Edit field")
    ui.frame.locator("select").first.select_option("amount")
    ui.frame.locator("input[type=number]").fill("49000")
    ui.click("Review changes")
    patch(api, "Deal", first, probability=35)
    ui.click("Confirm")
    expect(ui.frame.locator("#status")).to_contain_text("changed by someone else")
    assert api.get("/api/v1/records/Deal/" + first["id"]).json()["amount"] == 31250
    ui.click("Back")
    ui.click("Next page")
    expect(ui.frame.locator("tbody tr")).to_have_count(1)
    ui.show(
        "How many deals are in each stage?",
        "summarize",
        {"entity": "Deal", "group_by": ["stage"], "measures": {"deals": "count()", "value": "sum(amount)"}},
    )
    expect(ui.frame.locator("body")).to_contain_text("MYR 31,250.00")
    ui.capture("summary")
    post(api, "records/Company", {"name": "<img src=x onerror=alert(1)>"})
    ui.show("Search for img", "search_records", {"q": "img"}, theme="dark", interactive=False)
    expect(ui.frame.locator("body")).to_contain_text("<img")
    assert not ui.frame.locator("img,button").count()
    print("CRM passed: sandbox, paging, filter, details, confirmed edit, summary, safe text, read-only host")


def hr(browser, ctx, url, bundle):
    admin = ctx.request
    department = post(admin, "records/Department", {"name": "Operations"})
    people = {}
    for name, role in [("maya", "manager"), ("amir", "employee")]:
        post(admin, "users", {"name": name, "password": PASSWORD, "role": "use"})
        post(admin, "users/" + name + "/roles", {"roles": [role]})
        people[name] = browser.new_context(base_url=url, viewport={"width": 800, "height": 780})
        post(people[name].request, "auth/login", {"name": name, "password": PASSWORD})
    staff = people["amir"].request
    emp = post(
        admin,
        "records/Employee",
        {
            "name": "Amir Rahman",
            "login": "amir",
            "manager": "maya",
            "department": department["id"],
            "work_email": "amir@example.org",
            "joined_on": "2025-01-01",
            "job_title": "Coordinator",
            "hr_note": "Confidential",
        },
    )
    patch(admin, "Employee", emp, status="Active")
    balance = post(admin, "records/LeaveBalance", {"employee": emp["id"], "allowance": 20, "year": "2026"})
    for day in [2, 9, 16]:
        record = post(
            staff,
            "records/LeaveRequest",
            {"balance": balance["id"], "starts_on": f"2026-12-{day:02}", "ends_on": f"2026-12-{day + 1:02}"},
        )
        patch(staff, "LeaveRequest", record, status="Pending")
    ui = Preview(people["maya"], bundle)
    result = ui.call("get_record", {"entity": "Employee", "id": emp["id"]})
    assert not result["isError"] and "hr_note" not in str(result) and "Confidential" not in str(result)
    assert "editable" not in str(result["_meta"])
    assert ui.call("update_record", {"entity": "Employee", "id": emp["id"], "data": {"name": "Denied"}})[
        "isError"
    ]
    prompt = "Which requests need my approval?"
    inbox = ui.show(prompt, "my_pending_approvals", {})
    assert len(inbox["items"]) == 3, inbox
    ui.capture("inbox")
    ui.click("Review")
    expect(ui.frame.locator("dl")).to_contain_text("Amir Rahman")
    ui.capture("approval")
    ui.click("Approve")
    assert ui.calls.count("update_record") == 1
    ui.click("Confirm")
    expect(ui.frame.locator("#status")).to_contain_text("Saved")
    expect(ui.frame.locator(".row")).to_have_count(2)
    ui.click("Review")
    ui.click("Decline")
    ui.frame.locator("textarea").fill("Please coordinate coverage first.")
    ui.click("Review changes")
    ui.click("Confirm")
    expect(ui.frame.locator("#status")).to_contain_text("Saved")
    expect(ui.frame.locator(".row")).to_have_count(1)
    ui.click("Review")
    ui.click("Approve")
    patch(staff, "LeaveRequest", inbox["items"][2], status="Withdrawn")
    ui.click("Confirm")
    expect(ui.frame.locator("#status")).to_contain_text("Withdrawn and can no longer be changed")
    assert ui.calls.count("update_record") == 4
    ui.page.set_viewport_size({"width": 390, "height": 844})
    ui.show(
        "Show approved leave in December.",
        "run_view",
        {"name": "leave_calendar", "from": "2026-12-01", "to": "2026-12-31"},
        theme="dark",
    )
    expect(ui.frame.locator(".row")).to_have_count(1)
    ui.capture("calendar-mobile")
    ui.show("How many people are in each department?", "run_view", {"name": "headcount"})
    ui.click("Operations")
    expect(ui.frame.locator("h1")).to_have_text("Matching records")
    ui.frame.locator(".row button").first.click()
    expect(ui.frame.locator("h1")).to_have_text("Amir Rahman")
    assert not ui.frame.get_by_text("Edit field").count()
    for person in people.values():
        person.close()
    print(
        "HR passed: scoped fields, denied write, approval, decline with input, stale version, mobile agenda and drill-down"
    )


with sync_playwright() as pw:
    bundle = subprocess.check_output(
        [SDK / "node_modules/.bin/esbuild", "--bundle", "--platform=browser", "--log-level=error"],
        input=HOST,
        text=True,
        cwd=SDK,
    )
    expect.set_options(timeout=15000)
    browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
    with workspace(browser, "crm") as (ctx, url):
        crm(ctx, bundle)
    with workspace(browser, "hr") as (ctx, url):
        hr(browser, ctx, url, bundle)
    browser.close()
