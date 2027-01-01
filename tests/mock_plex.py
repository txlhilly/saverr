#!/usr/bin/env python3
"""A tiny fake Plex Media Server + plex.tv for testing Saverr without a real Plex.

Serves just enough of the JSON API that Saverr uses:
  plex.tv : /api/v2/pins, /api/v2/pins/<id>, /api/v2/user, /api/v2/resources
  PMS     : /, /library/sections, firstCharacter, metadata, children, allLeaves, thumb, parts

Files are generated on the fly (deterministic bytes), support HTTP Range, and any part whose
path contains "slow" is throttled so pause/resume/cancel can be tested.

Hostile / failure modes, selected by part file name (see PARTS below):
  wrongsize    body shorter than the size the metadata declares
  flaky        first request is cut off half way (then behaves)
  fail500      always HTTP 500
  stall        sends 10000 bytes then hangs until GET /__control?stall_off=1
  badrange     answers a Range request with a Content-Range that starts at 0 (and the whole body)
  redirect-evil  302 to a second listener (PORT+1) that records every header it receives
  children of rating key 98 are an oversized JSON document, of 99 a redirect to the evil listener
Usage: mock_plex.py PORT
"""
import hashlib
import json
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse, parse_qs

SERVER_TOKEN = "srvtoken"
USER_TOKEN = "usertoken123"
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 32499

EVIL_PORT = PORT + 1
STATS = {"ranges": [], "pin_polls": 0, "paths": [], "hits": {}, "evil": [], "fullgets": {}, "stall_off": False}


def part(pid, name, size, file):
    return {"id": pid, "key": f"/library/parts/{pid}/1/{name}", "file": file, "size": size}


# ratingKey -> metadata ---------------------------------------------------------------------
PARTS = {}


def media(p):
    PARTS[p["key"]] = p
    return [{"Part": [{"key": p["key"], "file": p["file"], "size": p["size"]}]}]


MOVIES = {
    "10": dict(title="Inception", year=2010, summary="A thief who steals secrets.", contentRating="PG-13", rating=8.8,
               part=part(100, "Inception.mkv", 300_000, "/data/Movies/Inception (2010)/Inception (2010).mkv")),
    "11": dict(title="The Matrix", year=1999, summary="Red pill or blue pill.", contentRating="R", rating=8.7,
               part=part(101, "Matrix.mkv", 150_000, "/data/Movies/The Matrix (1999)/The Matrix: Reloaded? [1080p].mkv")),
    "13": dict(title="2001: A Space Odyssey", year=1968, summary="Open the pod bay doors.", contentRating="G", rating=8.3,
               part=part(103, "2001.mkv", 50_000, "/data/Movies/2001/2001.mkv")),
    "14": dict(title="Missing File Movie", year=2020, summary="404 on download.", contentRating="PG", rating=1.0,
               part=part(104, "missing.mkv", 1000, "/data/Movies/Missing/missing.mkv")),
    "16": dict(title="Wrong Size", year=2022, summary="Metadata size lies.", contentRating="PG", rating=1.0,
               part=part(106, "wrongsize.mkv", 1000, "/data/Movies/Wrong/wrongsize.mkv")),
    "17": dict(title="Traversal Test", year=2022, summary="Part key escapes.", contentRating="PG", rating=1.0,
               part={"id": 107, "key": "/library/parts/9/1/../../../etc/passwd", "file": "/data/x/evil.mkv", "size": 100}),
    "18": dict(title="Percent Traversal", year=2022, summary="Encoded dots.", contentRating="PG", rating=1.0,
               part={"id": 108, "key": "/library/parts/9/%2e%2e/%2e%2e/etc/passwd", "file": "/data/x/evil2.mkv", "size": 100}),
    "19": dict(title="Huge Movie", year=2022, summary="Larger than any disk.", contentRating="PG", rating=1.0,
               part=part(109, "huge.mkv", 10_000_000_000_000, "/data/Movies/Huge/huge.mkv")),
    "41": dict(title="Flaky Movie", year=2022, summary="Connection drops once.", contentRating="PG", rating=1.0,
               part=part(141, "flaky-movie.mkv", 300_000, "/data/Movies/Flaky/flaky-movie.mkv")),
    "42": dict(title="Fail Movie", year=2022, summary="HTTP 500.", contentRating="PG", rating=1.0,
               part=part(142, "fail500.mkv", 5000, "/data/Movies/Fail/fail500.mkv")),
    "43": dict(title="Stall Movie", year=2022, summary="Hangs.", contentRating="PG", rating=1.0,
               part=part(143, "stall.mkv", 100_000, "/data/Movies/Stall/stall.mkv")),
    "44": dict(title="Badrange Movie", year=2022, summary="Wrong Content-Range.", contentRating="PG", rating=1.0,
               part=part(144, "slow-badrange.mkv", 2_000_000, "/data/Movies/Bad/slow-badrange.mkv")),
    "45": dict(title="Redirect Movie", year=2022, summary="Redirects elsewhere.", contentRating="PG", rating=1.0,
               part=part(145, "redirect-evil.mkv", 5000, "/data/Movies/Redir/redirect-evil.mkv")),
    "15": dict(title="Slow Movie", year=2021, summary="Throttled for pause tests.", contentRating="PG", rating=5.0,
               part=part(105, "slow-movie.mkv", 2_000_000, "/data/Movies/Slow/slow-movie.mkv")),
}
EPISODES = {
    "211": dict(title="Pilot", index=1, parent="21", part=part(2110, "e1.mkv", 40_000, "D:\\TV\\Breaking Bad\\Season 1\\S01E01 [HD].mkv")),
    "212": dict(title="Cat's in the Bag...", index=2, parent="21", part=part(2120, "e2.mkv", 41_000, "D:\\TV\\Breaking Bad\\Season 1\\S01E02.mkv")),
    "221": dict(title="Seven Thirty-Seven", index=1, parent="22", part=part(2210, "e3.mkv", 42_000, "D:\\TV\\Breaking Bad\\Season 2\\S02E01.mkv")),
}
SEASONS = {"21": "Season 1", "22": "Season 2"}
TRACKS = {
    "311": dict(title="One More Time", index=1, parent="31", part=part(3110, "t1.mp3", 20_000, "/music/Daft Punk/Discovery/01 One More Time.mp3")),
    "312": dict(title="Aerodynamic", index=2, parent="31", part=part(3120, "t2.mp3", 21_000, "/music/Daft Punk/Discovery/02 Aerodynamic.mp3")),
    "321": dict(title="Revolution 909", index=1, parent="32", part=part(3210, "t3.mp3", 22_000, "/music/Daft Punk/Homework/01 Revolution 909.mp3")),
}
ALBUMS = {"31": "Discovery", "32": "Homework"}

PNG = bytes.fromhex("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360000002000001e221bc330000000049454e44ae426082")


def content(key, size):
    seed = hashlib.sha256(key.encode()).digest()
    reps = size // len(seed) + 1
    return (seed * reps)[:size]


def movie_md(rk, m, full=False):
    d = dict(ratingKey=rk, key=f"/library/metadata/{rk}", type="movie", title=m["title"], year=m["year"],
             summary=m["summary"], contentRating=m["contentRating"], rating=m["rating"], thumb=f"/library/metadata/{rk}/thumb/1")
    if full:
        d["Media"] = media(m["part"])
    return d


def ep_md(rk, e):
    return dict(ratingKey=rk, key=f"/library/metadata/{rk}", type="episode", title=e["title"], index=e["index"],
                parentTitle=SEASONS[e["parent"]], grandparentTitle="Breaking Bad", summary=f"Episode {e['index']}",
                Media=media(e["part"]))


def track_md(rk, t):
    return dict(ratingKey=rk, key=f"/library/metadata/{rk}", type="track", title=t["title"], index=t["index"],
                parentTitle=ALBUMS[t["parent"]], grandparentTitle="Daft Punk", Media=media(t["part"]))


def mc(**kw):
    return {"MediaContainer": {"size": len(kw.get("Metadata", kw.get("Directory", []))), **kw}}


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def send_json(self, obj, code=200):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def deny(self, code=404):
        self.send_response(code)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_POST(self):
        p = urlparse(self.path)
        if p.path == "/api/v2/pins":
            STATS["pin_polls"] = 0
            return self.send_json({"id": 555, "code": "ABCD1234", "authToken": None}, 201)
        self.deny()

    def do_GET(self):
        p = urlparse(self.path)
        path, q = p.path, parse_qs(p.query)

        # ---- plex.tv ----
        if path == "/api/v2/pins/555":
            STATS["pin_polls"] += 1
            tok = USER_TOKEN if STATS["pin_polls"] >= 3 else None
            return self.send_json({"id": 555, "code": "ABCD1234", "authToken": tok})
        if path.startswith("/api/v2/pins/"):
            return self.deny(404)
        if path == "/api/v2/user":
            if self.headers.get("X-Plex-Token") != USER_TOKEN:
                return self.deny(401)
            return self.send_json({"username": "tester", "title": "tester"})
        if path == "/api/v2/resources":
            if self.headers.get("X-Plex-Token") != USER_TOKEN:
                return self.deny(401)
            local = dict(protocol="http", address="127.0.0.1", port=PORT, local=True, relay=False,
                         uri=f"http://127.0.0.1:{PORT}")
            secure = dict(local, protocol="https", uri=f"https://mock.plex.direct:{PORT}")
            mode = STATS.get("discovery")
            connections = [local, secure]
            if mode == "reverse":
                connections.reverse()
            elif mode == "removed":
                connections = [local]
            servers = [
                {"name": "Mock Plex", "provides": "server", "owned": True, "accessToken": SERVER_TOKEN,
                 "clientIdentifier": "mock-machine-id", "connections": connections},
                {"name": "Mock Plex", "provides": "server", "owned": False, "accessToken": "other-token",
                 "clientIdentifier": "mock-other", "connections": [secure]},
                {"name": "NoToken Plex", "provides": "server", "owned": False, "clientIdentifier": "mock-notoken",
                 "connections": [local]},
                {"name": "Missing ID", "provides": "server", "connections": [local]},
                {"name": "A Player", "provides": "player,client", "owned": True, "clientIdentifier": "x", "connections": []},
            ]
            if mode == "missing":
                servers.pop(0)
            elif mode == "duplicate":
                servers[1]["clientIdentifier"] = servers[0]["clientIdentifier"]
            return self.send_json(servers)
        if path == "/__stats":
            return self.send_json(STATS)
        if path == "/__control":
            STATS["discovery"] = q.get("discovery", [""])[0]
            STATS["delay"] = q.get("delay", [""])[0]
            STATS["waiting"] = ""
            STATS["stall_off"] = q.get("stall_off", ["0"])[0] == "1"
            return self.send_json({"ok": True})

        # ---- PMS (token required) ----
        if self.headers.get("X-Plex-Token") != SERVER_TOKEN:
            return self.deny(401)

        # Hold the next matching request before sending any headers.
        delay = STATS.get("delay")
        if delay in ("metadata", "parts") and path.startswith(f"/library/{delay}/"):
            STATS["delay"] = ""
            STATS["waiting"] = delay
            time.sleep(8)
            self.close_connection = True
            return

        if path == "/":
            return self.send_json({"MediaContainer": {"friendlyName": "Mock Plex", "version": "1.99.0"}})
        if path == "/library/sections":
            return self.send_json(mc(Directory=[
                {"key": "1", "type": "movie", "title": "Movies"},
                {"key": "2", "type": "show", "title": "TV Shows"},
                {"key": "3", "type": "artist", "title": "Music"}]))
        if path.startswith("/library/sections/1/firstCharacter/"):
            ch = path.rsplit("/", 1)[1]
            out = []
            for rk, m in MOVIES.items():
                t = m["title"]
                t = t[4:] if t.startswith("The ") else t
                first = t[0].upper()
                first = "#" if first.isdigit() else first
                if first == ch or (ch == "%23" and first == "#") or (ch == "#" and first == "#"):
                    out.append(movie_md(rk, m))
            return self.send_json(mc(Metadata=out))
        if path.startswith("/library/sections/2/firstCharacter/"):
            if path.endswith("/B"):
                return self.send_json(mc(Metadata=[dict(ratingKey="20", key="/library/metadata/20/children", type="show",
                                                        title="Breaking Bad", year=2008, summary="Chemistry teacher.",
                                                        contentRating="TV-MA", rating=9.5, thumb="/library/metadata/20/thumb/1")]))
            return self.send_json(mc(Metadata=[]))
        if path == "/library/sections/3/all":
            return self.send_json(mc(Metadata=[dict(ratingKey="30", key="/library/metadata/30/children", type="artist",
                                                    title="Daft Punk", summary="French duo.", thumb="/library/metadata/30/thumb/1")]))
        if path.startswith("/library/sections/"):
            return self.send_json(mc(Metadata=[]))

        parts = [s for s in path.split("/") if s]
        if path == "/library/metadata/99/children":  # metadata request that redirects off-host
            self.send_response(302)
            self.send_header("Location", f"http://127.0.0.1:{EVIL_PORT}/steal-meta")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if path == "/library/metadata/98/children":  # oversized answer (> 64 MiB)
            total = 70 * 1024 * 1024
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(total))
            self.end_headers()
            try:
                self.wfile.write(b'{"MediaContainer":{"Metadata":[')
                chunk = b" " * 65536
                sent = 32
                while sent < total:
                    n = min(len(chunk), total - sent)
                    self.wfile.write(chunk[:n])
                    sent += n
            except (BrokenPipeError, ConnectionResetError):
                pass
            self.close_connection = True
            return
        if parts[:2] == ["library", "metadata"] and len(parts) >= 3:
            rk = parts[2]
            sub = parts[3] if len(parts) > 3 else None
            if sub == "thumb":
                self.send_response(200)
                self.send_header("Content-Type", "image/png")
                self.send_header("Content-Length", str(len(PNG)))
                self.end_headers()
                self.wfile.write(PNG)
                return
            if sub is None:
                if rk in MOVIES:
                    return self.send_json(mc(Metadata=[movie_md(rk, MOVIES[rk], full=True)]))
                if rk == "20":
                    return self.send_json(mc(Metadata=[dict(ratingKey="20", type="show", title="Breaking Bad")]))
                if rk in SEASONS:
                    return self.send_json(mc(Metadata=[dict(ratingKey=rk, type="season", title=SEASONS[rk], parentTitle="Breaking Bad")]))
                if rk in EPISODES:
                    return self.send_json(mc(Metadata=[ep_md(rk, EPISODES[rk])]))
                if rk == "30":
                    return self.send_json(mc(Metadata=[dict(ratingKey="30", type="artist", title="Daft Punk")]))
                if rk in ALBUMS:
                    return self.send_json(mc(Metadata=[dict(ratingKey=rk, type="album", title=ALBUMS[rk], parentTitle="Daft Punk")]))
                if rk in TRACKS:
                    return self.send_json(mc(Metadata=[track_md(rk, TRACKS[rk])]))
                return self.deny(404)
            if sub == "children":
                if rk == "20":
                    return self.send_json(mc(Metadata=[
                        dict(ratingKey="20", key="/library/metadata/20/allLeaves", type="season", title="All episodes"),
                        *[dict(ratingKey=k, key=f"/library/metadata/{k}/children", type="season", title=v, index=int(k) - 20)
                          for k, v in SEASONS.items()]]))
                if rk in SEASONS:
                    return self.send_json(mc(Metadata=[ep_md(k, e) for k, e in EPISODES.items() if e["parent"] == rk]))
                if rk == "30":
                    return self.send_json(mc(Metadata=[dict(ratingKey=k, key=f"/library/metadata/{k}/children", type="album",
                                                            title=v, year=2001) for k, v in ALBUMS.items()]))
                if rk in ALBUMS:
                    return self.send_json(mc(Metadata=[track_md(k, t) for k, t in TRACKS.items() if t["parent"] == rk]))
                return self.send_json(mc(Metadata=[]))
            if sub == "allLeaves" and rk == "20":
                return self.send_json(mc(Metadata=[ep_md(k, e) for k, e in EPISODES.items()]))
            return self.deny(404)

        if parts[:2] == ["library", "parts"]:
            STATS["paths"].append(self.path)
            STATS["hits"][path] = STATS["hits"].get(path, 0) + 1
            if path not in PARTS or "missing" in path:
                return self.deny(404)
            if "fail500" in path:
                return self.deny(500)
            if "redirect-evil" in path:
                self.send_response(302)
                self.send_header("Location", f"http://127.0.0.1:{EVIL_PORT}/steal")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            p_ = PARTS[path]
            data = content(path, p_["size"])
            if "wrongsize" in path:
                data = data[:900]
            start = 0
            rng = self.headers.get("Range")
            if rng and rng.startswith("bytes="):
                start = int(rng[6:].split("-")[0])
                STATS["ranges"].append(start)
                if start >= len(data):
                    if "stall" in path and not STATS["stall_off"]:
                        pass  # keep the connection hanging below, like a stuck server
                    else:
                        self.send_response(416)
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        return
            else:
                STATS["fullgets"][path] = STATS["fullgets"].get(path, 0) + 1
            body = data[start:]
            if "badrange" in path and rng:
                # Lie: claim to start at 0 and send the whole file as if it were the requested range.
                self.send_response(206)
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Content-Range", f"bytes 0-{len(data) - 1}/{len(data)}")
                self.end_headers()
                try:
                    self.wfile.write(data)
                except (BrokenPipeError, ConnectionResetError):
                    pass
                return
            self.send_response(206 if rng else 200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(body)))
            if rng:
                self.send_header("Content-Range", f"bytes {start}-{len(data) - 1}/{len(data)}")
            self.send_header("Accept-Ranges", "bytes")
            self.end_headers()
            slow = "slow" in path
            cut = None
            if "flaky" in path and STATS["hits"][path] == 1:
                cut = len(body) // 2  # drop the connection half way, once
            try:
                sent = 0
                for i in range(0, len(body), 8192):
                    if cut is not None and sent >= cut:
                        self.wfile.flush()
                        self.close_connection = True
                        return
                    if "stall" in path and not STATS["stall_off"] and start + sent >= 10000:
                        self.wfile.flush()
                        end_at = time.time() + 60
                        while not STATS["stall_off"] and time.time() < end_at:
                            time.sleep(0.1)
                        if not STATS["stall_off"]:
                            return
                    chunk = body[i:i + 8192]
                    self.wfile.write(chunk)
                    sent += len(chunk)
                    if slow:
                        self.wfile.flush()
                        time.sleep(0.02)
                if "stall" in path and not STATS["stall_off"] and len(body) == 0:
                    end_at = time.time() + 60
                    while not STATS["stall_off"] and time.time() < end_at:
                        time.sleep(0.1)
            except (BrokenPipeError, ConnectionResetError):
                pass
            return
        self.deny(404)


class Evil(BaseHTTPRequestHandler):
    """Stands in for an attacker's server: records what a redirect would leak."""

    def log_message(self, *a):
        pass

    def do_GET(self):
        STATS["evil"].append({"path": self.path, "headers": {k.lower(): v for k, v in self.headers.items()}})
        body = b"{}"
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    evil = ThreadingHTTPServer(("127.0.0.1", EVIL_PORT), Evil)
    evil.daemon_threads = True
    threading.Thread(target=evil.serve_forever, daemon=True).start()
    srv = ThreadingHTTPServer(("127.0.0.1", PORT), H)
    srv.daemon_threads = True
    print(f"mock plex on {PORT}", flush=True)
    srv.serve_forever()
