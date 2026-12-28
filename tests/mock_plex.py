#!/usr/bin/env python3
"""A tiny fake Plex Media Server + plex.tv for testing Saverr without a real Plex.

Serves just enough of the JSON API that Saverr uses:
  plex.tv : /api/v2/pins, /api/v2/pins/<id>, /api/v2/user, /api/v2/resources
  PMS     : /, /library/sections, firstCharacter, metadata, children, allLeaves, thumb, parts

Files are generated on the fly (deterministic bytes), support HTTP Range, and any part whose
path contains "slow" is throttled so pause/resume/cancel can be tested.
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

STATS = {"ranges": [], "pin_polls": 0}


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
            return self.send_json([
                {"name": "Mock Plex", "provides": "server", "owned": True, "accessToken": SERVER_TOKEN,
                 "clientIdentifier": "mock-machine-id",
                 "connections": [{"protocol": "http", "address": "127.0.0.1", "port": PORT, "local": True, "relay": False}]},
                {"name": "A Player", "provides": "player,client", "owned": True, "clientIdentifier": "x", "connections": []},
            ])
        if path == "/__stats":
            return self.send_json(STATS)

        # ---- PMS (token required) ----
        if self.headers.get("X-Plex-Token") != SERVER_TOKEN:
            return self.deny(401)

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
            if path not in PARTS or "missing" in path:
                return self.deny(404)
            p_ = PARTS[path]
            data = content(path, p_["size"])
            start = 0
            rng = self.headers.get("Range")
            if rng and rng.startswith("bytes="):
                start = int(rng[6:].split("-")[0])
                STATS["ranges"].append(start)
                if start >= len(data):
                    self.send_response(416)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
            body = data[start:]
            self.send_response(206 if rng else 200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(body)))
            if rng:
                self.send_header("Content-Range", f"bytes {start}-{len(data) - 1}/{len(data)}")
            self.send_header("Accept-Ranges", "bytes")
            self.end_headers()
            slow = "slow" in path
            try:
                for i in range(0, len(body), 8192):
                    self.wfile.write(body[i:i + 8192])
                    if slow:
                        self.wfile.flush()
                        time.sleep(0.02)
            except (BrokenPipeError, ConnectionResetError):
                pass
            return
        self.deny(404)


if __name__ == "__main__":
    srv = ThreadingHTTPServer(("127.0.0.1", PORT), H)
    srv.daemon_threads = True
    print(f"mock plex on {PORT}", flush=True)
    srv.serve_forever()
