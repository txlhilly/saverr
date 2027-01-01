#!/usr/bin/env python3
"""Authentication, request protection and download recovery with a mock Plex server.

    cargo build --release --features dev-overrides
    python3 tests/security_test.py target/release/saverr
"""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = sys.argv[1] if len(sys.argv) > 1 else "saverr"
MOCK_PORT, APP_PORT = 32490, 18083
tmp = tempfile.mkdtemp(prefix="saverr-sec-")
CFG, DL = os.path.join(tmp, "config"), os.path.join(tmp, "downloads")
procs, failures, checks = [], [], 0


def check(cond, label):
    global checks
    checks += 1
    print(("  ok   " if cond else "  FAIL ") + label, flush=True)
    if not cond:
        failures.append(label)


def req(method, path, body=None, host=None, headers=None):
    """Raw HTTP so the Host header can be forged."""
    c = http.client.HTTPConnection("127.0.0.1", APP_PORT, timeout=20)
    h = dict(headers or {})
    if host is not None:
        h["Host"] = host
    data = None
    if body is not None:
        data = json.dumps(body)
        h["Content-Type"] = "application/json"
    c.request(method, path, body=data, headers=h)
    r = c.getresponse()
    raw = r.read()
    c.close()
    try:
        return r.status, json.loads(raw), r.headers
    except Exception:
        return r.status, raw, r.headers


CSRF = {"X-Saverr-Request": "1"}


def post(path, body=None, **kw):
    return req("POST", path, body if body is not None else {}, headers=dict(CSRF, **kw.pop("headers", {})), **kw)


def expected(key, size):
    seed = hashlib.sha256(key.encode()).digest()
    return (seed * (size // len(seed) + 1))[:size]


def start_app(stdout=None, **overrides):
    env = dict(os.environ, SAVERR_PORT=str(APP_PORT), SAVERR_BIND="127.0.0.1", SAVERR_CONFIG_DIR=CFG,
               SAVERR_DOWNLOAD_DIR=DL, SAVERR_PLEX_TV_URL=f"http://127.0.0.1:{MOCK_PORT}", RUST_LOG="warn")
    env.pop("SAVERR_USER", None)
    env.pop("SAVERR_PASSWORD", None)
    env.pop("SAVERR_USER_FILE", None)
    env.pop("SAVERR_PASSWORD_FILE", None)
    env.update(overrides)
    p = subprocess.Popen([BIN], env=env, stdout=stdout)
    procs.append(p)
    for _ in range(100):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{APP_PORT}/healthz", timeout=1)
            return p
        except Exception:
            time.sleep(0.1)
    raise RuntimeError("saverr did not start")


def wait_job(states=("completed", "failed", "cancelled"), timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        _, j, _ = req("GET", "/api/download/status")
        if j["state"] in states:
            return j
        time.sleep(0.2)
    raise TimeoutError(str(j))


def main():
    # A damaged settings file from an earlier run must not stop the app from starting.
    os.makedirs(CFG, exist_ok=True)
    with open(os.path.join(CFG, "settings.json"), "w") as f:
        f.write("{ this is not json")
    procs.append(subprocess.Popen([sys.executable, os.path.join(HERE, "mock_plex.py"), str(MOCK_PORT)],
                                  stdout=subprocess.DEVNULL))
    for _ in range(100):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{MOCK_PORT}/__stats", timeout=1)
            break
        except Exception:
            time.sleep(0.1)
    app = start_app()

    print("[startup recovery]")
    check(os.path.exists(os.path.join(CFG, "settings.json.bak")), "corrupt settings.json moved to settings.json.bak")
    check(req("GET", "/api/status")[0] == 401, "first run protects application data")
    check(req("GET", "/api/auth/session")[1]["can_setup"], "direct local setup available")
    credentials = {"username": "owner", "password": "test only passphrase", "local_bypass": True}
    check(post("/api/auth/setup", credentials, headers={"Forwarded": "for=127.0.0.1"})[0] == 403, "forwarded setup refused")
    check(req("POST", "/api/auth/setup", credentials)[0] == 403, "setup requires CSRF header")
    check(post("/api/auth/setup", dict(credentials, password="short"))[0] == 400, "short password refused")
    code, _, headers = post("/api/auth/setup", credentials)
    check(code == 200, "account created")
    cookie = {"Cookie": headers["Set-Cookie"].split(";")[0]}
    change = {"password": credentials["password"], "local_bypass": False}
    route = "/api/auth/local-access"
    check(post(route, dict(change, password="wrong"))[0] == 403, "bypass alone cannot change access")
    check(req("GET", "/api/settings")[1]["local_bypass"], "wrong password leaves bypass unchanged")
    check(post(route, change)[0] == 200, "owner can disable local bypass")
    check(req("GET", "/api/status")[0] == 401, "anonymous LAN requests now require login")
    check(req("GET", "/api/status", headers=cookie)[0] == 200, "signed-in browser retains access")
    check(post(route, dict(change, local_bypass=True), headers=cookie)[0] == 200, "owner can re-enable local bypass")
    check(post("/api/auth/setup", credentials)[0] == 409, "cannot replace existing account")
    check(req("GET", "/api/status")[0] == 200, "direct local bypass enabled")
    check(req("GET", "/api/status", headers={"X-Forwarded-For": "192.168.0.1"})[0] == 401, "forwarded traffic requires login")
    with open(os.path.join(CFG, "auth.json")) as f:
        check(credentials["password"] not in f.read(), "no plaintext password in saved account")
    if os.name == "posix":
        for filename in ("settings.json", "settings.json.bak", "auth.json"):
            check(os.stat(os.path.join(CFG, filename)).st_mode & 0o777 == 0o600, filename + " is owner-only")
        os.symlink(CFG, os.path.join(DL, "alias"))
        check(post("/api/settings", {"movie_path": "alias/sub"})[0] == 400, "symlinked folder refused")
        check(not os.path.exists(os.path.join(CFG, "sub")), "nothing created through symlink")
        os.unlink(os.path.join(DL, "alias"))

    print("[Host header allow-list (no login)]")
    for host in (f"127.0.0.1:{APP_PORT}", f"localhost:{APP_PORT}", "optiplex:9393", "nas.local", "192.168.1.20:9393", "[::1]:9393"):
        check(req("GET", "/api/status", host=host)[0] == 200, f"Host {host} accepted")
    for host in ("evil.example.com", f"evil.example.com:{APP_PORT}", "192.168.1.20.evil.com", "a.b.c.d.example"):
        code, body, _ = req("GET", "/api/status", host=host)
        check(code == 401, f"Host {host} requires login -> {code}")
    check(not req("GET", "/api/auth/session", host="evil.example.com")[1]["local"], "custom domains cannot bypass login")

    print("[CSRF (no login)]")
    pin = {"id": 555, "code": "ABCD1234"}
    check(req("GET", "/api/auth/pin/check?id=555&code=ABCD1234")[0] in (404, 405), "GET cannot link an account")
    check(req("POST", "/api/auth/pin/check", pin)[0] == 403, "PIN check requires CSRF header")
    check(post("/api/auth/pin/check", pin)[0] == 400, "unsolicited PIN refused")
    check(req("POST", "/api/settings", {"logging": False})[0] == 403, "POST without the custom header refused")
    check(post("/api/settings", {"logging": False}, headers={"Origin": "http://evil.example.com"})[0] == 403, "foreign Origin refused")
    check(post("/api/settings", {"logging": False}, headers={"Origin": "null"})[0] == 403, "Origin: null refused")
    check(post("/api/settings", {"logging": False}, headers={"Origin": f"http://127.0.0.1:{APP_PORT}"})[0] == 200, "same-origin POST accepted")
    check(post("/api/settings", {"logging": False})[0] == 200, "POST with header and no Origin accepted (curl, scripts)")
    c = http.client.HTTPConnection("127.0.0.1", APP_PORT, timeout=5)
    c.request("OPTIONS", "/api/settings", headers={"Origin": "http://evil.example.com", "Access-Control-Request-Method": "POST",
                                                   "Access-Control-Request-Headers": "x-saverr-request"})
    r = c.getresponse()
    check(r.getheader("Access-Control-Allow-Origin") is None, "no CORS headers: a pre-flight from another site cannot succeed")
    r.read()
    _, s, _ = req("GET", "/api/settings")
    check(s["login_enabled"] and req("GET", "/api/auth/session")[1]["local"], "account exists with local bypass")

    print("[token never sent to another server]")
    code, body, _ = post("/api/settings", {"server": "10.99.99.99:32400"})
    check(code == 400 and "token" in body["error"], f"new server without its own token refused ({body})")
    check(post("/api/settings", {"server": "10.99.99.99:32400", "server_token": ""})[0] == 400, "empty token counts as missing")
    code, opts, _ = post("/api/settings", {"server": "https://localhost:32400", "server_token": "test"})
    check(code == 200 and opts["ssl"] and not opts["allow_insecure"], "manual HTTPS verifies certificates")
    post("/api/settings", {"allow_insecure": True})
    code, opts, _ = post("/api/settings", {"server": "https://localhost:32401", "server_token": "test2"})
    check(code == 200 and not opts["allow_insecure"], "changing server clears certificate exception")
    print("[concurrent server changes keep credentials paired]")
    with ThreadPoolExecutor(max_workers=2) as pool:
        for i in range(6):
            old = f"localhost:{32401 + i}"
            new = f"localhost:{32402 + i}"
            switch = pool.submit(post, "/api/settings", {"server": new, "server_token": f"token-{i}"})
            edit = pool.submit(post, "/api/settings", {"server": old, "logging": False})
            check(switch.result()[0] == 200 and edit.result()[0] in (200, 400), "concurrent updates resolved")
            with open(os.path.join(CFG, "settings.json"), encoding="utf-8") as saved:
                settings = json.load(saved)
            check((settings["server"], settings["server_token"]) == (new, f"token-{i}"),
                  "stale edit cannot move the new token to the previous server")
    post("/api/settings", {"ssl": False})
    code, s, _ = post("/api/settings", {"server": f"127.0.0.1:{MOCK_PORT}", "server_token": "srvtoken"})
    check(code == 200 and s["configured"], "configuring with a token works")
    check(post("/api/settings", {"server": f"127.0.0.1:{MOCK_PORT}", "ssl": False})[0] == 200, "editing options for the same server needs no token again")
    check(post("/api/settings", {"server": f"127.0.0.1:{MOCK_PORT}".upper()})[0] == 200, "same host in different case counts as the same server")
    check(b"srvtoken" not in json.dumps(req("GET", "/api/settings")[1]).encode(), "token never returned to the browser")

    print("[shutdown mid-download keeps a resumable partial]")
    check(req("GET", "/api/settings")[1]["auto_resume"] is False, "automatic resume is opt-in")
    check(post("/api/settings", {"logging": True})[0] == 200, "enable shutdown logging")
    post("/api/download", {"media_type": "movie", "scope": "item", "id": "15"})
    for _ in range(80):
        _, j, _ = req("GET", "/api/download/status")
        if j["state"] == "transferring" and j["bytes_done"] > 60_000:
            break
        time.sleep(0.1)
    t0 = time.time()
    app.send_signal(signal.SIGTERM)
    try:
        app.wait(15)
        exited = True
    except Exception:
        exited = False
    check(exited and time.time() - t0 < 10, f"SIGTERM stops the app promptly ({time.time() - t0:.1f}s)")
    with open(os.path.join(CFG, "saverrLog.txt")) as f:
        check("download failed: Saverr stopped during a download" in f.read(), "normal stop logged")
    part = os.path.join(DL, "incomplete", "movies", "slow-movie.mkv.part")
    check(os.path.exists(part) and os.path.exists(part + ".meta"), "partial file and sidecar left in incomplete/")
    size_at_stop = os.path.getsize(part)
    check(0 < size_at_stop < 2_000_000, f"partial holds {size_at_stop} bytes")
    with open(part, "rb") as f:
        check(f.read() == expected("/library/parts/105/1/slow-movie.mkv", 2_000_000)[:size_at_stop], "partial content is a correct prefix of the file")
    # A long transfer can keep writing data long after its metadata was created.
    expired = time.time() - 8 * 24 * 3600
    os.utime(part + ".meta", (expired, expired))
    app = start_app()
    check(os.path.isfile(part + ".meta"), "recent partial keeps its older metadata on startup")
    check(not req("GET", "/api/auth/session")[1]["setup"], "saved account survives restart")
    check(post("/api/auth/login", credentials)[0] == 200, "saved password works after restart")
    status = req("GET", "/api/download/status")[1]
    pending = status["recovery"]
    check(not status["active"] and pending["file"] == "slow-movie.mkv" and pending["state"] == "interrupted",
          "restart offers the interrupted movie without downloading")
    recover = "/api/download/recover"
    choice = {"ticket": pending["ticket"], "action": "resume"}
    check(post(recover, dict(choice, ticket="stale"))[0] == 409, "stale recovery request rejected")
    check(post("/api/settings", {"movie_path": "changed"})[0] == 200, "change destination")
    check(post(recover, choice)[0] == 400, "changed destination prevents replay")
    check(post("/api/settings", {"movie_path": ""})[0] == 200, "restore destination")
    check(post(recover, choice)[0] == 200, "resume using the recovery prompt")
    j = wait_job()
    check(j["state"] == "completed", f"download after restart completes ({j['state']} {j['message']})")
    with open(os.path.join(DL, "movies", "slow-movie.mkv"), "rb") as f:
        check(f.read() == expected("/library/parts/105/1/slow-movie.mkv", 2_000_000), "resumed file byte-exact")
    ranges = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{MOCK_PORT}/__stats").read())["ranges"]
    check(size_at_stop in ranges, f"it resumed at byte {size_at_stop}")
    left = [os.path.join(r, f) for r, _, fs in os.walk(os.path.join(DL, "incomplete")) for f in fs]
    check(not left, f"no files left in incomplete/ afterwards {left}")
    timing = j["timing"]
    check(timing["resumed_at"] == size_at_stop and timing["finalize_ms"] >= timing["sync_ms"],
          "diagnostics show the resumed offset and final sync time")
    check(not timing["copied"], "same-volume transfer reported without a copy")
    check("recovery" not in j and not os.path.exists(os.path.join(CFG, "download.json")),
          "successful download clears recovery")

    print("[cancel interrupted download after restart]")
    with open(os.path.join(CFG, "saverrLog.txt")) as f:
        check('User selected Resume for download "slow-movie.mkv"' in f.read(), "manual resume logged")
    # Keep the completed original so the new transfer has a different destination.
    original = os.path.join(DL, "movies", "slow-movie.mkv")
    saved = original + ".saved"
    os.rename(original, saved)
    check(post("/api/download", {"media_type": "movie", "scope": "item", "id": "15"})[0] == 200,
          "start transfer to cancel")
    for _ in range(100):
        if os.path.exists(part) and os.path.getsize(part) > 60000:
            break
        time.sleep(0.05)
    app.terminate()
    app.wait(15)
    os.rename(saved, original)
    other = part + ".other.part"
    with open(other, "wb") as f:
        f.write(b"unrelated")
    app = start_app()
    pending = req("GET", "/api/download/status")[1]["recovery"]
    choice = {"ticket": pending["ticket"], "action": "cancel"}
    check(post(recover, dict(choice, ticket="stale"))[0] == 409 and os.path.exists(part),
          "stale cancel cannot delete the partial")
    check(post(recover, choice)[0] == 200, "cancel from the recovery prompt")
    check(not os.path.exists(part) and not os.path.exists(part + ".meta"), "cancel removes both staging files")
    check(not os.path.exists(os.path.join(CFG, "download.json")) and
          "recovery" not in req("GET", "/api/download/status")[1], "cancel clears persisted recovery")
    check(post(recover, choice)[0] == 409, "consumed cancel ticket cannot be replayed")
    with open(original, "rb") as f:
        check(f.read() == expected("/library/parts/105/1/slow-movie.mkv", 2_000_000), "completed file preserved")
    with open(other, "rb") as f:
        check(f.read() == b"unrelated", "unrelated partial preserved")
    os.remove(other)
    with open(os.path.join(CFG, "saverrLog.txt")) as f:
        check(f.read().count('User selected Cancel for download "slow-movie.mkv"') == 1, "successful cancel logged once")

    print("[automatic recovery after a forced stop]")
    os.remove(os.path.join(DL, "movies", "slow-movie.mkv"))
    check(post("/api/settings", {"auto_resume": True})[0] == 200, "enable automatic resume")
    check(post("/api/download", {"media_type": "movie", "scope": "item", "id": "15"})[0] == 200,
          "start another transfer")
    for _ in range(100):
        if os.path.exists(part) and os.path.getsize(part) > 60000:
            break
        time.sleep(0.05)
    app.kill()
    app.wait(15)
    offset = os.path.getsize(part)
    check(0 < offset < 2000000, "force kill leaves a partial")
    # Exercise the reverse timestamp order with automatic recovery.
    os.utime(part, (expired, expired))
    app = start_app()
    j = wait_job()
    check(j["state"] == "completed" and j["timing"]["resumed_at"] == offset,
          "automatic restart continues at the actual saved offset")
    with open(os.path.join(DL, "movies", "slow-movie.mkv"), "rb") as f:
        check(f.read() == expected("/library/parts/105/1/slow-movie.mkv", 2_000_000), "automatic recovery byte-exact")
    with open(os.path.join(CFG, "saverrLog.txt")) as f:
        check(f.read().count("download failed: Saverr stopped unexpectedly") == 1, "forced stop logged on startup")

    print("[direct environment credentials override the UI account]")
    app.terminate()
    app.wait(15)
    switch_log = os.path.join(tmp, "switch.log")
    with open(switch_log, "wb") as log:
        app = start_app(stdout=log, RUST_LOG="info", SAVERR_USER="environment", SAVERR_PASSWORD="replacement password")
    check(req("GET", "/api/status")[0] == 401, "direct override ignores UI bypass")
    check(post("/api/auth/login", credentials)[0] == 401, "UI account suspended")
    code, _, hdr = post("/api/auth/login", {"username": "environment", "password": "replacement password"})
    check(code == 200, "environment credentials accepted")
    direct = {"Cookie": hdr["Set-Cookie"].split(";")[0]}
    check(req("GET", "/api/settings", headers=direct)[1]["credential_source"] == "Docker credentials",
          "active account source visible")
    check(post(route, change, headers=direct)[0] == 403, "UI password cannot change Docker bypass")
    app.terminate()
    app.wait(15)
    with open(switch_log, "ab") as log:
        app = start_app(stdout=log, RUST_LOG="info", SAVERR_USER="", SAVERR_PASSWORD="")
    check(req("GET", "/api/settings")[1]["credential_source"] == "Saved Saverr account",
          "blank overrides restore saved account and bypass")
    check(post("/api/auth/login", credentials)[0] == 200, "saved credentials still work after removing override")

    print("[mounted credentials]")
    app.terminate()
    app.wait(15)
    with open(switch_log, encoding="utf-8") as log:
        logins = [line for line in log if 'action="login"' in line]
    check(len(logins) == 3 and all('source="Docker credentials"' in line for line in logins[:2])
          and 'source="Saved Saverr account"' in logins[2],
          "failed and successful logins identify the active credential source across restarts")
    user_path = os.path.join(tmp, "login-name")
    pass_path = os.path.join(tmp, "login-password")
    with open(user_path, "w") as f:
        f.write("external\n")
    with open(pass_path, "w") as f:
        f.write("mounted password\n")
    log_path = os.path.join(tmp, "auth.log")
    with open(log_path, "wb") as log:
        app = start_app(stdout=log, RUST_LOG="info", SAVERR_USER_FILE=user_path, SAVERR_PASSWORD_FILE=pass_path)
    check(req("GET", "/api/status")[0] == 401, "external credentials disable saved local bypass")
    check(req("POST", "/api/auth/login", credentials)[0] == 403, "login without CSRF header blocked")
    check(post("/api/auth/login", {})[0] == 422, "incomplete login rejected")
    check(post("/api/auth/login", credentials)[0] == 401, "saved credentials suspended during override")
    code, _, hdr = post("/api/auth/login", {"username": "external", "password": "mounted password"})
    check(code == 200, "mounted credentials accepted without trailing newline")
    external = {"Cookie": hdr["Set-Cookie"].split(";")[0]}
    preference = {"password": "mounted password", "local_bypass": True}
    check(post(route, dict(preference, password="wrong"), headers=external)[0] == 403,
          "rejected settings change cannot enable bypass")
    for enabled in (True, True, False):
        check(post(route, dict(preference, local_bypass=enabled), headers=external)[0] == 200,
              f"Docker account saves local bypass {enabled}")
    check(post("/api/auth/logout", headers=external)[0] == 200, "sign out")
    check(req("GET", "/api/status", headers=external)[0] == 401, "signed-out session revoked")
    check(post("/api/auth/logout", headers=external)[0] == 200, "repeated sign out is harmless")
    code, _, hdr = post("/api/auth/login", {"username": "external", "password": "mounted password"})
    check(code == 200, "can sign back in")
    new_cookie = hdr["Set-Cookie"].split(";")[0]
    check(post(route, preference, headers={"Cookie": new_cookie})[0] == 200, "restore bypass for restart")
    with open(os.path.join(CFG, "external-access.json")) as f:
        check(json.load(f) == {"username": "external", "local_bypass": True}, "external preference contains no secrets")
    app.terminate()
    app.wait(15)
    with open(log_path, encoding="utf-8") as log:
        events = [line for line in log if 'action=' in line]
    attempts = [line for line in events if "authentication attempt" in line]
    changes = [line for line in events if 'action="local_bypass"' in line]
    check(len(changes) == 3 and all(f"enabled={value}" in line for line, value in
          zip(changes, ("true", "false", "true"))), "only effective bypass changes logged")
    check(sum('action="logout"' in line for line in events) == 1, "only active sign out logged")
    check(all("ip=127.0.0.1" in line for line in events), "audit entries include the peer IP")
    check(all('source="Docker credentials"' in line for line in events), "audit entries identify mounted credentials")
    check(all('via="settings"' in line for line in changes), "bypass changes identify where they were made")
    check(len(attempts) == 5, "one log entry per login attempt")
    for line, status in zip(attempts, (403, 422, 401, 200, 200)):
        outcome = "success" if status == 200 else "failure"
        check(f'status={status}' in line and f'outcome="{outcome}"' in line
              and 'action="login"' in line and "ip=127.0.0.1" in line, f"logged login outcome {status}")
    check(all(value not in line for line in events for value in
              ("external", "mounted password", credentials["username"], credentials["password"],
               external["Cookie"].split("=", 1)[1], new_cookie.split("=", 1)[1])),
          "audit logs exclude credentials and session tokens")
    app = start_app(SAVERR_USER_FILE=user_path, SAVERR_PASSWORD_FILE=pass_path)
    check(req("GET", "/api/status")[0] == 200, "Docker bypass survives restart")

    print(f"\n{checks - len(failures)}/{checks} checks passed")


try:
    main()
except Exception as e:
    import traceback
    traceback.print_exc()
    failures.append(f"exception: {e}")
finally:
    for p in procs:
        if p.poll() is None:
            p.terminate()
    for p in procs:
        try:
            p.wait(5)
        except Exception:
            p.kill()
    shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if failures else 0)
