"""Environment compatibility for the smoke and benchmark scripts."""

import os


def basewright_env(suffix, default=None):
    current = os.environ.get(f"BASEWRIGHT_{suffix}")
    if current is not None:
        return current
    return os.environ.get(f"KEELSON_{suffix}", default)


def clean_engine_environment():
    return {
        key: value for key, value in os.environ.items()
        if key != "DATABASE_URL" and not key.startswith(("BASEWRIGHT_", "KEELSON_"))
    }


def check_links(raw, check, origin, key, http):
    """Exercise the trusted site protocol over real HTTP without following the redirect."""
    import base64
    import hashlib
    import hmac
    import json
    import secrets
    import time
    from urllib.parse import urlsplit, parse_qs

    def encode(data):
        return base64.urlsafe_b64encode(data).rstrip(b"=")

    def issue(act, at, state=None, **extra):
        claims = {"act": act, "aud": origin, "sub": "smoke-person", "iat": at, "exp": at + 60, "jti": secrets.token_urlsafe(18)}
        if act == "enter":
            claims.update(name="links+test", role="use", next=query["next"][0], state=state)
        if act in ("usage", "limits"):
            claims.pop("sub")
            claims.update(extra)
        first = encode(json.dumps(claims).encode())
        mac = hmac.digest(key.encode(), b"basewright link v1." + first, "sha256")
        return (first + b"." + encode(mac)).decode()

    status, _, body = raw("GET", "/api/v1/auth/state")
    check("sign-in settings omit the trusted address", status == 200 and "url" not in json.loads(body)["link"])
    status, headers, _ = raw("GET", "/auth/start?next=%2F%3Fopened%3D1")
    check("start redirects to the trusted site", status == 303)
    query = parse_qs(urlsplit(headers["location"]).query)
    browser = headers["set-cookie"].split(";")[0]
    expected = encode(hashlib.sha256(b"basewright link state v1." + browser.split("=")[1].encode()).digest()).decode()
    check("start binds state to the browser", query["state"] == [expected] and query["next"] == ["/?opened=1"])
    _, renewed, _ = raw("GET", "/auth/start?next=%2F%2Felsewhere", headers={"Cookie": browser})
    second = parse_qs(urlsplit(renewed["location"]).query)
    check("another tab keeps state and refuses an external destination", second["state"] == [expected] and second["next"] == ["/"])
    _, other, _ = raw("GET", "/auth/start")
    at = int(time.time())
    url = "/auth/link?t=" + issue("enter", at, query["state"][0])
    changed = "/auth/link?t=" + issue("enter", at, "wrong")
    check("a signed link with changed state is refused", raw("GET", changed, headers={"Cookie": browser})[0] == 403)
    check("enter needs a cookie", raw("GET", url)[0] == 403)
    check("another browser cannot use the link", raw("GET", url, headers={"Cookie": other["set-cookie"].split(";")[0]})[0] == 403)
    status, headers, _ = raw("GET", url, headers={"Cookie": browser})
    check("enter from the trusted site", status == 303 and headers.get("location") == "/?opened=1")
    cookie = headers["set-cookie"].split(";")[0]
    check("link is single use", raw("GET", url, headers={"Cookie": browser})[0] == 403)
    check("link session works", raw("GET", "/api/v1/whoami", headers={"Cookie": cookie})[0] == 200)
    status, _, body = raw("POST", "/api/v1/auth/link/end", json.dumps({"t": issue("end", at)}), {"Content-Type": "application/json"})
    check("trusted site ends access", status == 200 and json.loads(body) == {"ended": True})
    check("old session ended", raw("GET", "/api/v1/whoami", headers={"Cookie": cookie})[0] == 401)

    def signed(act, at=None, **extra):
        t = issue(act, int(time.time()) if at is None else at, **extra)
        status, _, raw_body = raw("POST", "/api/v1/auth/link/" + act, json.dumps({"t": t}), {"Content-Type": "application/json"})
        check("signed " + act, status == 200, raw_body)
        return json.loads(raw_body)

    report = signed("usage")
    total = report["records"]["total"]
    try:
        limited = signed("limits", limits={"records": {"max": total, "message": "Make space"}})
        check("records at limit", limited["applied"] and limited["limits"]["records"]["reached"])
        code, refusal = http("POST", "/api/v1/records/Company", {"name": "Limit test"})
        check("adding refused", code == 403 and refusal["error"]["code"] == "limit_reached" and refusal["error"]["message"] == "Make space")
    finally:
        lifted_at = int(time.time())
        free = signed("limits", at=lifted_at, limits={})
        check("records limit lifted", free["applied"] and free["limits_set"]["site"]["records"] is None)
    old = signed("limits", at=lifted_at - 5, limits={"records": {"max": 0}})
    check("older limit ignored after lifting", old["applied"] is False and old["limits"] == {"records": None, "files": None})
    status, report = http("GET", "/api/v1/usage")
    check("admin reads unchanged total", status == 200 and report["records"]["total"] == total)
    check("signed-out usage refused", http("GET", "/api/v1/usage", anon=True)[0] == 401)
