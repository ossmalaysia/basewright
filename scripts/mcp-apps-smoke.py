"""Run the embedded app with the official MCP Apps host in a sandboxed iframe.

npm install --prefix /tmp/mcp-sdk @modelcontextprotocol/ext-apps@1.7.5 @modelcontextprotocol/sdk@1 esbuild
python3 scripts/mcp-apps-smoke.py [path/to/basewright]
Requires Playwright for Python and Chromium. Set MCP_SDK_DIR to change the npm
prefix and BASEWRIGHT_SCREENSHOTS for optional local chat preview captures.
"""

from basewright_env import basewright_env, clean_engine_environment
import importlib.util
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
BIN = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug/basewright"
SDK = Path(os.environ.get("MCP_SDK_DIR", "/tmp/mcp-sdk")).resolve()
OUTPUT = basewright_env("SCREENSHOTS")
PASSWORD = secrets.token_urlsafe(24)

# The surrounding chat is a local illustration. Everything inside the frame
# comes from resources/read, with tools/call routed to a real Basewright session.
HOST = """
import { AppBridge, PostMessageTransport, getToolUiResourceUri, RESOURCE_MIME_TYPE } from '@modelcontextprotocol/ext-apps/app-bridge';
async function call(method,params){
  const response = await fetch('/mcp',{method:'POST',headers:{'Content-Type':'application/json'},
    body:JSON.stringify({jsonrpc:'2.0',id:1,method,params})});
  const {result,error} = await response.json();
  if (error) throw Error(error.message);
  return result;
}
window.mount = async ({tool,args,result,theme,interactive}) => {
  const uri = getToolUiResourceUri(tool);
  if (!uri) throw Error('No app resource for '+tool.name);
  const {contents:[resource]} = await call('resources/read',{uri});
  if(resource.uri!==uri || resource.mimeType!==RESOURCE_MIME_TYPE || !resource.text
    || resource._meta.ui.csp.connectDomains.length) throw Error('Unexpected app resource');
  const frame = document.querySelector("iframe");
  const bridge = new AppBridge(null, {name:'Local test',version:'1'},
    interactive ? {serverTools:{},downloadFile:{},message:{text:{}},updateModelContext:{text:{}}} : {}, {hostContext:interactive ? {theme,availableDisplayModes:['inline','fullscreen'],toolInfo:{tool},containerDimensions:{height:innerWidth>=1024?800:640}} : {theme}});
  if(interactive)bridge.ondownloadfile=async ({contents})=>{window.download=contents[0].resource;return {}};
  if(interactive)bridge.onrequestdisplaymode=async ({mode})=>{window.displayMode=mode;return {mode}};
  window.messages=[]; window.contexts=[];
  if(interactive){
    bridge.onmessage=async params=>{window.messages.push(params);return {isError:!!window.decline}};
    bridge.onupdatemodelcontext=async params=>{window.contexts.push(params);return {}};
  }
  bridge.oninitialized = async () => {
    await bridge.sendToolInput({arguments:args});
    await bridge.sendToolResult(result);
  };
  bridge.onsizechange = ({height}) => { frame.style.height = height + 'px'; };
  if (interactive) bridge.oncalltool = params => call('tools/call',params);
  await bridge.connect(new PostMessageTransport(frame.contentWindow,frame.contentWindow));
  frame.srcdoc = resource.text;
  window.bridge = bridge;
};
"""
CHAT = """<!doctype html><style>
body{margin:0;background:#faf9f6;color:#34312d;font:15px system-ui}
main{max-width:740px;margin:auto;padding:22px}
small{display:block;color:#726d64;font:12px system-ui;margin-bottom:22px}
p{margin:0 0 22px auto;background:#efede8;padding:12px 16px;border-radius:17px;width:fit-content}
iframe{border:1px solid #dedbd4;border-radius:15px;width:100%;display:block;box-sizing:border-box}
@media(min-width:1024px){main{max-width:1230px}}
</style><main><small>Claude-style preview  /  Local MCP Apps test</small><p></p>
<iframe title="Basewright" sandbox="allow-scripts"></iframe></main>"""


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
def workspace(browser, template, contract=None, seed=None):
    with tempfile.TemporaryDirectory() as wd, socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
        sock.close()
        if contract:
            (Path(wd) / "contract.yaml").write_text(contract)
        else:
            shutil.copy(ROOT / "templates" / template / "contract.yaml", Path(wd) / "contract.yaml")
        env = clean_engine_environment()
        proc = subprocess.Popen(
            [BIN, "serve", "--host", "127.0.0.1", "--port", str(port)],
            cwd=wd,
            env=env,
            stdout=subprocess.DEVNULL,
        )
        try:
            for _ in range(900):
                if proc.poll() is not None:
                    raise RuntimeError("server failed")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            url = f"http://127.0.0.1:{port}"
            ctx = browser.new_context(base_url=url, viewport={"width": 800, "height": 780})
            if seed:
                seed(ctx.request, PASSWORD)
            else:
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
                self.calls.append(req.post_data_json["params"].get("name", req.post_data_json["method"])) if req.url.endswith("/mcp") else None
            ),
        )
        self.bundle = bundle
        tools = mcp(self.api, "tools/list", {})["tools"]
        self.tools = {t["name"]: t for t in tools}

    def call(self, name, args):
        self.calls.append(name)
        return mcp(self.api, "tools/call", {"name": name, "arguments": args})

    def show(self, prompt, name, args, theme="light", interactive=True, legacy=False, expected_theme=None):
        workspace = name == "open_workspace"
        if not workspace:
            # The read tools show nothing by themselves; show_card draws their answer.
            assert "resourceUri" not in str(self.tools[name].get("_meta")), name
            name, args = "show_card", {"tool": name, "arguments": args}
        tool = self.tools[name]
        result = self.call(name, args)
        assert not result["isError"], result
        assert json.loads(result["content"][0]["text"]) == result["structuredContent"]
        if not interactive:
            # A minimal host may pass only the text content and tool arguments.
            result = {"content": result["content"]}
        if legacy:
            # Simulate a bridge retaining only the older link and text result.
            tool = {**tool, "name": "connector__" + name, "_meta": {"ui/resourceUri": tool["_meta"]["ui/resourceUri"]}}
            result = {"content": result["content"]}
        self.page.goto("/test-host")
        self.page.locator("p").evaluate("(p, text) => p.textContent=text", prompt)
        self.page.add_script_tag(content=self.bundle)
        self.page.evaluate(
            "x => mount(x)",
            {
                "tool": tool,
                "result": result,
                "args": args,
                "theme": theme,
                "interactive": interactive,
            },
        )
        self.frame = self.page.frame_locator("iframe")
        expect(
            self.frame.locator("#destination" if interactive and workspace else "#answer h1")
        ).to_be_visible(timeout=10000)
        expect(self.frame.locator("html")).to_have_attribute("data-theme", expected_theme or theme)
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


    def app_tool(self, name, error=False, **args):
        result = self.page.evaluate("params => bridge.callTool(params)", {"name": name, "arguments": args})
        assert bool(result.get("isError")) == error, (name, result)
        return result["content"][0]["text"] if error else json.loads(result["content"][0]["text"])


def assistant(ui, lead):
    ui.page.set_viewport_size({"width": 1350, "height": 970})
    ui.show("Open the sales workspace.", "open_workspace", {"page":"overview"})
    f = ui.frame
    expect(f.locator(".workspace-overview")).to_be_visible()
    expect(f.locator("#side")).to_be_visible()
    tools = ui.page.evaluate("async () => (await bridge.listTools({})).tools.map(t=>t.name)")
    assert set(tools) == {"navigate","get_selection","filter","refresh","select_record","prefill_form"}
    app = ui.app_tool
    app("delete_record", error=True)
    app("navigate", page="records", entity="Missing", error=True)
    app("navigate", page="records", entity="Deal", layout="board")
    ui.capture("chat-board")
    app("filter", filters={"stage":"Qualified"})
    assert app("get_selection")["total"] == 3
    expect(f.locator(".record-board .lane-card")).to_have_count(3)
    ui.page.locator("p").evaluate("p=>p.textContent='Show qualified deals on this board.'")
    ui.capture("ai-board")
    app("filter", layout="grid", filters={})
    for i in [0, 1]:
        f.locator(".edit-grid input[type=checkbox]").nth(i).check()
    assert app("get_selection")["selected_count"] == 2
    ui.click("Ask AI")
    ui.click("Compare")
    expect(f.locator("#ai-request")).to_contain_text("Selected records")
    assert "3. " not in f.get_by_label("Data to share").input_value()
    ui.page.locator("p").evaluate("p=>p.textContent='Compare the selected deals.'")
    ui.capture("ai-compare")
    ui.click("Cancel")
    app("filter", q="Regional", layout="table")
    assert app("refresh")["total"] == 1
    current = app("select_record", id=lead["id"])
    assert current["id"] == lead["id"] and "title" in current["editable_fields"], current
    ui.click("Ask AI")
    ui.click("Draft email")
    ui.page.wait_for_timeout(200)
    assert not ui.page.evaluate("window.contexts.length || window.messages.length")
    f.get_by_role("switch", name="Share selection with chat").click()
    ui.page.wait_for_function("window.contexts.length === 1")
    assert lead["id"] in str(ui.page.evaluate("window.contexts")) and lead["title"] not in str(ui.page.evaluate("window.contexts"))
    ui.page.locator("p").evaluate("p=>p.textContent='Open the regional rollout deal.'")
    ui.capture("ai-email")
    data = f.get_by_label("Data to share")
    assert lead["title"] in data.input_value()
    data.fill("Deal · "+lead["title"])
    app("refresh",error=True)
    ui.page.evaluate("window.decline=true")
    ui.click("Send to chat")
    expect(f.locator("#ai-request")).to_contain_text("declined")
    ui.page.evaluate("window.decline=false")
    ui.click("Send to chat")
    expect(f.locator("#ai-request")).to_have_count(0)
    msg=ui.page.evaluate("window.messages.at(-1)")
    assert msg["role"]=="user" and "Draft an email" in str(msg) and lead["title"] in str(msg) and "18400" not in str(msg)
    app("prefill_form",values={"title":"Must not apply","stage":"Won"},error=True)
    assert not app("get_selection")["unsaved"]
    draft = app("prefill_form",values={"title":"Regional rollout · review"})
    assert not draft["saved"] and draft["unsaved"]
    app("refresh",error=True)
    app("navigate",page="overview",error=True)
    assert ui.call("get_record", {"entity":"Deal","id":lead["id"]})["structuredContent"]["title"]==lead["title"]
    ui.page.locator("p").evaluate("p=>p.textContent='Add a review note to the title. Leave it unsaved.'")
    ui.capture("ai-draft")
    ui.click("Discard")
    app("navigate",page="new",entity="Task")
    app("prefill_form",values={"subject":"Schedule a project review","priority":"High"})
    expect(f.get_by_label("Subject",exact=False).first).to_have_value("Schedule a project review")
    assert "create_record" not in ui.calls and "update_record" not in ui.calls
    ui.page.set_viewport_size({"width": 390, "height": 844})
    ui.show("Draft a follow-up for this deal.", "open_workspace", {"entity":"Deal","id":lead["id"]})
    expect(ui.frame.locator(".record-header")).to_be_visible()
    ui.click("Ask AI")
    ui.frame.locator('select[aria-label="AI actions"]').select_option("Draft email")
    ui.capture("ai-mobile")
    ui.page.set_viewport_size({"width": 800, "height": 780})
    print("App tools, selection, message review, denied messages, draft protection and mobile passed")


def crm(ctx, bundle):
    ui = Preview(ctx, bundle)
    api = ctx.request
    for args, legacy in [({"page": "overview"}, False), ({}, True)]:
        start = len(ui.calls)
        ui.show("Open my workspace.", "open_workspace", args, legacy=legacy)
        expect(ui.frame.locator(".workspace-overview")).to_be_visible()
        assert "resources/read" in ui.calls[start:] and "workspace_read" in ui.calls[start:]
        ui.capture("overview")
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
            {
                "company": co["id"],
                "title": title,
                "close_date": f"2027-01-{11 + i:02}",
                "amount": [72000, 18400, 9400, 32000, 48200, 15000][i],
            },
        )
        if i == 1:
            lead = deal
        if i in [0, 2, 4, 5]:
            patch(api, "Deal", deal, stage="Qualified")
        if i == 5:
            patch(api, "Deal", deal, stage="Proposal")
    # The shared navigation and record header work outside chat as well.
    standalone = ctx.new_page()
    standalone.set_viewport_size({"width": 1230, "height": 800})
    standalone.goto("/#/Deal")
    expect(standalone.locator("#side")).to_be_visible()
    expect(standalone.locator("#main")).to_contain_text(lead["title"])
    standalone.get_by_label("Layout", exact=True).select_option("board")
    expect(standalone.locator(".record-board .lane-card")).to_have_count(6)
    expect(standalone.get_by_role("button", name="Ask AI")).to_have_count(0)
    if OUTPUT:
        standalone.screenshot(path=Path(OUTPUT) / "mcp-standalone.png")
    standalone.close()
    assistant(ui, lead)
    ui.show("Group my deals by sales stage.", "open_workspace", {"entity": "Deal", "layout": "board"})
    f = ui.frame
    expect(f.locator(".record-board .lane-card")).to_have_count(6)
    ui.capture("board")
    f.locator(".lane-card").first.click()
    expect(f.locator(".record-header")).to_be_visible()
    ui.capture("detail")
    f.locator("#bar").get_by_role("button", name="Back").click()
    picker = f.get_by_label("Layout", exact=True)
    for view, selector in [
        ("table", "tbody tr"),
        ("cards", ".record-cards .rc"),
        ("timeline", ".record-timeline .lane-card"),
        ("grid", ".edit-grid tbody tr"),
    ]:
        picker.select_option(view)
        expect(f.locator("#main " + selector)).to_have_count(6)
    checks = f.locator(".edit-grid input[type=checkbox]")
    for i in range(2):
        checks.nth(i).check()
    f.get_by_label("Field", exact=True).select_option("probability")
    ui.click("Edit · 2")
    f.locator("[role=dialog] input[type=number]").fill("41")
    ui.click("Review changes")
    ui.page.locator("p").evaluate("p=>p.textContent='Review changes to the selected deals.'")
    ui.capture("bulk")
    ui.click("Save")
    expect(f.locator(".edit-grid tbody")).to_contain_text("41")
    assert ui.calls.count("batch_records") == 1
    assert api.get("/api/v1/records/Deal/" + deal["id"]).json()["probability"] == 41
    f.locator("#destination").select_option("#/Company")
    f.get_by_role("link", name="New", exact=True).click()
    f.locator("#main input[type=text]").first.fill("Southport Trading")
    ui.click("Create")
    expect(f.locator(".record-header")).to_contain_text("Southport Trading")
    ui.click("More actions")
    f.get_by_text("Duplicate", exact=True).filter(visible=True).first.click()
    expect(f.locator("#main input[type=text]").first).to_have_value("Southport Trading")
    f.locator("#main input[type=text]").first.fill("Another branch")
    ui.click("Create")
    expect(f.locator(".record-header")).to_contain_text("Another branch")
    ui.click("More actions")
    f.get_by_text("Delete", exact=True).filter(visible=True).first.click()
    f.locator("[role=dialog]").get_by_text("Delete", exact=True).click()
    expect(f.locator("#main")).to_contain_text("Southport Trading")
    assert ui.calls.count("delete_record") == 1
    f.locator("#bar select[aria-label=Language]").select_option("ms")
    expect(f.locator("html")).to_have_attribute("lang", "ms")
    expect(f.locator("#bar .ask-ai")).to_have_text("Tanya AI")
    f.locator("#bar .commands select").select_option("zh-CN")
    expect(f.locator("html")).to_have_attribute("lang", "zh-CN")
    expect(f.locator("#bar .ask-ai")).to_have_text("询问 AI")
    assert not ui.errors, ui.errors
    print("Shared components passed on CRM")
    args = {"entity": "Deal", "fields": ["title", "stage", "company", "amount"], "labels": True, "limit": 5}
    rows = ui.show("Show me my sales opportunities and their value.", "list_records", args)
    ui.capture("records")
    ui.page.evaluate("() => window.bridge.setHostContext({theme:'dark'})")
    expect(ui.frame.locator("html")).to_have_attribute("data-theme", "dark")
    ui.page.evaluate("() => window.bridge.setHostContext({theme:'light'})")
    expect(ui.frame.locator("html")).to_have_attribute("data-theme", "light")
    first = rows["items"][0]
    ui.click("Workspace")
    expect(ui.frame.locator("#main")).to_contain_text(first["title"])
    ui.frame.locator("#bar").get_by_role("button", name="Close", exact=True).click()
    ui.frame.locator("#answer [type=search]").fill(first["title"])
    expect(ui.frame.locator("tbody tr")).to_have_count(1)
    ui.click(first["title"])
    expect(ui.frame.locator("#answer h1")).to_have_text(first["title"])
    ui.click("Edit field")
    ui.frame.locator("#answer select").first.select_option("amount")
    ui.frame.locator("#answer input[type=number]").fill("31250")
    ui.click("Review changes")
    assert "update_record" not in ui.calls
    ui.capture("review")
    ui.click("Confirm")
    expect(ui.frame.locator("#status")).to_contain_text("Saved")
    assert ui.calls.count("update_record") == 1
    ui.click("Edit field")
    ui.frame.locator("#answer select").first.select_option("amount")
    ui.frame.locator("#answer input[type=number]").fill("49000")
    ui.click("Review changes")
    patch(api, "Deal", first, probability=35)
    ui.click("Confirm")
    expect(ui.frame.locator("#status")).to_contain_text("changed by someone else")
    assert api.get("/api/v1/records/Deal/" + first["id"]).json()["amount"] == 31250
    ui.click("Back")
    ui.frame.locator("#answer [type=search]").fill("")
    ui.click("Next page")
    expect(ui.frame.locator("tbody tr")).to_have_count(1)
    ui.show(
        "How many deals are in each stage?",
        "summarize",
        {"entity": "Deal", "group_by": ["stage"], "measures": {"deals": "count()", "value": "sum(amount)"}},
    )
    expect(ui.frame.locator("body")).to_contain_text("MYR 31,250.00")
    ui.capture("summary")
    ui.click("Ask AI")
    expect(ui.frame.locator("#ai-request")).to_contain_text("Report")
    assert "deals" in ui.frame.get_by_label("Data to share").input_value()
    ui.click("Cancel")
    post(api, "records/Company", {"name": "<img src=x onerror=alert(1)>"})
    ui.show("Search for img", "search_records", {"q": "img"}, theme="dark", interactive=False)
    expect(ui.frame.get_by_role("button",name="Ask AI")).to_have_count(0)
    expect(ui.frame.locator("body")).to_contain_text("<img")
    assert not ui.frame.locator("img,button").count()
    ui.page.set_viewport_size({"width": 390, "height": 844})
    ui.show(
        "Review the regional rollout and my pipeline.", "open_workspace", {"entity": "Deal", "id": lead["id"]}
    )
    f = ui.frame
    for label, mode in [("Full screen", "fullscreen"), ("Exit full screen", "inline")]:
        ui.click(label)
        ui.page.wait_for_function("mode=>window.displayMode===mode", arg=mode)
    before = ui.calls.count("update_record")
    ui.click("Qualify")
    expect(f.locator("[role=dialog]")).to_contain_text("Qualified")
    assert ui.calls.count("update_record") == before
    f.locator("[role=dialog]").get_by_role("button", name="Qualify").click()
    expect(f.locator(".record-header")).to_contain_text("Qualified")
    assert ui.calls.count("update_record") == before + 1
    ui.click("Search")
    f.locator("#pal input").fill("Regional rollout")
    expect(f.locator("#palres")).to_contain_text("Regional rollout")
    f.locator("#pal input").press("Escape")
    f.locator("#destination").select_option("#/Deal")
    expect(f.locator("#main")).to_contain_text("Regional rollout")
    ui.click("Theme")
    f.get_by_role("menuitem", name="Dark").click()
    expect(f.get_by_role("button",name="Theme",exact=True)).to_be_enabled()
    expect(f.locator("html")).to_have_attribute("data-theme", "dark")
    ui.capture("mobile-workspace")
    ui.show("Reopen without initial metadata.", "open_workspace", {}, legacy=True, expected_theme="dark")
    ui.page.set_viewport_size({"width":1350,"height":970})
    ui.show("Open deals again.", "open_workspace", {"entity":"Deal","layout":"board"}, expected_theme="dark")
    expect(ui.frame.locator(".record-board")).to_be_visible()
    ui.page.evaluate("() => window.bridge.setHostContext({theme:'light'})")
    expect(ui.frame.locator("html")).to_have_attribute("data-theme", "dark")
    ui.capture("remembered-theme")
    ui.click("Theme")
    ui.capture("theme-menu")
    ui.frame.get_by_role("menuitem",name="Follow chat").click()
    expect(ui.frame.get_by_role("button",name="Theme",exact=True)).to_be_enabled()
    expect(ui.frame.locator("html")).to_have_attribute("data-theme", "light")
    print("CRM passed: sandbox, paging, filter, details, confirmed edit, summary, safe text, read-only host")


def dashboard(ctx, bundle):
    ui = Preview(ctx, bundle)
    prompt = "Show the owner dashboard."
    args = {"name": boards.BOARD}
    data = ui.show(prompt, "run_view", args)
    f = ui.frame
    chart = f.locator("#answer .dashboard-grid .chart-ring svg").first
    expect(chart).to_be_visible()
    expect(f.locator("#answer footer button")).to_have_count(0)
    expect(f.locator("#answer footer")).to_have_text("Dashboard")
    expect(f.locator("#answer .dashboard-grid > *")).to_have_count(len(data["tiles"]))
    expect(f.locator("#answer .dashboard-grid > *").first.locator(":has(> .chart-number) ~ .chart-note")).to_have_count(1)
    expect(f.locator("#answer .scroller")).to_have_count(0)
    expect(f.locator("#answer .count")).to_have_count(0)
    expect(f.locator("#answer .dashboard-grid .ask-report")).to_have_count(0)
    ui.capture("dashboard-card")

    f.locator("#answer .chart-ring path[data-mark]").first.press("Enter")
    expect(f.locator("#answer h1")).to_have_text("Matching records")
    expect(f.locator("#answer .row").first).to_be_visible()
    ui.click("Back")
    expect(chart).to_be_visible()
    ui.click("Ask AI")
    dialog = f.locator("#ai-request")
    expect(dialog).to_be_visible()
    expect(dialog).to_contain_text(data["label"])
    shared = dialog.locator(".ai-data").input_value()
    spending = next(t for t in data["tiles"] if t["view"] == "spending")
    assert data["tiles"][0]["label"] in shared and spending["label"] in shared, shared
    selection = ui.app_tool("get_selection")
    assert selection["page"] == "dashboard" and selection["view"] == boards.BOARD, selection
    ui.click("Cancel")

    ui.show(prompt, "run_view", args, interactive=False)
    expect(ui.frame.locator("#answer .scroller")).to_be_visible()
    fits(ui)
    assert f.locator("#answer .row").count() <= 8
    expect(f.locator("#answer footer")).to_contain_text("Dashboard")
    expect(ui.frame.locator("#answer .view-chart")).to_have_count(0)
    for width, height in [(1350, 970), (390, 900)]:
        ui.page.set_viewport_size({"width": width, "height": height})
        ui.show(prompt, "open_workspace", {"page": "dashboard", "view": boards.BOARD})
        f = ui.frame
        expect(f.locator("#main .dashboard-grid .chart-ring svg").first).to_be_visible()
        for tile in f.locator("#main .dashboard-grid > *").all():
            expect(tile.locator(".ask-report")).to_have_count(1)
            expect(tile.locator(".card-header .ask-report")).to_have_count(1)
        for selector in ["html", "body", "#main"]:
            assert f.locator(selector).evaluate("e=>e.scrollWidth<=e.clientWidth"), (width, selector)
        ui.capture(f"dashboard-workspace-{width}")
    ui.page.set_viewport_size({"width": 800, "height": 780})
    assert not ui.errors, ui.errors
    print("Dashboard passed: card, drill-down, Ask AI, read-only list and responsive workspace")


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
    ui.show("Review employee", "open_workspace", {"entity":"Employee","id":emp["id"]})
    expect(ui.frame.locator(".record-header")).to_be_visible()
    ui.click("Ask AI")
    data=ui.frame.get_by_label("Data to share").input_value()
    assert "Confidential" not in data and "hr_note" not in data
    ui.click("Cancel")
    ui.app_tool("prefill_form",values={"hr_note":"private"},error=True)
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
    balance = post(admin, "records/LeaveBalance", {"employee": emp["id"], "allowance": 20, "year": "2027"})
    for day in [1, 3, 5, 8, 10, 12, 15, 17, 19]:
        record = post(
            staff,
            "records/LeaveRequest",
            {"balance": balance["id"], "starts_on": f"2027-03-{day:02}", "ends_on": f"2027-03-{day:02}"},
        )
        patch(staff, "LeaveRequest", record, status="Pending")
    for width in (390, 800):
        ui.page.set_viewport_size({"width": width, "height": 844})
        batch = ui.show(prompt, "my_pending_approvals", {})
        assert len(batch["items"]) == 9, batch
        check_pages(ui, width, ".row .link", [item.get("label") or item["id"] for item in batch["items"]])
        ui.click("Next page")
        ui.click("Review")
        expect(ui.frame.locator("#answer footer button")).to_have_count(0)
        reviewed = batch["items"][5 if width == 390 else 8]
        expect(ui.frame.locator("#answer dl dd")).to_have_count(len(reviewed["summary"]))
        review_rows(ui, "Approve", 1)
        fits(ui)
        ui.click("Back to list")
        expect(ui.frame.locator("#answer footer")).to_contain_text("6–9" if width == 390 else "9–9")
        purpose = "Details\n" * 30 + "End"
        item = {"entity": "ExpenseClaim", "id": "sample", "version": 1, "state": "Pending",
                "summary": {"purpose": purpose},
                "decisions": [{"title": "Approve", "field": "status", "to": "Approved", "inputs": []}]}
        ui.page.evaluate("""item => document.querySelector('iframe').contentWindow.postMessage({
            jsonrpc:'2.0', method:'ui/notifications/tool-result', params:{structuredContent:{items:[item]}}
        }, '*')""", item)
        expect(ui.frame.locator(".row")).to_have_count(1)
        ui.click("Review")
        expect(ui.frame.locator("dl dd")).to_have_text(purpose)
        expect(ui.frame.locator("dl button")).to_have_count(0)
        full_text(ui.frame.locator("dl dd"))
        review_rows(ui, "Approve", 2)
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
    expect(ui.frame.locator("#answer h1")).to_have_text("Matching records")
    ui.frame.locator(".row button").first.click()
    expect(ui.frame.locator("#answer h1")).to_have_text("Amir Rahman")
    assert not ui.frame.get_by_text("Edit field").count()
    ui = Preview(ctx, bundle)
    ui.page.set_viewport_size({"width": 1100, "height": 840})
    ui.show(
        "Show approved leave for December.",
        "open_workspace",
        {"page": "calendar", "view": "leave_calendar", "at": "2026-12-01"},
    )
    f = ui.frame
    expect(f.locator("#main")).to_contain_text("Amir")
    ui.capture("month")
    ui.page.locator("p").evaluate("p=>p.textContent='Export the employee directory and check my downloads.'")
    f.locator("#destination").select_option("#/Employee")
    ui.click("Export")
    expect(f.locator("#export-dialog")).to_contain_text("background")
    ui.capture("export")
    f.locator("#export-dialog button[type=submit]").click()
    f.get_by_text("View downloads", exact=True).first.click()
    for i in range(20):
        if f.locator("#main button").get_by_text("Download", exact=True).count():
            break
        ui.page.wait_for_timeout(500)
        f.locator("#main").get_by_role("button", name="Refresh", exact=True).click()
    ui.click("Download")
    ui.page.wait_for_function("window.download?.blob?.startsWith('UEs')", timeout=6000)
    ui.capture("downloads")
    f.locator("#destination").select_option("#/Notifications")
    expect(f.locator("#main")).to_contain_text("Export ready")
    ui.capture("notifications")
    assert not ui.errors, ui.errors
    ui.click("Mark all read")
    expect(f.locator("#main")).to_contain_text("Clear read")
    ui.show(
        "Create an expense claim and attach a receipt.",
        "open_workspace",
        {"page": "new", "entity": "ExpenseClaim"},
    )
    f = ui.frame
    f.locator("#f_employee").focus()
    f.locator("#f_employee").select_option(emp["id"])
    f.locator("#f_purpose").fill("Supplier visit")
    f.locator("#f_category").select_option("Travel")
    f.locator("#f_spent_on").fill("2026-12-01")
    f.locator("#f_amount").fill("62")
    f.locator("input[type=file]").first.set_input_files(
        {"name": "sample.png", "mimeType": "image/png", "buffer": (ROOT / "ui/assets/icon.png").read_bytes()}
    )
    ui.capture("expense")
    ui.click("Create")
    expect(f.locator(".record-header")).to_contain_text("Supplier visit")
    f.locator("#destination").select_option("#/Files")
    f.get_by_text("sample.png", exact=True).first.click()
    expect(f.locator(".app-image")).to_be_visible()
    assert ui.calls.count("upload_file") == 1 and ui.calls.count("read_file") == 1
    assert not ui.errors, ui.errors
    print(
        "Shared HR passed: calendar, background export, download, notifications, reference input and file round-trip"
    )
    for person in people.values():
        person.close()
    print(
        "HR passed: scoped fields, denied write, approval, decline with input, stale version, mobile agenda and drill-down"
    )


def review_rows(ui, label, count):
    rows = ui.frame.locator("#answer .actions")
    expect(rows).to_have_count(count)
    buttons = rows.get_by_role("button", name=label, exact=True)
    expect(buttons).to_have_count(count)
    if label == "Confirm":
        expect(rows.locator("button[data-review]")).to_have_count(count)
    if count == 2:
        assert buttons.first.evaluate("""b => b.getBoundingClientRect().bottom
            - b.closest('#answer').getBoundingClientRect().top <= 480""")


def full_text(values):
    assert values.evaluate_all("""values => values.every(v =>
        v.clientHeight > 6*parseFloat(getComputedStyle(v).lineHeight) && v.scrollHeight <= v.clientHeight+1)""")


def fits(ui):
    assert ui.frame.locator("#answer").evaluate("""answer => [answer,...answer.querySelectorAll('*')].every(node =>
        !node.getClientRects().length || !['auto','scroll'].includes(getComputedStyle(node).overflowY)
        || node.scrollHeight <= node.clientHeight + 1)""")


def check_pages(ui, width, selector, labels, total=None, size=None, server=False):
    size = size or (5 if width == 390 else 8)
    foot = ui.frame.locator("#answer footer")
    previous = foot.get_by_role("button", name="Previous page")
    following = foot.get_by_role("button", name="Next page")
    rows = ui.frame.locator("#answer " + selector)
    calls = ui.calls.copy()
    assert len(labels) > size
    for start in range(0, len(labels), size):
        end = min(start + size, len(labels))
        expect(foot).to_contain_text(f"{start + 1}–{end} of {total or len(labels)}")
        expect(rows).to_have_text(labels[start:end])
        fits(ui)
        if start == 0:
            expect(previous).to_be_hidden()
        else:
            expect(previous).to_be_visible()
            expect(following if end < len(labels) or server else previous).to_be_focused()
        if end < len(labels):
            following.press("Enter")
    if server:
        expect(following).to_be_visible()
    else:
        expect(following).to_be_hidden()
    for start in reversed(range(0, len(labels) - size, size)):
        previous.press("Enter")
        expect(previous if start else following).to_be_focused()
        expect(rows).to_have_text(labels[start:start + size])
    expect(previous).to_be_hidden()
    assert ui.calls == calls and not ui.errors, (ui.calls, ui.errors)


def paging(ctx, bundle):
    ui = Preview(ctx, bundle)
    fields = {f"note_{i}": f"Value {i}" for i in range(14)}
    fields["truncated"] = "Ordinary text"
    body = "Long text " * 299 + "Last line."
    original = body
    entry = post(ctx.request, "records/Entry", {"title": "Sample 00", "body": body, **fields})
    for i in range(1, 19):
        short = post(ctx.request, "records/Entry", {"title": f"Sample {i:02}", **fields})
    args = {"entity": "Entry", "fields": ["title"], "limit": 17}
    for width, size in [(390, 5), (800, 8)]:
        ui.page.set_viewport_size({"width": width, "height": 844})
        selector = ".row .link" if width == 390 else "tbody td:first-child"
        data = ui.show("List entries", "list_records", args)
        f = ui.frame
        titles = [r["title"] for r in data["items"]]
        check_pages(ui, width, selector, titles, total=19, server=True)
        foot = f.locator("#answer footer")
        expect(foot).not_to_contain_text("Showing a partial result")
        rows = f.locator("#answer " + selector)
        ui.click("Next page")
        expect(rows).to_have_text(titles[size:2 * size])
        rows.first.click()
        ui.click("Back")
        expect(rows).to_have_text(titles[size:2 * size])
        expect(foot).to_contain_text(f"{size + 1}–{2 * size} of 19")
        box = f.get_by_label("Filter these records")
        if width == 390:
            ui.page.set_viewport_size({"width": 800, "height": 844})
            expect(f.locator("#answer tbody td:first-child")).to_have_text(titles[:8])
            ui.page.set_viewport_size({"width": 390, "height": 844})
            expect(f.locator("#answer .row .link")).to_have_text(titles[:5])
            ui.click("Next page")
        status = foot.locator("[aria-live]")
        empty = f.locator("#answer .empty")

        def no_matches(count, next_page=False):
            box.fill("missing title")
            expect(status).to_have_text(f"0 matches in {count} loaded")
            hint = "Clear the filter to load more, or ask" if next_page else "Ask"
            expect(empty).to_have_text(f"No matches in the {count} loaded records. {hint} in the chat.")

        box.fill(titles[-1])
        expect(status).to_have_text("1–1 of 1 match in 17 loaded")
        expect(f.locator("#answer " + selector)).to_have_text(titles[-1:])
        expect(foot.locator("button")).to_have_count(0)
        no_matches(17, next_page=True)
        prefix = max(("Sample 0", "Sample 1"), key=lambda text: sum(t.startswith(text) for t in titles))
        matches = [title for title in titles if title.startswith(prefix)]
        box.fill(prefix)
        check_pages(ui, width, selector, matches, total=f"{len(matches)} matches in 17 loaded")
        ui.click("Next page")
        expect(rows).to_have_text(matches[size:2 * size])
        rows.first.click()
        ui.click("Back")
        expect(rows).to_have_text(titles[:size])
        expect(foot).to_contain_text(f"1–{size} of 19")
        calls = ui.calls.copy()
        for _ in range(0, len(titles) - size, size):
            ui.click("Next page")
        assert ui.calls == calls
        ui.click("Next page")
        expect(foot).to_contain_text("18–19 of 19")
        fits(ui)
        expect(foot.locator("[aria-live]")).to_be_focused()
        expect(foot.locator("button")).to_have_count(0)
        assert ui.calls == calls + ["list_records"]
        no_matches(2)
        if width == 800:
            ui.show("List entries", "list_records", {**args, "limit": 9})
            ui.click("Next page")
            ui.click("Next page")
            expect(foot).to_contain_text("10–17 of 19")
            expect(foot.get_by_role("button", name="Next page")).to_be_focused()
        ui.show("Read entries", "list_records", args, interactive=False)
        no_matches(17)
        data = ui.show("Read entries", "list_records", {**args, "limit": 19}, interactive=False)
        check_pages(ui, width, ".row strong" if width == 390 else selector, [r["title"] for r in data["items"]])
        box.fill(titles[-1])
        expect(status).to_have_text("1–1 of 1 match")
        box.fill("missing title")
        expect(status).to_have_text("0 results")
        expect(empty).to_have_text("No matches in these records")
        data = ui.show("Find samples", "search_records", {"q": "Sample", "per_entity": 20})
        check_pages(ui, width, ".row .link", [item.get("label") or item["id"] for item in data["items"]])
        groups = ui.show("Count by title", "summarize", {
            "entity": "Entry", "group_by": ["title"], "measures": {"entries": "count()"},
        })
        check_pages(ui, width, ".row strong", [r["title"] for r in groups["rows"]])
        record = ui.show("Show fields", "get_record", {"entity": "Entry", "id": short["id"]})
        expect(foot).not_to_contain_text("Showing a partial result")
        values = [str(v) for k, v in record.items() if k in ("title", "truncated") or k.startswith("note_")]
        values.extend([record["id"], record["updated_at"]])
        check_pages(ui, width, "dl dd", values, total=f"{len(values)} fields", size=12)
        ui.click("Next page")
        ui.click("Edit field")
        f.locator("#answer select").select_option("title")
        f.locator("#answer textarea").fill("Revised")
        ui.click("Review changes")
        expect(f.locator("#answer dl dd")).to_have_text([record["title"], "Revised"])
        expect(foot).to_have_count(0)
        review_rows(ui, "Confirm", 1)
        fits(ui)
        ui.click("Cancel")
        expect(foot).to_contain_text("13–")
        expect(f.locator("#answer dl dd")).to_have_text(values[12:])
        ui.show("Show entry", "get_record", {"entity": "Entry", "id": entry["id"]})
        toggle = f.locator("#answer dl button")
        value = f.locator("#answer dd div")
        if width == 390:
            assert toggle.evaluate("""b => {
                const style = getComputedStyle(b);
                return b.getBoundingClientRect().height >= 44 && style.borderWidth === '0px'
                    && style.backgroundColor === 'rgba(0, 0, 0, 0)';
            }""")
        expect(foot).to_contain_text("1–12 of")
        for step, label in enumerate(("Show all", "Show less", "Show all")):
            expect(toggle).to_have_count(1)
            expect(toggle).to_have_text(label)
            expect(toggle).to_have_attribute("aria-label", label)
            expect(toggle).to_have_attribute("aria-expanded", str(label == "Show less").lower())
            expect(value).to_have_text(body)
            expect(foot).to_be_visible()
            if label == "Show all":
                assert value.evaluate("""v => v.clientHeight <= 6*parseFloat(getComputedStyle(v).lineHeight)+1
                    && v.scrollHeight > v.clientHeight""")
            else:
                full_text(value)
            fits(ui)
            if step < 2:
                toggle.press("Enter")
                expect(toggle).to_be_focused()
        ui.click("Edit field")
        f.locator("#answer select").select_option("body")
        revised = body.replace("Long", "More") if width == 390 else original
        f.locator("#answer textarea").fill(revised)
        ui.click("Review changes")
        changes = f.locator("#answer dl dd")
        expect(changes).to_have_text([body, revised])
        expect(toggle).to_have_count(0)
        full_text(changes)
        review_rows(ui, "Confirm", 2)
        fits(ui)
        before = ui.calls.count("update_record")
        if width == 390:
            f.locator("[data-review]").first.click()
        else:
            f.locator("[data-review]").evaluate_all("buttons => buttons.forEach(b => b.click())")
        expect(f.locator("#status")).to_contain_text("Saved")
        assert ui.calls.count("update_record") == before + 1
        body = revised
    assert not ui.errors, ui.errors


ARTICLES = """basewright: 1
app: { name: articles, title: Articles }
entities:
  Article:
    label: "{title}"
    fields:
      title: { type: text, required: true }
      meta_description: { type: text, max: 160 }
      body: { type: text, format: markdown }
"""


def markdown_review(ctx, bundle):
    """An assistant stages new markdown in the open record; the person sees a diff and can undo it."""
    ui = Preview(ctx, bundle)
    api = ctx.request
    old = "# Plain English\n\nIt is considered advisable that sentences be kept short.\n\nKeep one idea per sentence."
    art = post(api, "records/Article", {"title": "Plain English", "body": old})
    ui.show("Improve this article.", "open_workspace", {"entity": "Article", "id": art["id"]})
    expect(ui.frame.locator(".record-header")).to_be_visible()
    assert "body" in ui.app_tool("get_selection")["editable_fields"]
    # content actions name the record and tell the assistant to stage, not save
    ui.click("Ask AI")
    ui.frame.locator("#ai-request").get_by_role("button", name="Improve writing").click()
    req = ui.frame.get_by_label("Your request").input_value()
    assert art["id"] in req and "prefill_form" in req and "body" in req, req
    ui.click("Cancel")
    new = "# Plain English\n\nKeep sentences short.\n\nKeep one idea per sentence."
    r = ui.app_tool("prefill_form", values={"body": new, "meta_description": "How to keep sentences short."})
    assert r["review"] == "diff" and not r["saved"] and r["unsaved"], r
    dialog = ui.frame.locator("#ai-review")
    expect(dialog).to_be_visible()
    expect(dialog.locator(".diff-del")).to_contain_text("It is considered advisable")
    expect(dialog.locator(".diff-add")).to_contain_text("Keep sentences short.")
    expect(dialog.locator(".diff-same").first).to_contain_text("# Plain English")
    ui.capture("ai-diff")
    dialog.get_by_role("button", name="Undo").click()
    expect(dialog).to_contain_text("Undone")
    dialog.get_by_role("button", name="Keep changes").click()
    expect(dialog).to_have_count(0)
    # the body is back to the saved text; the plain field stays staged, nothing was saved
    assert ui.app_tool("get_selection")["unsaved"]
    assert ui.call("get_record", {"entity": "Article", "id": art["id"]})["structuredContent"]["body"] == old
    assert "update_record" not in ui.calls
    assert not ui.errors, ui.errors
    print("Markdown review passed: content actions, staged markdown, diff and undo")


def distribution(ctx, bundle):
    api = ctx.request
    customer = post(api, "records/Customer", {"name": "Orchid Retail"})
    order = post(api, "records/SalesOrder", {"customer": customer["id"], "promised_on": "2027-01-21"})
    for i, (name, price) in enumerate([("Counter display", 185), ("Shelf labels", 41)]):
        item = post(
            api, "records/Item", {"code": f"A0{i}", "kind": "GOODS", "description": name, "unit_price": price}
        )
        post(
            api,
            "records/OrderLine",
            {"order": order["id"], "item": item["id"], "qty": 12, "unit_price": price},
        )
    ui = Preview(ctx, bundle)
    ui.show(
        "Open the latest sales order for Orchid Retail.",
        "open_workspace",
        {"entity": "SalesOrder", "id": order["id"]},
    )
    f = ui.frame
    expect(f.locator("#main")).to_contain_text("A00")
    ui.capture("order")
    ui.click("More actions")
    f.get_by_text("Documents", exact=True).filter(visible=True).first.click()
    f.get_by_text("Open draft", exact=True).first.click()
    expect(f.locator("canvas")).to_be_visible(timeout=20000)
    ui.page.wait_for_timeout(500)
    ui.capture("quote")
    ui.click("Download")
    ui.page.wait_for_function("window.download?.blob?.startsWith('JVBER')", timeout=6000)
    assert not ui.errors, ui.errors
    print("Distribution passed: order, lines, quotation PDF and host download")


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
    spec = importlib.util.spec_from_file_location("dashboards_smoke", Path(__file__).with_name("dashboards-smoke.py"))
    boards = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(boards)
    with workspace(browser, "accounting", boards.smoke_contract(), seed=boards.seed) as (ctx, url):
        dashboard(ctx, bundle)
    with workspace(browser, "hr") as (ctx, url):
        hr(browser, ctx, url, bundle)
    with workspace(browser, "distribution") as (ctx, url):
        distribution(ctx, bundle)
    contract = """basewright: 1
app: { name: entries, title: Entries }
entities:
  Entry:
    label: "{title}"
    fields:
      title: { type: text, required: true }
      truncated: { type: text }
      body: { type: text }
""" + "".join(f"      note_{i}: {{ type: text }}\n" for i in range(14))
    with workspace(browser, None, contract) as (ctx, url):
        paging(ctx, bundle)
    with workspace(browser, None, ARTICLES) as (ctx, url):
        markdown_review(ctx, bundle)
    # Exercise the other templates (including one without entities) in a
    # real sandbox as well. New templates join this check automatically.
    for contract in sorted((ROOT / "templates").glob("*/contract.yaml")):
        name = contract.parent.name
        if name in {"crm", "hr", "distribution"}:
            continue
        with workspace(browser, name) as (ctx, url):
            ui = Preview(ctx, bundle)
            ui.show("Open my workspace.", "open_workspace", {"page": "overview"})
            expect(ui.frame.locator(".workspace-overview")).to_be_visible()
            assert ui.app_tool("get_selection")["page"]=="overview"
            assert ui.app_tool("refresh")["page"]=="overview"
            ui.click("Ask AI")
            ui.click("Cancel")
            data = ui.call("workspace_read", {"path": "/meta"})["_meta"]["basewrightData"]
            if data["entities"]:
                first = next(iter(data["entities"]))
                ui.frame.locator("#destination").select_option("#/" + first)
                expect(ui.frame.get_by_label("Layout", exact=True)).to_be_visible()
            assert not ui.errors, ui.errors
            print(f"{name} passed: overview and available record navigation")
    browser.close()
