# Saverr (Rust edition)

Browse a Plex server from your browser and save movies, TV shows and music to disk.
A portable rewrite of [ninthwalker/saverr](https://github.com/ninthwalker/saverr): a single ~6 MB Rust binary with a web UI, shipped as a Docker image.

> **Unofficial.** This is an independent Rust/Docker rewrite of ninthwalker's PowerShell project (MIT licensed, no longer maintained). It is not affiliated with or endorsed by the original author or by Plex. See [License and credits](#license-and-credits).

## Quick start

```bash
cp example.env .env        # optional: login for the web UI, your user id, and the host download folder
docker compose up -d --build
```

Nothing in `.env` is required. Open <http://localhost:9393>, click the gear icon, then:

1. **Link with Plex**: opens plex.tv, you approve, done. No password is typed into Saverr. (Or paste an account token under "Use a token instead".)
2. **List Servers**, pick one, **Use**. (Or enter `host:port` manually.)
3. **Test connection**, close the dialog, and search.

## Where downloaded files go

```
Your server (host)                   Inside the container
./downloads  ── mounted as ───────>  /downloads              default download folder
                                      ├─ movies/             finished movies         (default, changeable)
                                      ├─ tv-shows/           finished TV shows       (default, changeable)
                                      ├─ albums/             finished music          (default, changeable)
                                      └─ incomplete/         unfinished downloads    (automatic, hidden from the UI)
```

You do not have to configure anything for this layout. The three subfolders are created automatically.

The only thing to choose is `DOWNLOAD_DIR` in `.env`: the folder **on your server** that is mounted into the container as `/downloads` (the left side of `${DOWNLOAD_DIR:-./downloads}:/downloads` in `docker-compose.yml`). Inside the container the paths are fixed.

### Changing the media folders (optional)

In Saverr, open Settings and expand **Folders per media type**. Each box already shows the full folder that is being used.

| You want | Do this |
|---|---|
| The defaults (`/downloads/movies`, `/downloads/tv-shows`, `/downloads/albums`) | Nothing |
| A different folder name | Type the folder name (`films`) or the full path (`/downloads/films`) and click **Save folders** |
| Save straight into `/downloads` with no subfolder | Type `/downloads` |
| Go back to the default | Clear the box and click **Save folders** |
| A different disk or host folder for a media type (for example the folder Radarr watches) | In `docker-compose.yml`, add a volume that mounts it at the matching path, such as `/srv/media/movies:/downloads/movies`. If you use the default names, no change in Settings is needed. |

- Folders must be inside `/downloads`; paths that leave it (`..`, `/etc`) are rejected, and the name `incomplete` is reserved.
- Missing folders are created automatically, as the same non-root user the container runs as, so they are owned by that user (mode 755). If a parent folder is not writable by that user you get a clear error.
- TV and music downloads keep their layout, for example `/downloads/tv-shows/Show/Season 1/`.
- Like SABnzbd, unfinished files are kept apart from finished ones (in `incomplete/`) and moved into the final folder only when complete, so Radarr, Sonarr or a media server only ever see finished files. If the final folder is a separate volume from `/downloads`, the file is copied across instead of renamed, which takes longer for very large files; the copy uses a temporary name so nothing half-written appears under the final name.
- A stopped or crashed container keeps its `.part` files, and downloading the same item again resumes from them.

## Configuration

Everything is set in `.env` (copy `example.env`) or `docker-compose.yml`. All of it is optional:

| Variable | Default | Purpose |
|---|---|---|
| `DOWNLOAD_DIR` | `./downloads` | Folder on your server that is mounted at `/downloads` |
| `SAVERR_USER` + `SAVERR_PASSWORD` | empty | Require a login for the web UI. Set both or neither |
| `PUID` / `PGID` | `1000` / `1000` | The host user the container runs as, so files are owned by you (`id -u`, `id -g`) |
| `SAVERR_VERSION` | `latest` | Docker image tag |

To change the web UI port, edit `ports:` in `docker-compose.yml` (the number before the colon). The app always listens on 9393 inside the container, keeps its settings in `/config`, and saves to `/downloads`; those are fixed. To see more detail in the logs, uncomment `RUST_LOG: debug` in the compose file and run `docker compose logs -f saverr`.

**Security.** Anyone who can open the UI can browse your Plex library and write files to your download folder. If the port is reachable by anyone you do not trust, set `SAVERR_USER`/`SAVERR_PASSWORD` and put it behind HTTPS (a reverse proxy), because Basic auth is sent in clear text over plain HTTP. Tokens are never sent to the browser; thumbnails are proxied through the server. The container runs as a non-root user with a read-only root filesystem.

## What was kept, what changed

| Original (`Saverr.ps1`, v1.1.2) | This version |
|---|---|
| WinForms window, 3 radio buttons, combo boxes | Web UI with the same flow: Movies / TV Shows / Artists, search, results, Season/Episode or Album/Track, info panel, thumbnail |
| Base64 images embedded in the script | Real files in `static/img/` (`plex-logo.png`, `loading.png`, `settings.png`, `favicon.ico`), extracted unchanged from the original |
| Search by first letter, strip leading "The"/"A" | Same, plus digits (`#` index) and a full-scan fallback |
| "All Seasons" (Plex's "All episodes") / "All Episodes" / "All Albums" / "All Tracks" bulk downloads | Same, same layout under the media folder: `Show/Season N/file`, `Artist/Album/file`; single items go straight into it |
| Skip files that already exist in bulk jobs | Same, and the UI reports how many were skipped |
| Windows BITS transfer, pause/resume/cancel, ETA | Built-in downloader: real pause/resume via HTTP `Range`, cancel deletes partial files and keeps finished ones, progress, speed, ETA, empty-folder cleanup |
| 30 s timeout waiting for a download to start; 404 message | Same (plus a 60 s stall timeout) |
| plex.tv username/password (`users/sign_in.xml`) | plex.tv PIN link flow (works with 2FA, password never touches Saverr) or pasted token |
| `plex.tv/pms/servers` and an `ipinfo.io` lookup to guess local vs remote | `plex.tv/api/v2/resources`; you pick the connection (local / remote / relay). No third-party lookup |
| "SSL Required" checkbox (HTTPS + ignore cert errors) | Same checkbox, same meaning, applied immediately (no restart) |
| "Debug logging" to `saverrLog.txt` | Same, in the config folder; errors always go to the container log |
| Folder picker for download path | Default folder is the mounted `/downloads` volume, with editable Movies / TV Shows / Albums subfolders and an automatic `incomplete` staging folder (see [Where downloaded files go](#where-downloaded-files-go)) |
| `saverrSettings.xml` (Clixml) | `settings.json` |
| 200-file BITS job limit | Removed (it was a BITS limitation) |
| Blocks closing the app mid-download | Not needed. A page refresh re-attaches to the running download. Stopping the container keeps `.part` files, and the next download of the same item resumes from them |

Deliberate improvements: bulk jobs take the first file of each item (not every duplicate version); ids and Plex-supplied paths are validated and file names sanitised (`..`, separators and Windows-invalid characters cannot escape the download folder); one download runs at a time, as before.

Not carried over: the original's artist code path contained unused leftovers (`$trackList`, `$artistsList`) that never affected behaviour, so they have no equivalent.

## Development

```bash
cargo test                                            # unit tests
cargo build --release --features dev-overrides        # testing build, see below
python3 tests/smoke_test.py target/release/saverr     # end-to-end API test against tests/mock_plex.py (91 checks)
```

`tests/mock_plex.py` is a small fake Plex Media Server + plex.tv (Range support, throttled "slow" files). `tests/ui_smoke.js` drives the real UI in jsdom against it (optional; needs `npm install jsdom`).

The `dev-overrides` cargo feature exists only so the tests can point the app at temporary folders, another port and the mock plex.tv. The normal build, including the Docker image, ignores those settings; it always uses `/config`, `/downloads` and port 9393.

### API (used by the UI)

`GET /api/status`, `GET|POST /api/settings`, `POST /api/auth/pin`, `GET /api/auth/pin/check`, `POST /api/auth/token`, `GET /api/servers`, `POST /api/servers/select`, `GET /api/servers/test`, `GET /api/search?type=movie|show|artist&q=`, `GET /api/children?id=`, `GET /api/thumb?id=`, `POST /api/download {media_type, scope: item|season|all, id}`, `GET /api/download/status`, `POST /api/download/{pause,resume,cancel}`, `GET /healthz`.

## Known limits

- Verified against a mock Plex server built from the documented JSON API, not against a live Plex Media Server. If your server returns something unexpected, enable **Debug logging** and check `saverrLog.txt`.
- The Dockerfile and compose file were written but not built in the authoring environment (no Docker available there). The Rust binary, tests and UI were all built and run.
- Plex relay connections are listed but are bandwidth-limited by Plex; prefer a local or direct remote connection.

## AI disclosure

This project was created with significant help from AI. In brief:

- **What the AI did.** Anthropic's Claude analyzed the original PowerShell script and then wrote the Rust code, the web interface, the Docker files, the test suites and this documentation, working from requirements I gave it:
  - rebuild in Rust for portability,
  - keep the core features,
  - use standard image files instead of embedded ones,
  - provide a web UI, and
  - deployed as a Docker container.
  
  Later changes, such as the TV Shows dropdown labels and per-media-type download folders, were also made this way.
- **What I did.** I set the requirements and made the design decisions (for example, server-side downloads, plex.tv PIN sign-in and optional web UI login), reviewed the results, ran/tested the application against a live local Plex server with a remote source, and reported problems.
- **What it is not.** The code has not had an exhaustive independent human code review or a professional security audit. Treat it accordingly: run it on a trusted network, enable the web UI login, and review the code before relying on it for anything important.

AI-generated code can contain mistakes. The software is provided "as is", without warranty, as described in the [License](LICENSE). Bug reports and fixes are welcome.

## License and credits

Released under the [MIT License](LICENSE). The license keeps the original copyright notice (c) 2019 ninthwalker alongside this project's.

- **Original project:** [ninthwalker/saverr](https://github.com/ninthwalker/saverr) by ninthwalker. This rewrite follows its workflow and feature set and reuses its interface images (`static/img/`). The original is unmaintained; for a feature-rich, actively developed alternative see [PlexRipper](https://github.com/PlexRipper/PlexRipper).
- **Plex trademark:** "Plex" and the Plex logo (`static/img/plex-logo.png`) belong to Plex, Inc. They are used here only to identify the service this tool connects to, as in the original. This project is not affiliated with Plex.