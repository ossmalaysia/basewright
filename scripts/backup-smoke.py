#!/usr/bin/env python3
"""Backups of the Cloudflare Worker build under `wrangler dev` (docs/deploy-cloudflare-worker.md#backups).
The Worker needs the buckets FILES and BACKUPS, BASEWRIGHT_MAX_UPLOAD_MB = "1" at least, and the small app
of scripts/app-file-smoke.py, which has just been imported into it.
  python3 scripts/backup-smoke.py http://127.0.0.1:8787 out.basewright      backs up while records change, and downloads
  python3 scripts/backup-smoke.py again http://127.0.0.1:8787              makes one more
Then `app-file-smoke.py OTHER-URL CODE out.basewright` restores it into an empty app, and
  python3 scripts/backup-smoke.py compare http://127.0.0.1:8788 out.basewright   looks at what came back."""
import concurrent.futures, hashlib, http.client, io, json, os, sys, tarfile, threading, time, urllib.parse

compare = sys.argv[1] == "compare"
again = sys.argv[1] == "again"
BASE, FILE = urllib.parse.urlparse(sys.argv[-1 if again else -2]), sys.argv[-1]
MANY = 230  # more files than one request of a download reads
cookie = ""


def check(name, ok, detail=""):
    if not ok:
        sys.exit(f"FAIL {name} {str(detail)[:600]}")
    print(f"ok   {name}", flush=True)


def call(method, path, body=None, headers=None):
    data = body if isinstance(body, bytes) or body is None else json.dumps(body).encode()
    c = http.client.HTTPConnection(BASE.netloc, timeout=120)
    c.request(method, "/api/v1/" + path, body=data, headers={"Content-Type": "application/json", "Cookie": cookie} | (headers or {}))
    r = c.getresponse()
    text = r.read()
    return r.status, json.loads(text) if "json" in (r.getheader("Content-Type") or "") else text, r


def sha(data):
    return hashlib.sha256(data).hexdigest()


def everything(entity):
    out, offset = {}, 0
    while True:
        status, r, _ = call("GET", f"records/{entity}?limit=200&offset={offset}")
        check(f"{entity} from {offset}", status == 200, r) if status != 200 else None
        out |= {x["id"]: x for x in r["items"]}
        offset += 200
        if offset >= r["total"]:
            return out


status, r, response = call("POST", "auth/login", {"name": "here", "password": "correct horse battery"})
check("the admin signs in", status == 200, r)
cookie = response.getheader("Set-Cookie").split(";")[0]

archive = lambda: tarfile.open(FILE, "r:")
def rows(tar, table):
    m = json.load(tar.extractfile("manifest.json"))
    for n, p in enumerate(m["parts"]):
        if p["table"] == table:
            lines = tar.extractfile(f"parts/{n:06}.jsonl").read().decode().split("\n")[:-1]
            columns = json.loads(lines[0])
            yield from (dict(zip(columns, json.loads(line))) for line in lines[1:])

if compare:
    with archive() as tar:
        want = {r["id"]: json.loads(r["data"]) for r in rows(tar, "Customer")}
        got = everything("Customer")
        check(f"all {len(want)} records came back", want.keys() == got.keys(), len(got))
        wrong = [i for i, d in want.items() if any(got[i].get(k) != d.get(k) for k in ("name", "number"))]
        check("each as it was", not wrong, wrong[:3])
        files = [r for r in rows(tar, "_files") if not r["detached_at"]]
        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            same = list(pool.map(lambda f: sha(call("GET", "files/" + f["id"])[1]) == f["sha256"], files))
        check(f"all {len(files)} files came back byte for byte", len(files) > MANY and all(same), same.count(False))
    sys.exit(print("the backup was restored"))


def backups():
    status, r, _ = call("GET", "backups")
    if status != 200:
        sys.exit(f"FAIL backups: {status} {r}")
    return r


def wait(before=""):
    for _ in range(240):
        r = backups()
        if not r["running"] and r["status"]["last_success"] and r["backups"] and r["backups"][0]["name"] > before and r["status"]["last_success"] == r["backups"][0]["created_at"]:
            return r
        time.sleep(0.25)
    sys.exit(f"FAIL the backup never finished: {json.dumps(r)[:900]}")


if again:
    before = backups()["backups"][0]["name"]
    call("POST", "backups/run", {})
    wait(before)
    sys.exit(print("backed up again"))

first = wait()
check("an app gets its first backup by itself", first["backups"][0]["records"] == 3000 and first["status"]["last_error"] is None, first)
check("another app's old backup in the bucket is still there", [b["name"] for b in first["backups"][1:]] == ["2020-01-01T000000Z-aaaaaa"], first["backups"])
check("and the next one is planned", first["status"]["next_run"][11:16] == "01:00", first["status"])
status, meta, _ = call("GET", "meta")
check("the screen shows the page", meta["hosted_backups"] is True and meta["background_jobs"] is False if "background_jobs" in meta else meta["hosted_backups"], meta)


def attach(n):
    data = (b"%PDF-1.4 " + os.urandom(900_000)) if n < 3 else f"%PDF-1.4 file {n}".encode() + bytes(n)
    status, f, _ = call("POST", "files", data, {"X-Filename": f"{n}.pdf", "Content-Type": "application/pdf"})
    if status not in (200, 201):
        sys.exit(f"FAIL upload: {status} {f}")
    status, r, _ = call("POST", "records/Customer", {"name": f"file {n}", "photo": f["id"]})
    if status not in (200, 201):
        sys.exit(f"FAIL record with a file: {status} {r}")


with concurrent.futures.ThreadPoolExecutor(6) as pool:
    list(pool.map(attach, range(MANY)))
status, head, _ = call("POST", "records/Customer", {"name": "head 0"})
check(f"{MANY} records with a file", status in (200, 201), head)

# Someone works on during the backup: a new record, then its number in the head record, again and again.
stop, made = threading.Event(), [0]
def work():
    while not stop.is_set():
        n = made[0] + 1
        a = call("POST", "records/Customer", {"name": f"step {n}"})
        b = call("PATCH", f"records/Customer/{head['id']}", {"name": f"head {n}"})
        c = call("PATCH", f"records/Customer/cus{n}", {"name": f"after {n}"})
        if a[0] not in (200, 201) or b[0] != 200 or c[0] != 200:
            sys.exit(f"FAIL a change during the backup: {a} {b} {c}")
        made[0] = n
worker = threading.Thread(target=work, daemon=True)
worker.start()
while made[0] < 5:
    time.sleep(0.01)
began, before = time.time(), made[0]
status, r, _ = call("POST", "backups/run", {})
check("an admin starts one", status == 200, r)
second = wait(first["backups"][0]["name"])
after = made[0]
stop.set()
worker.join()
print(f"     {time.time() - began:.1f} s, with {after - before} rounds of changes meanwhile")
check("people went on working meanwhile", after > before)
newest = second["backups"][0]

status, data, r = call("GET", "backups/download?name=" + newest["name"])
check("it can be downloaded", status == 200 and ".basewright" in r.getheader("Content-Disposition"), data if status != 200 else r.getheaders())
check("whole", r.getheader("Content-Length") == str(len(data)) and not r.getheader("X-Backup-Next"), (len(data), r.getheaders()))
with open(FILE, "wb") as f:
    f.write(data)
with archive() as tar:
    names = tar.getnames()
    m = json.load(tar.extractfile("manifest.json"))
    check("the manifest is last", names[-1] == "manifest.json" and len(names) == len(set(names)), names[-3:])
    check("each part is whole", all(sha(tar.extractfile(f"parts/{n:06}.jsonl").read()) == p["sha256"] for n, p in enumerate(m["parts"])))
    listed = list(rows(tar, "_app_files"))
    check(f"and each of {len(listed)} files", len(listed) > MANY and all(sha(tar.extractfile("files/" + f["id"]).read()) == f["sha256"] for f in listed))
    names = {r["id"]: json.loads(r["data"])["name"] for r in rows(tar, "Customer")}
    steps = sorted(int(n[5:]) for n in names.values() if n.startswith("step "))
    at, changed = int(names[head["id"]][5:]), sorted(int(n[6:]) for n in names.values() if n.startswith("after "))
    check("it shows one moment, with nothing half done", steps == list(range(1, len(steps) + 1)) and before <= at <= after and 0 <= len(steps) - at <= 1 and 0 <= at - len(changed) <= 1 and changed == list(range(1, len(changed) + 1)), (before, after, at, len(steps), len(changed)))

for more in ("&from=0", "&from=200", "&fr%6Fm=0"):
    status, r, _ = call("GET", "backups/download?name=" + newest["name"] + more)
    check(f"part of one is refused ({more})", status == 400, r)
status, r, _ = call("GET", "backups/download?name=nothing")
check("a name that doesn't exist is refused", status == 404, r)
mine, cookie = cookie, ""
status, r, _ = call("GET", "backups/download?name=" + newest["name"])
check("and so is a stranger", status == 401, r)
cookie = mine
print("backed up")
