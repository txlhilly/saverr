# Saverr

## Overview

Saverr is a self-hosted web app that downloads Movies, TV shows, and Audio from Plex to your server.

## Screenshots

<table>
  <tr>
    <th width="50%">Movie download</th>
    <th width="50%">TV show search</th>
  </tr>
  <tr>
    <td align="center"><a href="docs/movie-download.png"><img src="docs/movie-download.png" width="65%" alt="Saverr downloading 2001: A Space Odyssey, with transfer speed, time remaining, and Pause and Cancel controls"></a></td>
    <td align="center"><a href="docs/tv-search.png"><img src="docs/tv-search.png" width="65%" alt="Saverr TV show search results with 11.22.63 and 24 in the dropdown"></a></td>
  </tr>
  <tr>
    <th width="50%">Artist track selection</th>
    <th width="50%">Settings</th>
  </tr>
  <tr>
    <td align="center"><a href="docs/artist-tracks.png"><img src="docs/artist-tracks.png" width="65%" alt="Artists view with the Track dropdown open for The Magician&#39;s Nephew by C. S. Lewis"></a></td>
    <td align="center"><a href="docs/settings.png"><img src="docs/settings.png" width="65%" alt="Saverr Settings showing Plex account, server and download options with the current server redacted"></a></td>
  </tr>
</table>

## Features

- Search by movie, TV show or artist.
- Download individual files, full seasons, entire shows, albums or an artist’s full collection.
- Pause, resume or cancel a download. Reopen Saverr to check progress.
- Choose a separate destination for each media type.

## Requirements

- Docker with Compose v2
- Access to a Plex Media Server with downloadable media
- Host folders for configuration and downloads, writable by Saverr’s user (default `1000:1000`)

## Quick start

Run these commands as your regular user for the default setup. For custom paths or user IDs, review [Configuration](#configuration) before starting Compose.

```sh
git clone https://github.com/bjjnbbq-ninja/saverr.git
cd saverr
mkdir -p config downloads
docker compose up -d --build
```

Open [localhost:9393](http://localhost:9393) or use your server’s local IP on port `9393`. Create a Saverr account with a password of at least 12 characters. **Settings** opens automatically when Plex is unconfigured.

## Connecting to Plex

**Discovery setup**: Select **Link with Plex** → **Open Plex to sign in** and approve access. Back in Saverr, select **List Servers**, choose a connection and click **Use**.

**Manual setup**: Expand **Enter server manually**, enter the server’s `host:port` and its server access token, then click **Save**.

Select **Test connection**. Once connected, close Settings, search for a title and select **Download**.

## Download locations

Saverr mounts the host’s `DOWNLOAD_DIR` (default `./downloads`) at `/downloads` and creates the following layout.

```text
downloads/
├── movies/
│   └── Movie.mkv
├── tv-shows/
│   ├── Episode.mkv
│   └── Show/Season 1/Episode.mkv
├── albums/
│   ├── Track.flac
│   └── Artist/Album/Track.flac
└── incomplete/
    ├── movies/Movie.mkv.part
    └── movies/Movie.mkv.part.meta
```

**Single episodes and tracks** go directly into `tv-shows/` and `albums/`. **Bulk downloads** use the nested show and artist folders.

- **Change a folder** under **Settings → Folders per media type**. Enter `films` for `/downloads/films`, enter `/downloads` for the root, or clear the field to restore the default. Click **Save folders**.
- **Use another volume** by mounting it at the matching container path. See the commented example under `x-runtime.volumes` in [docker-compose.yml](docker-compose.yml).
- **Resume an interrupted transfer** by starting the same download again. **Cancel** removes the current partial file. Saverr cleans up partial files older than seven days at startup.

## Configuration

The default setup needs no `.env`. If you copy [example.env](example.env), replace its sample `DOWNLOAD_DIR` with an existing host folder.

| Variable | Default | Purpose |
| --- | --- | --- |
| `DOWNLOAD_DIR` | `./downloads` | Host folder for completed and partial files |
| `PUID` / `PGID` | `1000` / `1000` | User and group that run Saverr |
| `SAVERR_USER` / `SAVERR_PASSWORD` | Unset | Supply both credentials to skip account creation |
| `SAVERR_USER_FILE` / `SAVERR_PASSWORD_FILE` | Unset | Paths to mounted credentials, such as `/run/secrets/saverr_password`. Choose one source per field |
| `SAVERR_VERSION` | `latest` | Tag for the locally built image |

## Security

Saverr requires sign-in by default. **Settings → Local network access** lets local devices skip sign-in and grants them full access to settings and downloads. Leave this off behind a proxy.

Saverr stores Plex tokens in `./config/settings.json`. Keep that folder private.

## Updating Saverr

From the project directory, keep `./config`, `.env` and your download folder in place.

```sh
git pull --ff-only
docker compose up -d --build
```

## Backup and recovery

Stop Saverr before backing up or restoring `./config`, `.env` and any mounted secrets. Preserve file ownership and permissions. Start Saverr again with `docker compose up -d`.

To reset an in-app password, stop Saverr, move `./config/auth.json` to a private backup location, restart and create a new account. Leave `settings.json` in place to retain Plex access.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Saverr won’t start | Run `docker compose logs storage-check`. Confirm both host folders exist and are writable by `PUID` and `PGID`. |
| A movie or show is missing | Search from the beginning of the title. Saverr uses Plex’s first-letter index. |
| A download stays at 100% | After completion, open **Settings → Download diagnostics → Copy report** before starting another job. `sync_ms` measures the wait for disk writes. |

## Known limitations

- Saverr supports one account and one active download job at a time.
- For items with multiple versions or parts, Saverr downloads the first part of the first version.
- Bulk downloads skip existing files. Single downloads skip a matching name and size or add a numbered suffix when sizes differ.

## Development

Use Rust 1.89 or later, Python 3 and Node.js. The `dev-overrides` build lets the integration tests use a mock Plex server and temporary folders.

```sh
cargo test --locked
cargo build --release --locked --features dev-overrides
python3 tests/smoke_test.py target/release/saverr
python3 tests/security_test.py target/release/saverr
node tests/access_ui.js
node tests/finalizing_ui.js
```

## Credits and disclosure

Saverr is an independent Rust rewrite of [ninthwalker/saverr](https://github.com/ninthwalker/saverr). It reuses the original interface images and is distributed under the [MIT License](LICENSE).

Claude and Codex assisted with implementation, documentation and testing. The maintainer directed the design and tested the app against a live Plex server. Saverr is unaffiliated with Plex, Inc.
