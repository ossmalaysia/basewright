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


def check_links(raw, check, origin, key):
    """Exercise the trusted site protocol over real HTTP without following the redirect."""
    import base64
    import hashlib
    import hmac
    import json
    import secrets
    import time

    def encode(data):
        return base64.urlsafe_b64encode(data).rstrip(b"=")

    def issue(act, at):
        claims = dict(act=act, aud=origin, sub="smoke-person", iat=at, exp=at + 60, jti=secrets.token_urlsafe(18))
        if act == "enter":
            claims.update(name="links+test", role="use", next="/?opened=1")
        first = encode(json.dumps(claims).encode())
        mac = hmac.digest(key.encode(), b"basewright link v1." + first, "sha256")
        return (first + b"." + encode(mac)).decode()

    at = int(time.time())
    url = "/auth/link?t=" + issue("enter", at)
    status, headers, _ = raw("GET", url)
    check("enter from the trusted site", status == 303 and headers.get("location") == "/?opened=1")
    cookie = headers["set-cookie"].split(";")[0]
    check("link is single use", raw("GET", url)[0] == 403)
    check("link session works", raw("GET", "/api/v1/whoami", headers={"Cookie": cookie})[0] == 200)
    status, _, body = raw("POST", "/api/v1/auth/link/end", json.dumps({"t": issue("end", at)}), {"Content-Type": "application/json"})
    check("trusted site ends access", status == 200 and json.loads(body) == {"ended": True})
    check("old session ended", raw("GET", "/api/v1/whoami", headers={"Cookie": cookie})[0] == 401)
