#!/usr/bin/env python3
"""Exercise the PDF viewer from Files with Chromium and a disposable native workspace.

Usage: python3 scripts/pdf-viewer-smoke.py [path/to/basewright]
Set BASEWRIGHT_SCREENSHOTS to save desktop and phone captures.
"""

from basewright_env import basewright_env, clean_engine_environment
import os
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/debug/basewright"
NAME = "Distribution overview.pdf"


def large_pdf(first_scan=True):
    """24 pages with a shared uncompressed RGB image. No external PDF tools or private files."""

    def stream(data, attrs=b""):
        return b"<< " + attrs + b" /Length %d >>\nstream\n" % len(data) + data + b"\nendstream"

    image = b"".join(bytes([46 + i // 30, 57 + i // 35, 145 + i // 24]) * 2400 for i in range(1800))
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Count 24 /Kids [" + b" ".join(b"%d 0 R" % i for i in range(5, 53, 2)) + b"] >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        stream(
            image,
            b"/Type /XObject /Subtype /Image /Width 2400 /Height 1800 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        ),
    ]
    for n in range(24):
        scan = first_scan or n == 23
        resources = b"/XObject << /I 4 0 R >>" if scan else b""
        background = b"/I Do" if scan else b"0.3 g 0 0 1 1 re f"
        objects.append(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F 3 0 R >> %s >> /Contents %d 0 R >>"
            % (resources, 6 + n * 2)
        )
        objects.append(
            stream(
                b"q 612 0 0 220 0 572 cm %s Q 1 g BT /F 12 Tf 48 731 Td (OPERATIONS    /    2026) Tj 0 -90 Td /F 32 Tf (Distribution overview) Tj ET 0.2 g BT /F 16 Tf 48 520 Td (Monthly report    /    Page %d of 24) Tj ET"
                % (background, n + 1)
            )
        )
    data = bytearray(b"%PDF-1.4\n")
    offsets = []
    for i, obj in enumerate(objects, 1):
        offsets.append(len(data))
        data.extend(b"%d 0 obj\n" % i + obj + b"\nendobj\n")
    start = len(data)
    data.extend(b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1))
    for offset in offsets:
        data.extend(b"%010d 00000 n \n" % offset)
    data.extend(b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, start))
    return bytes(data)


def exercise(browser, url):
    ctx = browser.new_context(base_url=url, viewport=dict(width=1366, height=900), service_workers="block")
    api = ctx.request
    assert api.post("/api/v1/auth/setup", data=dict(name="admin", password=secrets.token_urlsafe(24))).ok
    assert api.post("/api/v1/appearance", data={"design": "modern"}).ok

    def attach(name, data):
        upload = api.post(
            "/api/v1/files", headers={"Content-Type": "application/pdf", "X-Filename": name}, data=data
        )
        assert upload.ok, upload.text()[:200]
        file_id = upload.json()["id"]
        response = api.post("/api/v1/records/Report", data=dict(name="Monthly operations", attachment=file_id))
        assert response.ok, response.text()[:200]
        return file_id

    data = large_pdf()
    file_id = attach(NAME, data)
    appendix = large_pdf(first_scan=False)
    other = attach("Appendix.pdf", appendix)
    p = ctx.new_page()
    errors = []
    p.on("pageerror", lambda err: errors.append(str(err)))
    p.goto("/#/Files")
    link = p.get_by_role("link", name=NAME).first
    expect(link).to_be_visible()
    p.evaluate("""() => {
       window.phases=[];
       new MutationObserver(()=>{
         const stage=document.querySelector('.pdf-loading [role=status]')?.textContent;
         if(stage && phases.at(-1)!==stage)phases.push(stage);
       }).observe(document.body,{subtree:true,childList:true});
    }""")
    cdp = ctx.new_cdp_session(p)
    cdp.send("Network.enable")

    def speed(rate):
        cdp.send(
            "Network.emulateNetworkConditions",
            dict(offline=False, latency=0, downloadThroughput=rate, uploadThroughput=-1),
        )

    def capture(name):
        if folder := basewright_env("SCREENSHOTS"):
            p.screenshot(path=str(Path(folder) / name), animations="disabled")

    speed(2 * 1024 * 1024)
    link.click()
    p.wait_for_function(
        """()=>{const bar=document.querySelector('.pdf-loading progress'); return bar && bar.position>.3 && bar.position<1}""",
        timeout=15000,
    )
    bar = p.locator(".pdf-loading progress")
    assert bar.evaluate("el=>el.max") == len(data)
    expect(p.locator(".pdf-loading")).to_contain_text("elapsed")
    capture("pdf-loading.png")
    p.set_viewport_size(dict(width=390, height=844))
    assert p.locator("#dv .dialog").evaluate("e=>e.scrollWidth<=e.clientWidth")
    capture("pdf-loading-mobile.png")
    p.keyboard.press("Escape")
    expect(p.locator("#dv")).to_have_count(0)
    speed(-1)
    p.set_viewport_size(dict(width=1366, height=900))
    link.click()
    expect(p.locator('.pdf-page[data-page="1"] canvas')).to_be_visible(timeout=20000)
    expect(p.locator(".pdf-loading")).to_have_count(0)
    assert set(["Loading PDF…", "Preparing preview…", "Rendering page 1…"]) <= set(p.evaluate("phases"))
    capture("pdf-ready.png")
    with p.expect_download() as result:
        p.locator("#dv a[download]").click()
    assert result.value.path().read_bytes() == data
    p.get_by_role("button", name="Zoom in").click()
    expect(p.locator(".pdf-zoom")).to_have_text("125%")
    for n in (8, 16, 24, 1):
        p.locator(f'.pdf-page[data-page="{n}"]').scroll_into_view_if_needed()
        expect(p.locator(f'.pdf-page[data-page="{n}"] canvas')).to_be_visible(timeout=12000)
        assert p.locator(".pdf-page canvas").count() < 8
    p.keyboard.press("Escape")
    path = "/api/v1/files/" + file_id
    p.route("**" + path, lambda r: r.fulfill(status=503, body="Busy"), times=1)
    link.click()
    expect(p.locator("#dv [role=alert]")).to_be_visible()
    p.get_by_role("button", name="Retry").click()
    expect(p.locator(".pdf-page canvas").first).to_be_visible(timeout=20000)
    p.keyboard.press("Escape")
    # Large image only on the last page. Prove the first page works without
    # transferring the full file, then request all bytes for printing.
    responses = []
    p.on("response", lambda r: responses.append(r) if r.url.endswith("/files/" + other) else None)
    p.get_by_role("link", name="Appendix.pdf").first.click()
    expect(p.locator('.pdf-page[data-page="1"] canvas')).to_be_visible(timeout=15000)
    assert responses and all(r.status == 206 for r in responses)
    total = sum(int(r.headers["content-length"]) for r in responses)
    print("First page used", total, "of", len(appendix), "bytes")
    assert total < len(appendix) // 2
    with p.expect_popup() as popup:
        p.get_by_role("button", name="Print", exact=True).click()
    save = p.locator("#dv a[download]")
    expect(save).to_have_attribute("href", re.compile("^blob:"), timeout=15000)
    with p.expect_download() as result:
        save.click()
    assert result.value.path().read_bytes() == appendix
    popup.value.close()
    p.keyboard.press("Escape")
    # No size hint, as with generated documents, exercises the regular 200 path.
    p.evaluate("path=>{viewPdf(path,'Generated.pdf')}", path)
    expect(p.locator(".pdf-page canvas").first).to_be_visible(timeout=15000)
    p.keyboard.press("Escape")
    # A dynamically generated response may have no Content-Length or file metadata.
    p.evaluate("""async () => {
        const status=pdfProgress();
        const stream=new ReadableStream({start(c){c.enqueue(new Uint8Array(5000));window.finishStream=()=>c.close()}});
        const done=readPdf(new Response(stream),status);
        await new Promise(resolve=>setTimeout(resolve,170));
        const text=status.el.textContent, unknown=status.el.querySelector('progress').position===-1;
        finishStream();await done;status.stop();
        if(!unknown||!text.includes('KB')||text.includes('%'))throw Error('bad unknown-length status: '+text);
    }""")
    assert not errors, errors
    print(
        "Passed transfer progress, phone layout, cancellation, first paint, zoom, scrolling, download, retry and unknown size"
    )
    ctx.close()


def main():
    with tempfile.TemporaryDirectory() as wd, sync_playwright() as pw:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        (Path(wd) / "contract.yaml").write_text("""basewright: 1
app: {name: reports, title: Reports, version: "1.0.0"}
entities:
  Report:
    fields:
      name: {type: text, required: true}
      attachment: {type: file, accept: [pdf], max_mb: 20}
""")
        env = clean_engine_environment()
        env["BASEWRIGHT_MAX_UPLOAD_MB"] = "20"
        server = subprocess.Popen(
            [BIN, "serve", "--host", "127.0.0.1", "--port", str(port)], cwd=wd, env=env, stdout=subprocess.DEVNULL
        )
        try:
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"))
            for _ in range(100):
                if server.poll() is not None:
                    raise RuntimeError("Temporary Basewright server exited")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            exercise(browser, f"http://127.0.0.1:{port}")
            browser.close()
        finally:
            server.terminate()
            server.wait(timeout=20)


if __name__ == "__main__":
    main()
