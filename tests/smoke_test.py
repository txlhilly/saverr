#!/usr/bin/env python3
"""End-to-end test: starts mock_plex.py and the saverr binary, then drives the HTTP API.

The binary must be built with the testing-only switch, which lets this script point the app at
temporary folders, another port and the mock plex.tv (the normal build ignores those variables):

    cargo build --release --features dev-overrides
    python3 tests/smoke_test.py target/release/saverr
"""
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = sys.argv[1] if len(sys.argv) > 1 else "saverr"
MOCK_PORT, APP_PORT = 32499, 18080
BASE = f"http://127.0.0.1:{APP_PORT}"
AUTH = ""

tmp = tempfile.mkdtemp(prefix="saverr-smoke-")
CFG, DL = os.path.join(tmp, "config"), os.path.join(tmp, "downloads")
procs, failures, checks = [], [], 0


def check(cond, label):
    global checks
    checks += 1
    print(("  ok   " if cond else "  FAIL ") + label, flush=True)
    if not cond:
        failures.append(label)


def call(method, path, body=None, auth=True, raw=False):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if body is not None:
        req.add_header("Content-Type", "application/json")
    if method != "GET":
        req.add_header("X-Saverr-Request", "1")  # required on every state-changing request
    if auth:
        req.add_header("Cookie", AUTH)
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            payload = r.read()
            if raw or "json" not in (r.headers.get("Content-Type") or ""):
                return r.status, payload, r.headers
            return r.status, json.loads(payload or b"null"), r.headers
    except urllib.error.HTTPError as e:
        payload = e.read()
        try:
            return e.code, json.loads(payload), e.headers
        except Exception:
            return e.code, payload, e.headers


def call_raw(method, path, body=None, csrf=True, origin=None):
    """Like call() but lets a test leave out the CSRF header or add an Origin."""
    req = urllib.request.Request(BASE + path, data=json.dumps(body).encode(), method=method)
    req.add_header("Content-Type", "application/json")
    req.add_header("Cookie", AUTH)
    if csrf:
        req.add_header("X-Saverr-Request", "1")
    if origin:
        req.add_header("Origin", origin)
    try:
        with urllib.request.urlopen(req, timeout=20) as r:
            return r.status, r.read(), r.headers
    except urllib.error.HTTPError as e:
        return e.code, e.read(), e.headers


def expected(key, size):
    seed = hashlib.sha256(key.encode()).digest()
    return (seed * (size // len(seed) + 1))[:size]


def wait_job(states=("completed", "failed", "cancelled"), timeout=30):
    end = time.time() + timeout
    while time.time() < end:
        _, j, _ = call("GET", "/api/download/status")
        if j["state"] in states:
            return j
        time.sleep(0.2)
    raise TimeoutError(f"job did not reach {states}: {j}")


def read(*parts):
    with open(os.path.join(DL, *parts), "rb") as f:
        return f.read()


def tree():
    out = []
    for root, _, files in os.walk(DL):
        for f in files:
            out.append(os.path.relpath(os.path.join(root, f), DL).replace(os.sep, "/"))
    return sorted(out)


def main():
    global AUTH
    env = dict(os.environ, SAVERR_PORT=str(APP_PORT), SAVERR_BIND="127.0.0.1", SAVERR_CONFIG_DIR=CFG,
               SAVERR_DOWNLOAD_DIR=DL, SAVERR_PLEX_TV_URL=f"http://127.0.0.1:{MOCK_PORT}",
               SAVERR_USER="admin", SAVERR_PASSWORD="s3cret", RUST_LOG="warn",
               SAVERR_STALL_SECS="1", SAVERR_RETRY_MS="100,100,100")
    # Older versions wrote the three folder fields as empty strings on every settings save.
    os.makedirs(CFG, exist_ok=True)
    with open(os.path.join(CFG, "settings.json"), "w") as f:
        json.dump({"movie_path": "", "show_path": "", "artist_path": "", "client_id": "legacy"}, f)
    procs.append(subprocess.Popen([sys.executable, os.path.join(HERE, "mock_plex.py"), str(MOCK_PORT)],
                                  stdout=subprocess.DEVNULL))
    env.pop("SAVERR_USER_FILE", None)
    env.pop("SAVERR_PASSWORD_FILE", None)
    procs.append(subprocess.Popen([BIN], env=env))
    for url in (f"http://127.0.0.1:{MOCK_PORT}/__stats", f"{BASE}/healthz"):
        for _ in range(100):
            try:
                urllib.request.urlopen(url, timeout=1)
                break
            except Exception:
                time.sleep(0.1)
        else:
            raise RuntimeError(f"{url} did not come up (was the binary built with --features dev-overrides?)")

    print("[auth & static]")
    creds = {"username": "admin", "password": "s3cret"}
    check(call("GET", "/", auth=False)[0] == 200, "sign-in page is public")
    check(call("GET", "/api/status", auth=False)[2].get("WWW-Authenticate") is None, "no browser login prompt")
    check(call("POST", "/api/auth/login", dict(creds, password="wrong"), auth=False)[0] == 401, "incorrect password refused")
    code, _, hdr = call("POST", "/api/auth/login", creds, auth=False)
    check(code == 200 and "HttpOnly" in hdr["Set-Cookie"] and "SameSite=Strict" in hdr["Set-Cookie"], "session cookie issued")
    AUTH = hdr["Set-Cookie"].split(";")[0]
    check(call("GET", "/api/status")[0] == 200, "session permits API access")
    check(call("POST", "/api/auth/logout", {})[0] == 200, "logout accepted")
    check(call("GET", "/api/status")[0] == 401, "logged-out session rejected")
    AUTH = call("POST", "/api/auth/login", creds, auth=False)[2]["Set-Cookie"].split(";")[0]
    check(call("GET", "/api/status", auth=False)[0] == 401, "API requires login when SAVERR_USER is set")
    check(call("GET", "/healthz", auth=False)[0] == 200, "/healthz is open")
    code, body, hdr = call("GET", "/", raw=True)
    check(code == 200 and b"Saverr" in body, "index.html served")
    check("default-src 'self'" in (hdr.get("Content-Security-Policy") or ""), "CSP header present")
    c, b, h = call("GET", "/app.js", raw=True)
    etag = h.get("ETag")
    check(c == 200 and etag and h.get("Cache-Control") == "no-cache", f"static assets revalidate (ETag {etag}, {h.get('Cache-Control')})")
    req = urllib.request.Request(BASE + "/app.js", headers={"Cookie": AUTH, "If-None-Match": etag})
    try:
        urllib.request.urlopen(req, timeout=5)
        not_modified = False
    except urllib.error.HTTPError as e:
        not_modified = e.code == 304
    check(not_modified, "unchanged asset answered with 304")
    check(b"txlhilly/saverr" in call("GET", "/", raw=True)[1], "Help link points at this project")
    for img in ("plex-logo.png", "loading.png", "settings.png", "favicon.ico"):
        c, b, h = call("GET", "/img/" + img, raw=True)
        check(c == 200 and len(b) > 100, f"image served: {img} ({h.get('Content-Type')})")
    check(call("GET", "/../../etc/passwd", raw=True)[0] in (400, 404), "path traversal on static files rejected")

    print("[settings & plex.tv sign-in]")
    _, st, _ = call("GET", "/api/status")
    check(st["configured"] is False and "not fully configured" in st["message"], "starts unconfigured")
    _, pin, _ = call("POST", "/api/auth/pin")
    check(pin["code"] == "ABCD1234" and "app.plex.tv/auth" in pin["auth_url"], "PIN created with auth URL")
    linked = False
    for _ in range(5):
        _, r, _ = call("POST", "/api/auth/pin/check", {"id": pin["id"], "code": pin["code"]})
        if r["linked"]:
            linked = True
            check(r["user"] == "tester", "PIN linked, username resolved")
            break
    check(linked, "PIN eventually approved")
    check(call("POST", "/api/auth/pin/check", {"id": pin["id"], "code": pin["code"]})[0] == 400, "used PIN rejected")
    _, s, _ = call("GET", "/api/settings")
    check(s["has_user_token"] and "user_token" not in s and "server_token" not in s, "tokens never exposed to the browser")
    _, sv, _ = call("GET", "/api/servers")
    check([x["name"] for x in sv["servers"]] == ["Mock Plex", "Mock Plex", "NoToken Plex"],
          "discovery excludes players and servers without an ID")
    check(all(value not in json.dumps(sv) for value in ("access_token", "srvtoken", "other-token")),
          "server access tokens not exposed")
    server, _, no_token = sv["servers"]
    local = {"id": server["id"], "connection": server["connections"][0]}
    secure = {"id": server["id"], "connection": server["connections"][1]}

    def discovery(mode):
        urllib.request.urlopen(f"http://127.0.0.1:{MOCK_PORT}/__control?discovery={mode}", timeout=3).close()

    discovery("reverse")
    code, s, _ = call("POST", "/api/servers/select", secure)
    check(code == 200 and s["ssl"] and s["server"] == f"mock.plex.direct:{MOCK_PORT}",
          "reordered connections preserve the selected HTTPS hostname and port")
    code, s, _ = call("POST", "/api/servers/select", local)
    check(code == 200 and s["configured"] and not s["ssl"] and s["server"] == f"127.0.0.1:{MOCK_PORT}",
          "reordered connections preserve the selected HTTP endpoint")
    settings_path = os.path.join(CFG, "settings.json")
    with open(settings_path, "rb") as f:
        before_selection = f.read()
    for mode in ("removed", "missing", "duplicate"):
        discovery(mode)
        code, error, _ = call("POST", "/api/servers/select", secure)
        check(code == 409 and "List Servers" in error["error"],
              f"discovery change ({mode}) prompts refresh despite another server with the same name")
    discovery("normal")
    changed = dict(secure["connection"], host=f"changed.plex.direct:{MOCK_PORT}")
    check(call("POST", "/api/servers/select", dict(secure, connection=changed))[0] == 409,
          "a different HTTPS hostname cannot be substituted for the selected connection")
    with open(settings_path, "rb") as f:
        check(f.read() == before_selection, "rejected selections leave saved settings intact")
    check(call("GET", "/api/settings")[1] == s, "rejected selections leave active settings intact")
    check(call("POST", "/api/servers/test")[1].get("ok") is True, "test connection ok (POST)")
    check(call("GET", "/api/servers/test")[0] in (404, 405), "test connection is no longer a GET")
    check(call("POST", "/api/auth/token", {"token": "bogus"})[0] == 502, "bad manual token rejected")
    check(call("POST", "/api/settings", {"server": "evil.com/x?y"})[0] == 400, "malformed server rejected")
    perms = oct(os.stat(os.path.join(CFG, "settings.json")).st_mode & 0o777)
    check(perms == "0o600", f"settings.json is owner-only ({perms})")

    print("[default folders and incomplete staging]")
    _, s, _ = call("GET", "/api/settings")
    check(s["paths"] == {"movie": DL + "/movies", "show": DL + "/tv-shows", "artist": DL + "/albums"},
          "legacy settings with empty folder values still resolve to movies, tv-shows and albums")
    check(s["defaults"] == s["paths"], "UI is told the defaults so it can show them")
    check(all(os.path.isdir(os.path.join(DL, d)) for d in ("movies", "tv-shows", "albums", "incomplete")),
          "folders created automatically at startup")
    check("incomplete" not in json.dumps(s), "incomplete folder is not exposed in settings")
    check(call("POST", "/api/settings", {"movie_path": "incomplete"})[0] == 400, "'incomplete' is reserved")
    code, s, _ = call("POST", "/api/settings", {"movie_path": DL + "/custom/new/dir"})
    check(code == 200 and os.path.isdir(os.path.join(DL, "custom", "new", "dir")), "missing folder is created when saved")
    call("POST", "/api/settings", {"movie_path": "movies"})
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "15"})
    for _ in range(80):
        _, j, _ = call("GET", "/api/download/status")
        if j["state"] == "transferring" and j["bytes_done"] > 50_000:
            break
        time.sleep(0.1)
    inc = os.path.join(DL, "incomplete", "movies", "slow-movie.mkv.part")
    check(os.path.exists(inc), "in-progress file is staged under incomplete/movies")
    check(not os.path.exists(os.path.join(DL, "movies", "slow-movie.mkv")), "nothing appears in the Movies folder until finished")
    j = wait_job()
    check(j["state"] == "completed" and "movies/slow-movie.mkv" in tree(), "finished movie moved into the Movies folder")
    check(read("movies", "slow-movie.mkv") == expected("/library/parts/105/1/slow-movie.mkv", 2_000_000), "moved file byte-exact")
    check(not os.path.exists(inc), "staged file removed after the move")
    call("POST", "/api/download", {"media_type": "show", "scope": "season", "id": "21"})
    j = wait_job()
    check(j["state"] == "completed" and "tv-shows/Breaking Bad/Season 1/S01E01 HD.mkv" in tree(), "TV season lands in tv-shows/Show/Season")
    check(not os.path.exists(os.path.join(DL, "incomplete", "tv-shows", "Breaking Bad")), "empty staging folders cleaned up")
    call("POST", "/api/download", {"media_type": "artist", "scope": "season", "id": "31"})
    j = wait_job()
    check(j["state"] == "completed" and "albums/Daft Punk/Discovery/01 One More Time.mp3" in tree(), "music lands in albums/Artist/Album")
    # From here on the older tests expect files directly in the download root, which is chosen
    # explicitly by entering the download folder itself.
    code, s, _ = call("POST", "/api/settings", {"movie_path": DL, "show_path": DL, "artist_path": DL})
    check(code == 200 and s["paths"] == {"movie": DL, "show": DL, "artist": DL}, "entering the download folder itself selects the root")
    for d in ("movies", "tv-shows", "albums"):
        shutil.rmtree(os.path.join(DL, d))
    shutil.rmtree(os.path.join(DL, "custom"))

    print("[search]")
    _, r, _ = call("GET", "/api/search?type=movie&q=the%20matrix")
    check([i["title"] for i in r["items"]] == ["The Matrix"], "'the matrix' finds The Matrix (article stripped)")
    _, r, _ = call("GET", "/api/search?type=movie&q=inception")
    check(len(r["items"]) == 1 and r["items"][0]["year"] == 2010 and r["items"][0]["content_rating"] == "PG-13", "movie metadata mapped")
    _, r, _ = call("GET", "/api/search?type=movie&q=2001")
    check(len(r["items"]) == 1, "digit search uses the # index")
    _, r, _ = call("GET", "/api/search?type=show&q=breaking")
    check(len(r["items"]) == 1 and r["items"][0]["id"] == "20", "TV search")
    _, r, _ = call("GET", "/api/search?type=artist&q=daft")
    check(len(r["items"]) == 1 and r["items"][0]["id"] == "30", "artist search")
    _, r, _ = call("GET", "/api/search?type=movie&q=zzzz")
    check(r["items"] == [], "no results -> empty list")
    check(call("GET", "/api/search?type=movie&q=%20")[0] == 400, "empty query rejected")
    _, r, _ = call("GET", "/api/children?id=20")
    check([i["title"] for i in r["items"]] == ["Season 1", "Season 2"], "seasons list hides Plex 'All episodes' pseudo entry")
    _, r, _ = call("GET", "/api/children?id=21")
    check([i["index"] for i in r["items"]] == [1, 2], "episodes of a season")
    check(call("GET", "/api/children?id=../x")[0] == 400, "non-numeric id rejected")
    c, img, h = call("GET", "/api/thumb?id=10", raw=True)
    check(c == 200 and h.get("Content-Type") == "image/png", "thumbnail proxied")

    print("[download: single movie]")
    check(call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "11"})[0] == 200, "start movie download")
    j = wait_job()
    check(j["state"] == "completed", f"movie completed ({j['state']} {j['message']})")
    name = "The Matrix Reloaded 1080p.mkv"
    check(name in tree(), f"file name sanitised -> {name}")
    check(read(name) == expected("/library/parts/101/1/Matrix.mkv", 150_000), "file content byte-exact")
    check(not [f for f in tree() if f.endswith(".part")], "no .part files left")

    print("[download: failure modes]")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "14"})
    j = wait_job()
    check(j["state"] == "failed" and "File not found" in j["message"], f"404 -> failed with message ({j['message']})")
    check(call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "../../x"})[0] == 400, "bad id rejected")
    check(call("POST", "/api/download", {"media_type": "movie", "scope": "all", "id": "10"})[0] == 200, "movie+all accepted for planning")
    j = wait_job()
    check(j["state"] == "failed", "movie with scope=all fails cleanly")

    print("[download: TV season, then everything]")
    call("POST", "/api/download", {"media_type": "show", "scope": "season", "id": "21"})
    j = wait_job()
    check(j["state"] == "completed" and j["files_done"] == 2 and j["unit"] == "Episodes", f"season done ({j['files_done']} files)")
    want = ["Breaking Bad/Season 1/S01E01 HD.mkv", "Breaking Bad/Season 1/S01E02.mkv"]
    check([f for f in tree() if f.startswith("Breaking")] == want, "Show/Season folder layout")
    call("POST", "/api/download", {"media_type": "show", "scope": "season", "id": "21"})
    j = wait_job()
    check(j["state"] == "completed" and j["files_total"] == 0 and j["skipped"] == 2, "re-download skips existing files")
    call("POST", "/api/download", {"media_type": "show", "scope": "all", "id": "20"})
    j = wait_job()
    check(j["state"] == "completed" and j["files_done"] == 1 and j["skipped"] == 2, f"all seasons fetches only missing ({j['files_done']} new, {j['skipped']} skipped)")
    check("Breaking Bad/Season 2/S02E01.mkv" in tree(), "season 2 episode present")

    print("[download: music]")
    call("POST", "/api/download", {"media_type": "artist", "scope": "all", "id": "30"})
    j = wait_job()
    check(j["state"] == "completed" and j["files_done"] == 3 and j["unit"] == "Tracks", "all albums done")
    check("Daft Punk/Discovery/02 Aerodynamic.mp3" in tree() and "Daft Punk/Homework/01 Revolution 909.mp3" in tree(), "Artist/Album folder layout")
    check(read("Daft Punk", "Homework", "01 Revolution 909.mp3") == expected("/library/parts/3210/1/t3.mp3", 22_000), "track content byte-exact")

    print("[pause / resume]")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "15"})
    for _ in range(50):
        _, j, _ = call("GET", "/api/download/status")
        if j["state"] == "transferring" and j["bytes_done"] > 50_000:
            break
        time.sleep(0.1)
    check(call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "10"})[0] == 409, "second download while active -> 409")
    check(call("POST", "/api/download/pause")[0] == 200, "pause accepted")
    j = wait_job(("paused",), 10)
    frozen = j["bytes_done"]
    time.sleep(1.0)
    _, j2, _ = call("GET", "/api/download/status")
    check(j2["state"] == "paused" and j2["bytes_done"] == frozen and 0 < frozen < 2_000_000, f"paused and frozen at {frozen} bytes")
    part_files = [f for f in tree() if f.endswith(".part")]
    check(len(part_files) == 1, f"partial file kept while paused: {part_files}")
    # Reuse this real partial and its metadata for the cancellation race below.
    paused_path = part_files[0]
    paused_data = read(paused_path)
    paused_meta = read(paused_path + ".meta")
    check(call("POST", "/api/download/resume")[0] == 200, "resume accepted")
    j = wait_job()
    check(j["state"] == "completed", f"resumed download completed ({j['state']} {j['message']})")
    check(read("slow-movie.mkv") == expected("/library/parts/105/1/slow-movie.mkv", 2_000_000), "resumed file byte-exact (Range worked)")
    _, stats, _ = call("GET", "/api/status")  # keep session alive
    ranges = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{MOCK_PORT}/__stats").read())["ranges"]
    check(any(r > 0 for r in ranges), f"server saw a Range request at offset {ranges}")

    print("[cancel]")
    os.remove(os.path.join(DL, "slow-movie.mkv"))
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "15"})
    for _ in range(50):
        _, j, _ = call("GET", "/api/download/status")
        if j["state"] == "transferring" and j["bytes_done"] > 20_000:
            break
        time.sleep(0.1)
    check(call("POST", "/api/download/cancel")[0] == 200, "cancel accepted")
    j = wait_job()
    check(j["state"] == "cancelled", "job cancelled")
    check("slow-movie.mkv" not in tree() and not [f for f in tree() if f.endswith(".part")], "partial file deleted on cancel")
    check(call("POST", "/api/download/cancel")[0] == 409, "cancel with nothing running -> 409")

    print("[cancel while waiting for Plex]")
    mock = f"http://127.0.0.1:{MOCK_PORT}"
    for phase, collision in (("metadata", False), ("parts", True), ("parts", False)):
        if phase == "parts":
            # Same path, server and size. Only the Plex part identity differs.
            sidecar = paused_meta
            if collision:
                sidecar = json.dumps(dict(json.loads(paused_meta),
                                          key="/library/parts/999/1/slow-movie.mkv")).encode()
            path = os.path.join(DL, paused_path)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "wb") as f:
                f.write(paused_data)
            with open(path + ".meta", "wb") as f:
                f.write(sidecar)
        urllib.request.urlopen(f"{mock}/__control?delay={phase}", timeout=3).close()
        code, _, _ = call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "15"})
        check(code == 200, f"started job for delayed {phase}")
        for _ in range(50):
            with urllib.request.urlopen(f"{mock}/__stats", timeout=3) as response:
                if json.load(response).get("waiting") == phase:
                    break
            time.sleep(0.05)
        else:
            raise TimeoutError(f"mock never received {phase} request")
        check(call("POST", "/api/download/cancel")[0] == 200, f"cancel accepted during {phase}")
        cancelled = wait_job(timeout=3)
        check(cancelled["state"] == "cancelled", f"cancelled before {phase} response")
        if collision:
            check(paused_path in tree() and paused_path + ".meta" in tree() and
                  read(paused_path) == paused_data and read(paused_path + ".meta") == sidecar,
                  "cancel before headers preserves unrelated same-name partial and metadata byte-for-byte")
            check(bool(cancelled["message"]), "skipped cleanup reported to the user")
        elif phase == "parts":
            check(paused_path not in tree() and paused_path + ".meta" not in tree(),
                  "cancel before headers removes matching partial and metadata")
        check("slow-movie.mkv" not in tree(), "no cancelled download published")

    print("[per-media-type folders]")
    _, s, _ = call("GET", "/api/settings")
    check(s["paths"] == {"movie": DL, "show": DL, "artist": DL}, "all types currently set to the root")
    for bad in ("../outside", "/etc", "a/../../b", DL + "/../x"):
        code, body, _ = call("POST", "/api/settings", {"movie_path": bad})
        check(code == 400, f"folder '{bad.replace(DL, '<dl>')}' rejected")
    check(call("GET", "/api/settings")[1]["paths"]["movie"] == DL, "rejected value was not saved")
    code, s, _ = call("POST", "/api/settings", {"movie_path": "movies", "show_path": DL + "/tv-shows"})
    check(code == 200 and s["paths"]["movie"] == DL + "/movies" and s["paths"]["show"] == DL + "/tv-shows",
          "relative and absolute folder forms both accepted")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "13"})
    check(wait_job()["state"] == "completed" and "movies/2001.mkv" in tree(), "movie saved into mapped Movies folder")
    call("POST", "/api/download", {"media_type": "show", "scope": "item", "id": "211"})
    wait_job()
    check("tv-shows/S01E01 HD.mkv" in tree(), "episode saved into mapped TV Shows folder")
    call("POST", "/api/download", {"media_type": "show", "scope": "season", "id": "22"})
    j = wait_job()
    check(j["state"] == "completed" and "tv-shows/Breaking Bad/Season 2/S02E01.mkv" in tree(), "bulk download nests under the mapped folder")
    call("POST", "/api/download", {"media_type": "artist", "scope": "item", "id": "311"})
    wait_job()
    check("01 One More Time.mp3" in tree(), "Artists set to the root saves directly in the download folder")
    code, s, _ = call("POST", "/api/settings", {"movie_path": "", "show_path": "   "})
    check(code == 200 and s["paths"]["movie"] == DL + "/movies" and s["paths"]["show"] == DL + "/tv-shows",
          "a blank box restores that type's default folder")
    check(s["paths"]["artist"] == DL, "other types are unaffected")
    os.remove(os.path.join(DL, "movies", "2001.mkv"))
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "13"})
    wait_job()
    check("movies/2001.mkv" in tree(), "after restoring the default, movies save to /downloads/movies again")

    print("[CSRF header, token handling]")
    code, _, _ = call_raw("POST", "/api/settings", {"logging": False}, csrf=False)
    check(code == 403, "POST without the custom header is refused")
    code, _, _ = call_raw("POST", "/api/settings", {"logging": False}, csrf=True, origin="http://evil.example")
    check(code == 403, "POST with a foreign Origin is refused")
    code, _, _ = call_raw("POST", "/api/settings", {"logging": False}, csrf=True, origin=BASE)
    check(code == 200, "POST with a matching Origin is accepted")
    code, body, _ = call("POST", "/api/settings", {"server": "127.0.0.1:9"})
    check(code == 400 and "token" in body["error"], f"pointing at a new server without its token is refused ({body})")
    check(call("GET", "/api/settings")[1]["server"] == f"127.0.0.1:{MOCK_PORT}", "server unchanged after the refused request")
    code, body, _ = call("POST", "/api/settings", {"server": "127.0.0.1:1", "server_token": "x"})
    check(code == 200, "new server with its own token accepted")
    code, body, _ = call("POST", "/api/servers/test")
    check(code == 502 and "refused" not in json.dumps(body).lower() and "tcp" not in json.dumps(body).lower(),
          f"unreachable server gives a short error, no OS detail ({body})")
    code, body, _ = call("POST", "/api/servers/select", {"id": no_token["id"], "connection": no_token["connections"][0]})
    check(code == 400 and "token" in body["error"], f"a server without an access token never falls back to the account token ({body})")
    code, s, _ = call("POST", "/api/servers/select", local)
    check(code == 200 and s["configured"] and s["allow_insecure"] is False, "re-selected the mock server; certificate checking on")
    code, s, _ = call("POST", "/api/settings", {"ssl": True, "allow_insecure": True})
    check(code == 200 and s["ssl"] and s["allow_insecure"], "self-signed option is saved separately from HTTPS")
    code, s, _ = call("POST", "/api/settings", {"ssl": False, "allow_insecure": False})
    check(s["ssl"] is False and s["allow_insecure"] is False and s["login_enabled"] is True, "settings expose login_enabled")

    print("[hostile server: redirects, huge answers, bad part keys]")
    def mock_stats():
        return json.loads(urllib.request.urlopen(f"http://127.0.0.1:{MOCK_PORT}/__stats").read())
    code, body, _ = call("GET", "/api/children?id=99")
    check(code == 502, f"cross-host redirect on a metadata call is not followed ({code})")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "45"})
    j = wait_job()
    check(j["state"] == "failed", f"cross-host redirect on a download is not followed ({j['state']}: {j['message']})")
    ev = mock_stats()["evil"]
    check(ev == [], f"the other host received nothing (no token leaked): {ev}")
    t0 = time.time()
    code, body, _ = call("GET", "/api/children?id=98")
    check(code == 502 and "too large" in json.dumps(body), f"oversized JSON answer refused ({code} {body}) in {time.time() - t0:.1f}s")
    for rk, label in (("17", "'..' in the part key"), ("18", "'%2e%2e' in the part key")):
        call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": rk})
        j = wait_job()
        check(j["state"] == "failed", f"{label} refused ({j['message']})")
    check(not [p for p in mock_stats()["paths"] if "passwd" in p], "no request for a traversal path ever reached the server")
    check(not [f for f in tree() if "passwd" in f or "evil" in f], "nothing written for those items")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "19"})
    j = wait_job()
    check(j["state"] == "failed" and "Not enough free space" in j["message"], f"insufficient disk space is reported up front ({j['message']})")
    check(not [f for f in tree() if f.endswith(".part")], "no partial file created for it")

    print("[reliability: retry, resume, verify]")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "41"})
    j = wait_job()
    check(j["state"] == "completed", f"dropped connection is retried automatically ({j['state']} {j['message']})")
    check(read("movies", "flaky-movie.mkv") == expected("/library/parts/141/1/flaky-movie.mkv", 300_000), "retried file byte-exact")
    check(any(r > 0 for r in mock_stats()["ranges"]), "the retry resumed with a Range request")
    check(not [f for f in tree() if f.endswith((".part", ".meta"))], "no .part/.meta files after success")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "42"})
    j = wait_job()
    check(j["state"] == "failed" and "500" in j["message"], f"HTTP 500 retried, then reported ({j['message']})")
    check(mock_stats()["hits"]["/library/parts/142/1/fail500.mkv"] == 4, "1 try + 3 retries")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "16"})
    j = wait_job()
    check(j["state"] == "failed" and "does not match" in j["message"], f"size different from the metadata is rejected ({j['message']})")
    check("movies/wrongsize.mkv" not in tree(), "mismatching file never gets its final name")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "43"})
    j = wait_job(timeout=60)
    check(j["state"] == "failed" and "partial file was kept" in j["message"], f"stalled transfer fails after retries and says the partial was kept ({j['message']})")
    kept = [f for f in tree() if f.startswith("incomplete/") and "stall.mkv" in f]
    check(sorted(kept) == ["incomplete/movies/stall.mkv.part", "incomplete/movies/stall.mkv.part.meta"], f"partial + sidecar kept after failure: {kept}")
    psize = os.path.getsize(os.path.join(DL, "incomplete", "movies", "stall.mkv.part"))
    check(10000 <= psize < 100_000, f"partial holds the bytes received so far ({psize})")
    check(j["recovery"]["state"] == "failed", "failed partial offers recovery")
    choice = {"ticket": j["recovery"]["ticket"], "action": "cancel"}
    meta = os.path.join(DL, "incomplete", "movies", "stall.mkv.part.meta")
    with open(meta) as f:
        original = json.load(f)
    with open(meta, "w") as f:
        json.dump(dict(original, key="/library/parts/999/1/other.mkv"), f)
    check(call("POST", "/api/download/recover", choice)[0] == 409, "refuse to cancel a different partial")
    check(os.path.getsize(meta[:-5]) == psize and "recovery" in call("GET", "/api/download/status")[1],
          "identity mismatch keeps the partial and prompt")
    with open(meta, "w") as f:
        json.dump(original, f)
    urllib.request.urlopen(f"http://127.0.0.1:{MOCK_PORT}/__control?stall_off=1")
    check(call("POST", "/api/download/recover", dict(choice, action="resume"))[0] == 200, "resume failed partial")
    j = wait_job()
    check(j["state"] == "completed" and read("movies", "stall.mkv") == expected("/library/parts/143/1/stall.mkv", 100_000), "next attempt resumed the kept partial; byte-exact")
    check(psize in mock_stats()["ranges"], f"resume started at byte {psize}, where the partial ended")
    # A partial that belongs to a different item must not be continued.
    os.makedirs(os.path.join(DL, "incomplete", "movies"), exist_ok=True)
    with open(os.path.join(DL, "incomplete", "movies", "stall.mkv.part"), "wb") as f:
        f.write(b"garbage that is not part of any real file")
    os.remove(os.path.join(DL, "movies", "stall.mkv"))
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "43"})
    j = wait_job()
    check(j["state"] == "completed" and read("movies", "stall.mkv") == expected("/library/parts/143/1/stall.mkv", 100_000), "unrecognised partial (no sidecar) discarded; clean download")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "44"})
    for _ in range(60):
        _, j, _ = call("GET", "/api/download/status")
        if j["state"] == "transferring" and j["bytes_done"] > 50_000:
            break
        time.sleep(0.1)
    call("POST", "/api/download/pause")
    wait_job(("paused",), 10)
    call("POST", "/api/download/resume")
    j = wait_job()
    check(j["state"] == "completed" and read("movies", "slow-badrange.mkv") == expected("/library/parts/144/1/slow-badrange.mkv", 2_000_000),
          "a wrong Content-Range on resume is detected; file restarted and byte-exact")
    check(mock_stats()["fullgets"].get("/library/parts/144/1/slow-badrange.mkv", 0) >= 2, "it re-requested the whole file")

    print("[name collisions]")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "13"})
    wait_job()
    first = "movies/2001.mkv"
    check(first in tree(), "first copy saved")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "13"})
    j = wait_job()
    check(j["state"] == "completed" and j["skipped"] == 1 and "movies/2001 (2).mkv" not in tree(), "same file again: skipped, not duplicated")
    with open(os.path.join(DL, first), "wb") as f:
        f.write(b"my own different file")
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "13"})
    j = wait_job()
    check(j["state"] == "completed" and "movies/2001 (2).mkv" in tree(), "different file with the same name: saved as 'name (2)'")
    check(read("movies", "2001.mkv") == b"my own different file", "existing file never overwritten")
    check(read("movies", "2001 (2).mkv") == expected("/library/parts/103/1/2001.mkv", 50_000), "the new copy is byte-exact")
    os.remove(os.path.join(DL, "movies", "2001.mkv"))

    print("[folder not writable by Saverr]")
    if os.geteuid() == 0:
        print("  skip (running as root: permissions cannot be enforced)")
    else:
        locked = os.path.join(DL, "locked")
        os.makedirs(locked)
        os.chmod(locked, 0o555)  # exists, but Saverr may not write into it (like a root-owned folder)
        code, body, _ = call("POST", "/api/settings", {"artist_path": locked})
        check(code == 400 and "cannot write" in body["error"] and "chown" in body["error"],
              f"saving a folder Saverr cannot write to is refused with the fix ({body})")
        check(call("GET", "/api/settings")[1]["paths"]["artist"] != locked, "the unusable folder was not saved")
        # Simulate the folder turning root-owned later: the download must fail up front, not after transferring.
        call("POST", "/api/settings", {"artist_path": "albums"})
        os.chmod(os.path.join(DL, "albums"), 0o555)
        code, body, _ = call("POST", "/api/download", {"media_type": "artist", "scope": "item", "id": "311"})
        check(code == 500 and "cannot write" in body["error"], f"download refused before transferring ({code} {body})")
        check(call("POST", "/api/settings", {"logging": True})[0] == 200, "unrelated settings still save")
        check(not [f for f in tree() if f.startswith("incomplete/albums") and f.endswith(".part")], "nothing was downloaded")
        os.chmod(os.path.join(DL, "albums"), 0o755)
        os.chmod(locked, 0o755)
        shutil.rmtree(locked)

    print("[logging toggle]")
    call("POST", "/api/settings", {"logging": True})
    call("POST", "/api/download", {"media_type": "movie", "scope": "item", "id": "14"})
    wait_job()
    time.sleep(0.3)
    log = os.path.join(CFG, "saverrLog.txt")
    check(os.path.exists(log) and "download failed" in open(log).read(), "debug logging writes saverrLog.txt")

    print(f"\n{checks - len(failures)}/{checks} checks passed")


try:
    main()
except Exception as e:
    import traceback
    traceback.print_exc()
    failures.append(f"exception: {e}")
finally:
    for p in procs:
        p.terminate()
    for p in procs:
        try:
            p.wait(5)
        except Exception:
            p.kill()
    shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if failures else 0)
