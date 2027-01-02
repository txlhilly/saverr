# Development with Docker Compose

Run these commands from the checkout root on a Docker host with Compose V2.
The development project builds the current working tree with the release
Dockerfile. It uses its own network, container, image tag and host paths.
The production [quick start](../README.md#quick-start) remains separate.

## One-time setup

Check the host and copy the template only if you need a new file.

```sh
sudo docker compose version
id
test -f .env.dev || cp example.dev.env .env.dev
```

Edit `.env.dev` locally. Set `DEV_PUID` and `DEV_PGID` to the numeric owner
IDs and set both directory variables to distinct absolute paths outside the
checkout. Use existing development folders to keep a saved account and Plex
link. For a fresh installation, create the folders as the intended user before
starting. Never point either mount at production data.

Example Synology paths:

```dotenv
DEV_CONFIG_DIR=/volume1/docker/saverr-dev/config
DEV_DOWNLOAD_DIR=/volume1/docker/saverr-dev/downloads
```

The default address is `http://127.0.0.1:9394`. To connect from another machine,
set `DEV_BIND_IP` to the NAS address on your trusted LAN and use that address
in your browser. Check saved local sign-in bypass settings before allowing LAN
access. Choose a free `DEV_PORT` if needed. Keep the internal port at 9393.

Keep credentials out of the environment file. Saverr reads its saved account
from `/config` or prompts for setup on first use. Git and the Docker build
exclude `.env.dev`. The development service does not pass production account
variables into the container.

## Validate and start

Check the rendered project name, port, user and both mount sources. Stop if
they overlap production. If a manually started container already uses the name
`saverr-dev`, verify its mounts and retire it before starting Compose.

```sh
sudo docker compose -p saverr-dev --env-file .env.dev -f docker-compose.dev.yml config
git status --short --branch
```

Build and start in one command. Repeat after switching branches or editing
source. The image label records HEAD, so record any uncommitted edits separately.

```sh
sudo env DEV_REVISION="$(git rev-parse HEAD)" docker compose -p saverr-dev --env-file .env.dev -f docker-compose.dev.yml up -d --build
```

## Verify the build

```sh
sudo docker compose -p saverr-dev --env-file .env.dev -f docker-compose.dev.yml ps
sudo docker exec saverr-dev /saverr --version
sudo docker inspect saverr-dev --format '{{.State.Health.Status}} {{index .Config.Labels "org.opencontainers.image.revision"}}'
git rev-parse HEAD
sudo docker inspect saverr-dev --format '{{range .Mounts}}{{println .Source "->" .Destination}}{{end}}'
```

Wait for `healthy`. Compare the version with `Cargo.toml` and the revision with
the Git output. A build without `DEV_REVISION` reports `unknown`. If startup
fails, check `sudo docker logs --tail 50 saverr-dev` and directory permissions.

For a coexistence test, use an isolated host with a disposable release instance
on port 9393 and its own storage. Check both instances are healthy and their
mounts differ. Test the development UI on port 9394. After shutdown, confirm
the release instance remains healthy. A production service on another machine
alone cannot verify same-host isolation.

## Shut down

```sh
sudo docker compose -p saverr-dev --env-file .env.dev -f docker-compose.dev.yml down
```

This removes the development container and project network. The local image
and both host directories remain. Start again with the same command from
**Validate and start** and verify the saved account, Plex connection and
downloads persist. Record the commit, version and results in the pull request.
