# Saverr (Rust edition)

Browse a Plex server from your browser and save movies, TV shows and music to disk.
A portable rewrite of [ninthwalker/saverr](https://github.com/ninthwalker/saverr): a single ~6 MB Rust binary with a web UI, shipped as a Docker image.

> **Unofficial.** This is an independent Rust/Docker rewrite of ninthwalker's PowerShell project (MIT licensed, no longer maintained). It is not affiliated with or endorsed by the original author or by Plex. See [License and credits](#license-and-credits).

## Quick start

```bash
cp example.env .env        # optional host settings and external credentials
docker compose up -d --build
```

Open <http://localhost:9393> or your server's local IP address on port 9393. Create your Saverr account with a password of at least 12 characters. Leave **Skip sign-in on my local network** unchecked to require sign-in everywhere. If you already set credentials in Docker, sign in with those instead.

Click the gear icon to connect Plex.

1. **Link with Plex**: opens plex.tv, you approve, done. No password is typed into Saverr. (Or paste an account token under "Use a token instead".)
2. **List Servers**, pick one, **Use**. (Or enter `host:port` manually.)
3. **Test connection**, close the dialog, and search.

## Where downloaded files go

```
Your server (host)                   Inside the container
./downloads  ── mounted as ──>  /downloads              default download folder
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
- Saverr resumes partial downloads when the server address, Plex server ID (when available), part key, known size and range response agree. It also checks the server's ETag or last-modified date when available. Older partial files without this information restart from zero.
- Saverr retries interrupted transfers up to three times without progress. Making progress resets the retry count. Cancel removes the current partial file. Saverr can also discard stale, incompatible or invalid partial files.
- On Linux, Saverr checks staging and destination capacity separately and keeps a 64 MiB reserve. It checks free space again during transfers and rejects data beyond the expected size. Items of unknown size cannot be fully budgeted in advance.
- Single downloads skip an existing file of the same name and size or choose a numbered name for a different size. Bulk downloads skip existing files. If two items in a batch resolve to the same path, download them individually. If a file appears during a transfer, Saverr stops without replacing it.
- Use real directories or Docker bind mounts for media folders. The Linux image rejects symbolic links in download paths. The destination filesystem must support exclusive rename or hard links.
- Partial files older than 7 days are removed from `incomplete/` at startup.

## Configuration

Docker settings are optional. Use `.env` (copy `example.env`) or `docker-compose.yml`.

| Variable | Default | Purpose |
|---|---|---|
| `DOWNLOAD_DIR` | `./downloads` | Folder on your server that is mounted at `/downloads` |
| `SAVERR_USER` + `SAVERR_PASSWORD` | empty | Manage the account externally. Sign-in is required everywhere by default. Leave empty for in-app setup. |
| `SAVERR_USER_FILE` + `SAVERR_PASSWORD_FILE` | empty | Paths inside the container to username and password files. Choose one source per field. |
| `PUID` / `PGID` | `1000` / `1000` | The host user the container runs as, so files are owned by you (`id -u`, `id -g`) |
| `SAVERR_VERSION` | `latest` | Docker image tag |

To change the web UI port, edit `ports:` in `docker-compose.yml` (the number before the colon). The app always listens on 9393 inside the container, keeps its settings in `/config`, and saves to `/downloads`; those are fixed. To see more detail in the logs, uncomment `RUST_LOG: debug` in the compose file and run `docker compose logs -f saverr`.

## Saverr sign-in

Saverr has one account, separate from Plex. The first device to finish setup on your local network creates that account. Complete setup promptly on a trusted network. Upgrades from password-free builds also start here. Existing Plex settings are preserved.

- **In-app setup** stores the username, salt, password hash and local sign-in preference in `/config/auth.json`. Keep this file private. A damaged file blocks startup instead of reopening setup.
- **Local access** can be changed under **Settings → Local network access**. Toggle **Skip sign-in on my local network**, enter the current Saverr password and select **Save local access**. Devices without a session must sign in on their next request when bypass is turned off.
- **External credentials** skip setup and override any saved account. Sign-in is required by default. If you change local access, Saverr saves only the external username and preference in `/config/external-access.json`. This preference applies to that username even after a password rotation. Removing the override restores the in-app account and its own local sign-in preference. Without a saved account, setup opens again.
- **Reset** an in-app password by stopping Saverr, moving `auth.json` to a private backup outside the mounted folder and restarting on a trusted network. Complete setup again. Keep `settings.json` in place.
- **Sessions** expire after 12 hours or when Saverr restarts. Sign out to end a session immediately. A sign-in form alone does not encrypt traffic. Use HTTPS for remote access and keep the original Host header when proxying.

### Docker secrets

For example, add the following to the existing Compose configuration. Store the password in `./secrets/saverr_password`, readable by the container user. Leave `SAVERR_PASSWORD` empty. The username can also come from a mounted file using `SAVERR_USER_FILE`.

```yaml
services:
  saverr:
    environment:
      SAVERR_USER: owner
      SAVERR_PASSWORD_FILE: /run/secrets/saverr_password
    secrets:
      - saverr_password
secrets:
  saverr_password:
    file: ./secrets/saverr_password
```

## Security

- **Local sign-in bypass** is off by default. Enabling it gives devices with a private, link-local or loopback source address and a local Host full access, including settings and downloads. Saverr does not use forwarded IPs to grant access. Recognized proxy headers disable bypass. A proxy or gateway can hide the real client address. Keep bypass off if you use one or cannot verify that client addresses are preserved.
- **Request protections** include an HTTP-only, SameSite Strict session cookie, a custom header for changes, and a matching Host check when Origin is present. Browser sign-ins over HTTPS also set the Secure cookie flag.
- **Tokens.** Plex tokens are never sent to the browser and are stored in `settings.json` (owner-only). Pointing Saverr at a different server requires entering that server's own token in the same step, so a token saved for one server is never sent to an address you typed in. Redirects to a different host or port are not followed, so Plex tokens cannot be forwarded elsewhere. Error messages shown in the browser are short; detail goes to the log.
- **HTTPS to Plex.** Saverr verifies certificates by default. Only enable **Allow self-signed certificates** if you trust the network and understand that this disables certificate verification. Changing the server address clears the exception. Older configurations without an explicit preference now verify certificates.
- **Hardening.** Part paths from Plex are validated (no `..`, no encoded dots or slashes), file names are sanitised, JSON answers from Plex are capped at 64 MiB, the container runs as a non-root user with a read-only root filesystem and no capabilities, and the page is served with a strict Content-Security-Policy.

## Checking download completion time

At the end of a transfer, **Finalizing download** means Saverr is flushing, syncing and verifying the file before publishing it. Pause and Cancel are unavailable during this step. A separate destination mount may also show **Moving to final folder** while the file is copied.

Open **Settings → Download diagnostics → Copy report** after the file completes and before starting the next download. The report stays in memory for the current job, includes no filenames or tokens, and clears on restart. You can also run `docker compose logs -f saverr` at the default log level. Each successful file produces a `download timing` line. Times are in milliseconds. The optional error log in Settings is separate.

| Field | What it measures |
|---|---|
| `transfer_ms` | Streaming time for the successful attempt, including disk writes and free-space checks |
| `space_checks`, `space_check_ms` | Number and total duration of staging-space checks during streaming |
| `writeback_hints` | Number of background write requests scheduled on 64-bit x86 or ARM Linux, usually one per 128 MiB of new data |
| `eof_wait_ms` | Time from the last write to the end of the server response |
| `finalize_ms` | Total time after the response ends, including the steps below |
| `flush_ms`, `sync_ms` | Time draining pending writes and waiting for the staging disk to confirm them |
| `verify_ms`, `placement_ms`, `cleanup_ms` | Time checking sizes, publishing the file and removing its partial-file metadata |
| `copied` | True if placement required a full copy, including a second disk sync |

Background writeback is optional. If the filesystem refuses it, Saverr logs a warning and continues with the required final sync. For a comparison, use the same file and storage layout and check that `resumed_at=0` in both runs.

## Troubleshooting

- **"cannot create /config" or "cannot write" at startup:** the folder mounted there is not writable by the user the container runs as. The message names that user; either `chown` the folder to it or set `PUID`/`PGID` in `.env`.
- **"Saverr cannot write to /downloads/…":** that folder exists but is owned by another user, usually `root` (Docker creates a missing host folder as root when it is listed as a volume, and a container run earlier as root does the same). Saverr checks this at startup, when you save folders, and before each download. Fix it on the host with the command in the message, for example `sudo chown -R 1000:1000 ./downloads/albums`, using the user shown in the message.
- **`settings.json` is damaged:** Saverr moves it to `settings.json.bak`, starts with empty settings and logs a warning. Set up Plex again in Settings (or copy values back from the `.bak` file).
- **"Blocked: unexpected Host header":** you opened Saverr through a custom domain without a login set. Use the IP address or local name, or set `SAVERR_USER` and `SAVERR_PASSWORD`.
- **Not enough free space / "partial file was kept":** free space, then start the same download again; it resumes.
- **Browser shows an old page after an upgrade:** reload; the app files are revalidated on every load.

## What was kept, what changed

| Original (`Saverr.ps1`, v1.1.2) | This version |
|---|---|
| WinForms window, 3 radio buttons, combo boxes | Web UI with the same flow: Movies / TV Shows / Artists, search, results, Season/Episode or Album/Track, info panel, thumbnail |
| Base64 images embedded in the script | Real files in `static/img/` (`plex-logo.png`, `loading.png`, `settings.png`, `favicon.ico`), extracted unchanged from the original |
| Search by first letter, strip leading "The"/"A" | Same, plus digits (`#` index) and a full-scan fallback |
| "All Seasons" (Plex's "All episodes") / "All Episodes" / "All Albums" / "All Tracks" bulk downloads | Same, same layout under the media folder: `Show/Season N/file`, `Artist/Album/file`; single items go straight into it |
| Skip files that already exist in bulk jobs | Same, and the UI reports how many were skipped |
| Windows BITS transfer, pause/resume/cancel, ETA | Built-in downloader: real pause/resume via HTTP `Range`, cancel deletes partial files and keeps finished ones, progress, speed, ETA, empty-folder cleanup |
| 30 s timeout waiting for a download to start; 404 message | Same, plus a 60 s stall timeout, 3 automatic retries with resume, and size verification |
| plex.tv username/password (`users/sign_in.xml`) | plex.tv PIN link flow (works with 2FA, password never touches Saverr) or pasted token |
| `plex.tv/pms/servers` and an `ipinfo.io` lookup to guess local vs remote | `plex.tv/api/v2/resources`; you pick the connection (local / remote / relay). No third-party lookup |
| "SSL Required" checkbox (HTTPS + ignore cert errors) | "Use HTTPS" (certificate verified) plus a separate "Allow self-signed certificates" option; applied immediately (no restart) |
| "Debug logging" to `saverrLog.txt` | "Log errors to a file" in the config folder (rotated at 1 MiB); errors always go to the container log |
| Folder picker for download path | Default folder is the mounted `/downloads` volume, with editable Movies / TV Shows / Albums subfolders and an automatic `incomplete` staging folder (see [Where downloaded files go](#where-downloaded-files-go)) |
| `saverrSettings.xml` (Clixml) | `settings.json` |
| 200-file BITS job limit | Removed (it was a BITS limitation) |
| Blocks closing the app mid-download | Not needed. A page refresh re-attaches to the running download. Stopping the container pauses the download and keeps the `.part` file; the next download of the same item resumes from it |

Deliberate improvements: bulk jobs take the first file of each item (not every duplicate version); ids and Plex-supplied paths are validated and file names sanitised (`..`, separators and Windows-invalid characters cannot escape the download folder); one download runs at a time, as before.

Not carried over: the original's artist code path contained unused leftovers (`$trackList`, `$artistsList`) that never affected behaviour, so they have no equivalent.

## Development

```bash
cargo test                                            # unit tests
cargo build --release --features dev-overrides        # testing build, see below
python3 tests/smoke_test.py target/release/saverr     # end-to-end API test, login mode
python3 tests/security_test.py target/release/saverr  # account setup, local access, shutdown/resume
node tests/access_ui.js                              # simulated sign-in and diagnostics
node tests/finalizing_ui.js                          # simulated completion states
```

`tests/mock_plex.py` is a small fake Plex Media Server + plex.tv (Range support, throttled "slow" files) with hostile and failing modes: cross-host redirects (it records what a second listener receives), oversized JSON, `..` and `%2e%2e` part keys, a wrong `Content-Range`, dropped and stalled connections, HTTP 500, and a size that disagrees with the metadata. `tests/ui_smoke.js` drives the real UI in jsdom against it (optional; needs `npm install jsdom`).

The `dev-overrides` cargo feature exists only so the tests can point the app at temporary folders, another port and the mock plex.tv. The normal build, including the Docker image, ignores those settings; it always uses `/config`, `/downloads` and port 9393.

### API (used by the UI)

HTTP Basic authentication has been replaced by sessions. Check `GET /api/auth/session` for setup and sign-in state. Use `POST /api/auth/login` with JSON `{"username":"…","password":"…"}` and keep the returned cookie for later calls. Send `POST /api/auth/logout` to revoke it. Initial setup uses `POST /api/auth/setup` with the same fields and an optional `local_bypass` boolean. All POST requests, including login, require `X-Saverr-Request: 1`.

`GET /api/status`, `GET|POST /api/settings`, `POST /api/auth/pin`, `POST /api/auth/pin/check {id, code}`, `POST /api/auth/token`, `GET /api/servers`, `POST /api/servers/select`, `POST /api/servers/test`, `GET /api/search?type=movie|show|artist&q=`, `GET /api/children?id=`, `GET /api/thumb?id=`, `POST /api/download {media_type, scope: item|season|all, id}`, `GET /api/download/status`, `POST /api/download/{pause,resume,cancel}`, `GET /healthz`. Every request other than GET must send the header `X-Saverr-Request: 1` (the UI does; add it to scripts and curl).

## Known limits

- The automated tests run against a mock Plex server built from the documented JSON API. The maintainer has used the app, including movie downloads, against a live Plex Media Server; TV and music paths have had less real-world use. If your server returns something unexpected, tick **Log errors to a file** and check `saverrLog.txt`.
- The Docker image was built and run by the maintainer on Ubuntu; the Dockerfile and compose file were not built in the environment where the code was written (no Docker there), and the test suites do not run inside a container.
- Search matches the beginning of a title (first letter must match), as in the original; it does not search inside titles.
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
