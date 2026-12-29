#!/usr/bin/env python3
"""Imports a whole app (docs/move-app.md) into a running, empty Basewright over HTTP,
as the start page does: the Cloudflare Worker build under `wrangler dev`, or a server.
Usage: python3 scripts/app-file-smoke.py http://127.0.0.1:8787 <SETUP-CODE> [app.basewright]
Without a file it makes a small app itself."""
import concurrent.futures, hashlib, http.client, io, json, sys, tarfile, time, urllib.parse

BASE, CODE = urllib.parse.urlparse(sys.argv[1]), sys.argv[2]
FILE = sys.argv[3] if len(sys.argv) > 3 else None
cookie = ""
CONTRACT = """app: {name: shop, title: Corner shop}
roles:
  staff: {title: Staff}
entities:
  Customer:
    fields:
      name: {type: text, required: true}
      keeper: {type: user}
      photo: {type: file}
      number: {type: text, numbering: {pattern: "C-{seq:4}"}}
    access:
      - {roles: [staff], allow: [read, create, update]}
automations:
  remind:
    title: Remind
    run_as: staff
    every: hourly
    for: {entity: Customer}
    do:
      - update: {set: {name: "'Called'"}}
"""


def check(name, ok, detail=""):
    if not ok:
        sys.exit(f"FAIL {name} {str(detail)[:600]}")
    print(f"ok   {name}")


def call(method, path, body=None, kind="application/json"):
    data = json.dumps(body).encode() if kind == "application/json" and body is not None else body
    for turn in range(6):
        c = http.client.HTTPConnection(BASE.netloc, timeout=120)
        c.request(method, "/api/v1/" + path, body=data, headers={"Content-Type": kind, "Cookie": cookie})
        r = c.getresponse()
        text = r.read()
        if r.status not in (429, 503):
            break
        time.sleep(int(r.getheader("Retry-After") or 1))
    if "json" in (r.getheader("Content-Type") or ""):
        text = json.loads(text)
    return r.status, text, r


def sha(data):
    return hashlib.sha256(data).hexdigest()


def small_app():
    """The pieces of a file as `basewright export --app` writes them."""
    photo, now = bytes(range(256)) * 9000, "2026-01-02T03:04:05Z"
    rows = [
        ("Customer", ["id", "data", "version", "created_at", "updated_at"],
         [[f"cus{n}", json.dumps({"name": f"Zoë {n}", "keeper": "bob", "number": f"C-{n:04}"} | ({"photo": {"id": "photo1"}} if n == 1 else {})), 1, now, now] for n in range(1, 3001)]),
        ("_contract_versions", ["version", "yaml", "applied_at", "applied_by"], [[1, CONTRACT, now, "ann"]]),
        ("_users", ["name", "role", "roles", "created_at"], [["ann", "owner", None, now], ["bob", "use", '["staff"]', now]]),
        ("_history", ["entity", "record_id", "version", "at", "actor", "surface", "changes"], [["Customer", "cus1", 1, now, "bob", "ui", "{}"]]),
        ("_sequences", ["entity", "field", "series", "last"], [["Customer", "number", "C-{seq}", 3000]]),
        ("_files", ["id", "name", "mime", "size", "sha256", "uploaded_by", "created_at", "entity", "record_id", "field"],
         [["photo1", "a.bin", "application/octet-stream", len(photo), sha(photo), "bob", now, "Customer", "cus1", "photo"]]),
        ("_app_files", ["id", "sha256", "size"], [["photo1", sha(photo), len(photo)]]),
    ]
    pieces, parts = {"contract.yaml": CONTRACT.encode(), "files/photo1": photo}, []
    for table, columns, lines in rows:
        for at in range(0, len(lines), 2000):
            some = lines[at:at + 2000]
            data = "".join(json.dumps(line) + "\n" for line in [columns, *some]).encode()
            pieces[f"parts/{len(parts):06}.jsonl"] = data
            parts.append({"table": table, "rows": len(some), "size": len(data), "sha256": sha(data)})
    pieces["manifest.json"] = json.dumps({
        "format": "basewright-app", "format_version": 1, "id": "smoke", "engine": "0.0.1", "created_at": now, "app": {"name": "shop", "title": "Corner shop"},
        "contract_sha256": sha(CONTRACT.encode()), "records": 3000, "files": {"count": 1, "bytes": len(photo), "largest": len(photo)}, "largest_row": 5000,
        "people": [{"name": "ann", "role": "owner"}, {"name": "bob", "role": "use", "roles": ["staff"]}], "parts": parts, "warnings": []}).encode()
    return pieces


if FILE:
    archive = tarfile.open(FILE, "r:")
    where = {m.name: m for m in archive.getmembers()}
    def piece(name):
        with open(FILE, "rb") as f:
            f.seek(where[name].offset_data)
            return f.read(where[name].size)
else:
    where = small_app()
    piece = where.get
manifest = json.loads(piece("manifest.json"))
parts, files = [f"parts/{n:06}.jsonl" for n in range(len(manifest["parts"]))], [n for n in where if n.startswith("files/")]

status, r, response = call("POST", "auth/setup", {"name": "here", "password": "correct horse battery", "setup_code": CODE})
check("the first admin of the empty app", status in (200, 201) and response.getheader("Set-Cookie"), r)
cookie = response.getheader("Set-Cookie").split(";")[0]
admin = next(p["name"] for p in manifest["people"] if p["role"] == "owner")
start = {"manifest": manifest, "contract": piece("contract.yaml").decode(), "people": {admin: "here"}}


def send(name):
    status, r, _ = call("PUT", "app-import/" + (name if name.startswith("files/") else f"parts/{parts.index(name)}"), piece(name), "application/octet-stream")
    if status != 200:
        sys.exit(f"FAIL sending {name}: {status} {r}")


status, r, _ = call("POST", "app-import", start)
check("an import starts", status == 201 and r["running"], r)
send(parts[0])
status, r, _ = call("DELETE", "app-import")
check("and can be cancelled", status == 200 and r["left"] == 0, r)
status, r, _ = call("GET", "meta")
check("which leaves the app empty", r["setup"] is True, r)

call("POST", "app-import", start)
send(parts[0])
status, r, _ = call("PUT", "app-import/parts/1", b"damaged", "application/octet-stream")
check("a damaged piece is refused", status == 422 and r["error"]["code"] == "damaged_part", r)
status, r, _ = call("POST", "app-import", start)
check("it carries on where it stopped", status == 201 and r["parts"] == [0], r)
began = time.time()
for name in parts[1:]:
    send(name)
with concurrent.futures.ThreadPoolExecutor(4) as pool:
    list(pool.map(send, files))
print(f"     {len(parts)} parts and {len(files)} files in {time.time() - began:.1f} s")
began = time.time()
status, r, _ = call("POST", "app-import/finish", {})
check("it finishes", status == 200 and r["title"] == manifest["app"]["title"], r)
print(f"     finished in {time.time() - began:.1f} s: {r}")

status, meta, _ = call("GET", "meta")
check("the app is live", status == 200 and not meta.get("setup") and meta["entities"], meta)
total = 0
for entity in meta["entities"]:
    status, r, _ = call("GET", f"records/{entity}?limit=1")
    check(f"{entity} opens", status == 200, r)
    total += r["total"]
check("every record is here", total == manifest["records"], (total, manifest["records"]))
status, r, _ = call("GET", "users")
names = {u["name"] for u in r["items"]} if isinstance(r, dict) else set()
check("and every person, under the name given", names >= {p["name"] for p in manifest["people"] if p["name"] != admin and not p.get("employee")} | {"here"} and (admin == "here" or admin not in names), r)
status, r, _ = call("GET", "automations")
check("no automation runs by itself", all(a.get("paused") for a in r["items"]), r)
if not FILE:
    status, data, _ = call("GET", "files/photo1")
    check("a file comes back byte for byte", data == piece("files/photo1"), status)
    status, r, _ = call("POST", "records/Customer", {"name": "New"})
    check("numbers go on", r.get("number") == "C-3001", r)
print("the app came over")
