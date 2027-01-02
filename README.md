# Saverr

## Overview

Saverr is a self-hosted web app that downloads Movies, TV shows, and Audio from a local or remote Plex server.

To test a local source build with separate storage and a dedicated port, see [Development with Docker Compose](docs/DEVELOPMENT.md).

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

- Docker with Docker Compose
- Access to a local or shared Plex Media Server
- Writable storage for configuration and downloads

## Quick start

Saverr runs from [GitHub Container Registry](https://github.com/txlhilly/saverr/pkgs/container/saverr). For a fresh install, download the sample files from the [public repository](https://github.com/txlhilly/saverr).

```sh
mkdir -p saverr && cd saverr
base=https://raw.githubusercontent.com/txlhilly/saverr/main
curl -fsSLO "$base/docker-compose.yml"
curl -fsSL "$base/example.env" -o .env
mkdir -p config downloads
id -u
id -g
```

Edit `docker-compose.yml` before starting Saverr. Replace the two `/path/to/...` examples with writable host paths. For the folders created above, use

```yaml
    volumes:
      - ./config:/config
      - ./downloads:/downloads
```

Keep the container paths on the right unchanged. If your user or group ID differs from `1000`, set `PUID` and `PGID` in `.env` to the respective values printed above. Create any custom host directories before starting Compose so Docker doesn’t create them as root.

```sh
docker compose config --quiet
docker compose pull
docker compose up -d
docker compose ps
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

The host folder mounted at `/downloads` contains the following folders by default.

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
- **Use separate host folders** by uncommenting the desired mount in [docker-compose.yml](docker-compose.yml). Replace its host path with an existing writable folder. Keep the default folder for that media type in Settings. Partial files stay in `/downloads/incomplete/` inside the container.
- **Resume an interrupted transfer** with **Resume download** after restarting Saverr. **Cancel** asks for confirmation and deletes the interrupted file and its recovery metadata. Completed files stay in place. Older recovery records may require the original Plex server to identify the file. If Saverr cannot verify the file, it leaves the recovery prompt in place. During preparation, cancellation stops the job before transfer. Finalizing a file cannot be interrupted from the UI.
- **Settings → Resume failed downloads automatically** is off by default. When enabled, Saverr retries the last interrupted or failed transfer on startup and makes one extra attempt after 30 seconds if connection retries run out with progress saved. Manually paused jobs wait for you.

Saverr logs manual **Resume** and **Cancel** actions in the container logs. Enable **Log errors and download actions to a file** in Settings to also record them in `/config/saverrLog.txt`.

Saverr tracks one request in `./config/download.json`. Starting a different download replaces the prompt. Recovery checks the Plex server and destination, then validates partial files before reusing them. Saverr cleans up partial files older than seven days at startup. A forced stop is logged on the next startup.

## Configuration

Set host paths directly under `volumes` in [docker-compose.yml](docker-compose.yml). The settings in [example.env](example.env) are optional. Run `docker compose up -d` after changing paths. Existing files stay in their original location.

| Variable | Default | Purpose |
| --- | --- | --- |
| `PUID` / `PGID` | `1000` / `1000` | User and group that run Saverr |
| `SAVERR_USER` / `SAVERR_PASSWORD` | unset | Supply both credentials to skip account creation |
| `SAVERR_USER_FILE` / `SAVERR_PASSWORD_FILE` | unset | Container paths to credential files. Uncomment the matching variables in Compose and use one source per field. See [Docker Compose secrets](https://docs.docker.com/compose/how-tos/use-secrets/). |
| `SAVERR_VERSION` | `latest` | Image tag for `ghcr.io/txlhilly/saverr`. Set `0.3.0` to pin this release. |

## Security

Saverr requires sign-in by default. **Settings → Local network access** lets local devices skip sign-in and grants them full access to settings and downloads. Leave this off behind a proxy.

Keep `./config` private.

- `auth.json` stores the in-app username, a random salt, a PBKDF2-SHA256 password hash (600,000 iterations) and the local sign-in bypass setting. Saverr never saves the plaintext password in this file.
- Docker credentials override `auth.json`. If you change local access while using them, `external-access.json` stores the username and bypass setting.
- `settings.json` contains Plex tokens and server settings.

Run `docker compose logs saverr` to review sign-in and setup attempts, sign-outs and changes to local sign-in bypass. Each entry includes the time, connecting IP and active credential source. Behind a proxy, the IP may be the proxy’s address. For failed sign-ins, `source` identifies the account Saverr checked. Bypass entries include `enabled` and `via` (setup or settings). These entries omit usernames, passwords and session cookies.

## Updating Saverr

You can keep your existing Compose file and `.env` when updating the image. If you switch to the new sample, copy the existing host paths into the new volume mappings before starting Saverr. Include any separate media mounts. The examples below assume your configuration folder is `./config`.

Review the [release notes](https://github.com/txlhilly/saverr/releases) for configuration changes. Keep `./config`, `.env` and your download folders in place. If you pinned a version, change `SAVERR_VERSION` to the desired image tag first. From the directory containing `docker-compose.yml`, run

```sh
docker compose pull
docker compose up -d
```

## Backup and recovery

Stop Saverr before backing up or restoring `docker-compose.yml`, `./config`, `.env` and any mounted secrets. Preserve file ownership and permissions. Start Saverr again with `docker compose up -d`.

To reset an in-app password, stop Saverr, move `./config/auth.json` to a private backup location, restart and create a new account. Leave `settings.json` in place to retain Plex access.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Sign-in still uses the saved account after editing `.env` | Set both `SAVERR_USER` and `SAVERR_PASSWORD`, then run `docker compose up -d --force-recreate`. Check **Settings → Local network access → Active credentials** or look for `authentication configuration` in the startup log. A saved Docker bypass applies to the matching username. |
| `Permission denied` on `/config` or `/downloads`, or Saverr keeps restarting | Check `docker compose logs saverr`. Docker may have created missing host folders as root. Make sure every host folder listed under `volumes` exists and is writable by `PUID:PGID` (default `1000:1000`). Restart with `docker compose up -d`. |
| Connection to Saverr lost | Three consecutive status checks failed. Saverr keeps checking while the tab is visible and clears the warning automatically when it reconnects. Check the current status before starting another download. |
| A movie or show is missing | Search from the beginning of the title. Saverr uses Plex’s first-letter index. |
| A download stays at 100% | After completion, open **Settings → Download diagnostics → Copy report** before starting another job. `sync_ms` measures the wait for disk writes. |

## Roadmap

These release targets may change. Track progress in [GitHub Issues](https://github.com/txlhilly/saverr/issues). Completed items move to the [release notes](https://github.com/txlhilly/saverr/releases) when they ship.

| Target | Planned changes |
| --- | --- |
| [v0.3.1](https://github.com/txlhilly/saverr/issues?q=is%3Aissue+milestone%3Av0.3.1) | Keep resumable files and their metadata together during cleanup, save the selected Plex connection, show accurate progress when sizes are unknown, check dependencies, test pull requests, and isolate development builds. |
| [v0.4.0](https://github.com/txlhilly/saverr/issues?q=is%3Aissue+milestone%3Av0.4.0) | Speed up artist searches, reduce memory use, fetch album details concurrently, show preparation progress, keep the interface responsive during file checks, and benchmark performance. |
| [v0.5.0](https://github.com/txlhilly/saverr/issues?q=is%3Aissue+milestone%3Av0.5.0) | Explain Plex errors, warn before replacing an interrupted download, and disconnect an account or server from Settings. |
| [v0.6.0](https://github.com/txlhilly/saverr/issues?q=is%3Aissue+milestone%3Av0.6.0) | Queue, reorder and remove downloads across restarts while transferring one file at a time. |

## Known limitations

- Saverr supports one account and one active download job at a time.
- For items with multiple versions or parts, Saverr downloads the first part of the first version.
- Bulk downloads skip existing files. Single downloads skip a matching name and size or add a numbered suffix when sizes differ.

## Credits and disclosure

Saverr is an independent Rust rewrite of [ninthwalker/saverr](https://github.com/ninthwalker/saverr). It reuses the original interface images and is distributed under the [MIT License](LICENSE).

Claude and Codex assisted with implementation, documentation and testing. The maintainer directed the design and tested the app against a live Plex server.

Saverr is unaffiliated with Plex, Inc.
