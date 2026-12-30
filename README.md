# Saverr

## Overview

Saverr is a self-hosted web app that downloads Movies, TV shows, and Audio from a local or remote Plex server.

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

- Search by Movie, TV show or Artist (music, audiobooks, and other audio content supported by Plex).
- Download individual files, full seasons, entire shows, albums, or an artist’s full collection.
- Pause, resume or cancel a download. Reopen Saverr to check progress.
- Choose a separate destination for each media type or use default structure defined below.

## Requirements

- Docker with Compose (AMD64 or ARM64). Tested on RaspbianOS and Ubuntu 24.04 LTS.
- Access to a local or shared Plex Media Server
- Writable storage for configuration and downloads

## Quick start

Saverr runs from [GitHub Container Registry](https://github.com/txlhilly/saverr/pkgs/container/saverr). For a fresh install, download the two configuration files from [v0.2.0](https://github.com/txlhilly/saverr/releases/tag/v0.2.0) with `curl`.

```sh
mkdir -p saverr/config && cd saverr
base=https://raw.githubusercontent.com/txlhilly/saverr/v0.2.0
curl -fsSLO "$base/docker-compose.yml"
curl -fsSL "$base/example.env" -o .env
```

Set `DOWNLOAD_DIR` in `.env` to a new or existing host folder. Check `PUID` and `PGID` if your user differs from `1000:1000`. Start Saverr from the same directory.

```sh
docker compose pull
docker compose up -d
```

Open [localhost:9393](http://localhost:9393) or use your server’s local IP on port `9393`. If you didn't define `SAVERR_USER` / `SAVERR_PASSWORD` then create a Saverr account with a password of at least 12 characters. **Settings** opens automatically when Plex is unconfigured.

## Connecting to Plex

### Discovery setup:
1. Under **Settings** select **Link with Plex** → **Open Plex to sign in** and approve access. Close the Plex approval browser window.
2. Back in Saverr, select **List Servers**, 
3. Choose a connection and click **Use**.

### Manual setup:
1. Expand **Enter server manually**
2. Enter the server’s `host:port` and its server access token
3. Click **Save**.

Select **Test connection**. Once connected, close Settings, search for a title and select **Download**.

## Download locations

Compose mounts the host folder specified by `DOWNLOAD_DIR` in `.env` at `/downloads` inside Saverr. With the supplied `downloads/` setting, the host layout looks like this.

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

- **Change folder location** under **Settings → Folders per media type**. Enter `films` for `/downloads/films`, enter `/downloads` for the root, or clear the field to restore the default. Click **Save folders**.
- **Use separate host folders** by uncommenting the matching variable in `.env` and volume in [docker-compose.yml](docker-compose.yml). Set the variable to an existing host folder and leave that media type’s folder at its default in Settings. Partial files stay under `DOWNLOAD_DIR/incomplete/`.
- **Resume an interrupted transfer** with **Resume download** after restarting Saverr. **Dismiss** hides the prompt and keeps the partial file. You can also select the same download again. **Cancel** removes the current partial file.
- **Settings → Resume failed downloads automatically** is off by default. When enabled, Saverr retries the last interrupted or failed transfer on startup and makes one extra attempt after 30 seconds if connection retries run out with progress saved. Manually paused jobs wait for you.

Saverr tracks one request in `./config/download.json`. Starting a different download replaces the prompt. Recovery checks the Plex server and destination, then validates partial files before reusing them. Saverr cleans up partial files older than seven days at startup. A forced stop is logged on the next startup.

## Configuration

Quick start saves [example.env](example.env) as `.env` alongside [docker-compose.yml](docker-compose.yml). Compose requires a nonempty `DOWNLOAD_DIR`. Run `docker compose up -d` after changing paths. Existing files stay in their original location.

| Variable | Default | Purpose |
| --- | --- | --- |
| `DOWNLOAD_DIR` | `./downloads` | Required host folder for partial and completed files |
| `DOWNLOAD_DIR_MOVIES` | unset | Optional host folder for `/downloads/movies` |
| `DOWNLOAD_DIR_TVSHOWS` | unset | Optional host folder for `/downloads/tv-shows` |
| `DOWNLOAD_DIR_ARTISTS` | unset | Optional host folder for `/downloads/albums` |
| `PUID` / `PGID` | `1000` / `1000` | User and group that run Saverr |
| `SAVERR_USER` / `SAVERR_PASSWORD` | unset | Supply both credentials to skip account creation |
| `SAVERR_USER_FILE` / `SAVERR_PASSWORD_FILE` | unset | Container paths to credential files. Uncomment the matching variables in Compose and use one source per field. See [Docker Compose secrets](https://docs.docker.com/compose/how-tos/use-secrets/). |
| `SAVERR_VERSION` | `latest` | Image tag for `ghcr.io/txlhilly/saverr`. Set `0.2.0` to pin the first release. |

## Security

Saverr requires sign-in by default. **Settings → Local network access** lets local devices skip sign-in and grants them full access to settings and downloads. Leave this off behind a proxy.

Keep `./config` private.

- `auth.json` stores the in-app username, a random salt, a PBKDF2-SHA256 password hash (600,000 iterations) and the local sign-in bypass setting. Saverr never saves the plaintext password in this file.
- Docker credentials override `auth.json`. If you change local access while using them, `external-access.json` stores the username and bypass setting.
- `settings.json` contains Plex tokens and server settings.

Run `docker compose logs saverr` to review sign-in and setup attempts, sign-outs and changes to local sign-in bypass. Each entry includes the time, connecting IP and active credential source. Behind a proxy, the IP may be the proxy’s address. For failed sign-ins, `source` identifies the account Saverr checked. Bypass entries include `enabled` and `via` (setup or settings). These entries omit usernames, passwords and session cookies.

## Updating Saverr

Review the [release notes](https://github.com/txlhilly/saverr/releases) for configuration changes. Keep `./config`, `.env` and your download folders in place. If you pinned a version, change `SAVERR_VERSION` to the desired image tag first. From the directory containing `docker-compose.yml`, run

```sh
docker compose pull
docker compose up -d
```

## Backup and recovery

Stop Saverr before backing up or restoring `./config`, `.env` and any mounted secrets. Preserve file ownership and permissions. Start Saverr again with `docker compose up -d`.

To reset an in-app password, stop Saverr, move `./config/auth.json` to a private backup location, restart and create a new account. Leave `settings.json` in place to retain Plex access.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Sign-in still uses the saved account after editing `.env` | Set both `SAVERR_USER` and `SAVERR_PASSWORD`, then run `docker compose up -d --force-recreate`. Check **Settings → Local network access → Active credentials** or look for `authentication configuration` in the startup log. A saved Docker bypass applies to the matching username. |
| `Permission denied` on `/config` or `/downloads`, or Saverr keeps restarting | Check `docker compose logs saverr`. Docker may have created missing host folders as root. Make sure `./config` and `./downloads` (or `DOWNLOAD_DIR`) are writable by `PUID:PGID` (default `1000:1000`). For new, empty default folders, run `sudo chown 1000:1000 ./config ./downloads`, then `docker compose up -d`. |
| A movie or show is missing | Search from the beginning of the title. Saverr uses Plex’s first-letter index. |
| A download stays at 100% | After completion, open **Settings → Download diagnostics → Copy report** before starting another job. `sync_ms` measures the wait for disk writes. |

## Known limitations

- Saverr supports one account and one active download job at a time.
- For items with multiple versions or parts, Saverr downloads the first part of the first version.
- Bulk downloads skip existing files. Single downloads skip a matching name and size or add a numbered suffix when sizes differ.

## Credits and disclosure

Saverr is an independent Rust rewrite of [ninthwalker/saverr](https://github.com/ninthwalker/saverr). It reuses the original interface images and is distributed under the [MIT License](LICENSE).

Claude and Codex assisted with implementation, documentation and testing. The maintainer directed the design and tested the app against a live Plex server.

Saverr is unaffiliated with Plex, Inc.
