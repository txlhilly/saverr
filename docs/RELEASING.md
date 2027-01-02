# Publishing Saverr

The release target is **v0.3.0**. The matching image is **`ghcr.io/txlhilly/saverr:0.3.0`**. The `latest` tag follows the current stable release. GitHub Actions runs the tests and publishes one image for Linux AMD64 and ARM64.

## Pull request checks

Open a pull request against `main` to run **Saverr regression**. Drafts are included. Pushing a commit or reopening the pull request runs the checks again. Open the **Checks** tab for the latest commit and expand the first failing step to see its output.

The workflow validates the Cargo version and lockfile, checks Compose, runs the three JavaScript UI suites, then builds the test image and runs the Rust and Python suites with networking disabled. It uses a read-only repository token and does not publish images. Resolve failures before merging. A green check does not merge the pull request.

The regression job validates both production and development Compose configurations. Use the [development Compose guide](DEVELOPMENT.md) for NAS-specific behavior and live Plex validation on Synology. Record the tested commit and results in the pull request. Manual release checks and stable releases reuse the same regression job before building both image platforms.

## 1. Put the release files on GitHub

1. Open your local Git clone of [txlhilly/saverr](https://github.com/txlhilly/saverr). If you work from a separate project folder, copy the updated source and release files into the clone. Preserve its `.git` directory.
2. Review the changes in GitHub Desktop or your Git client. Include `.github/workflows/regression.yml`, `.github/workflows/release.yml`, both Cargo files, `Dockerfile`, `docker-compose.yml`, `example.env`, `LICENSE`, `README.md`, `docs/`, `src/`, `static/` and `tests/`. Include `tests/reliability_ui.js`, `docs/releases/v0.3.0.md` and the ignore files, especially `tests/Dockerfile.dockerignore`. Exclude `.env`, secrets, live configuration, media and `target/`.
3. Commit as **Prepare Saverr v0.3.0** and push to the default branch. If the branch is protected, merge the changes through a pull request. Confirm the workflow file appears on GitHub. The quick-start links require a public repository.

## 2. Run the release checks

Open [Actions → Saverr release](https://github.com/txlhilly/saverr/actions/workflows/release.yml). Enable Actions if prompted. Select **Run workflow**, choose the default branch and click **Run workflow**. The [manual run](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow) tests the code and builds both platforms without pushing an image.

Wait for **test** and **image** to pass. The sign-in and publishing steps are skipped on a manual run. Record the tested commit and make sure the release tag points to it.

## 3. Publish the GitHub release

1. Open [Draft a new release](https://github.com/txlhilly/saverr/releases/new).
2. Choose **Select tag**, type `v0.3.0` and create the new tag. Set **Target** to the tested commit or the branch if its tip still matches. Use the title **Saverr v0.3.0**.
3. Paste the [release notes](releases/v0.3.0.md). Leave **Set as a pre-release** unchecked and select **Set as the latest release** if offered.
4. Click **Publish release**. Follow the new [Actions run](https://github.com/txlhilly/saverr/actions). Publishing triggers the workflow. Saving a draft or pushing a tag alone does not. [GitHub release instructions](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository)

The workflow checks the tag against Cargo, runs the regression suites and publishes the numbered image using GitHub’s built-in `GITHUB_TOKEN`. It verifies the executable version on both architectures before updating `latest`. No personal token or Docker Hub account is required. Wait for the workflow to finish before announcing the release. [GitHub Container Registry authentication](https://docs.github.com/en/packages/working-with-a-github-packages-registry/working-with-the-container-registry)

## 4. Make the container public once

Open [the Saverr package](https://github.com/txlhilly/saverr/pkgs/container/saverr) or go to **Your profile → Packages → saverr**. Check that the package belongs to `txlhilly` and links to the correct repository.

New packages default to private. Under **Package settings → Danger Zone → Change visibility**, choose **Public** and confirm only when ready. **GitHub makes this change permanent.** [Package visibility documentation](https://docs.github.com/en/packages/learn-github-packages/configuring-a-packages-access-control-and-visibility)

## 5. Verify public access

Run these checks on a Docker host. A fresh Docker configuration tests anonymous pulls without changing your existing sign-in.

```sh
public_config=$(mktemp -d)
docker --config "$public_config" pull ghcr.io/txlhilly/saverr:0.3.0
docker --config "$public_config" pull ghcr.io/txlhilly/saverr:latest
docker run --rm ghcr.io/txlhilly/saverr:0.3.0 --version
```

Expect `saverr 0.3.0` and matching image digests for both pulls when this release is marked latest. Try the [quick start](../README.md#quick-start) in an empty directory on a host with port 9393 available. Confirm the account setup page opens.

## Troubleshooting

- **No workflow run** — Check that Actions is enabled and the tagged commit includes the workflow. A manual run is always a dry run.
- **Package push denied** — Check repository Actions policies. If the package already exists, grant the repository write access under the package’s **Manage Actions access** settings.
- **Temporary runner or registry error** — Open the failed release run and choose **Re-run failed jobs**. If the code needs a fix, publish a new patch version rather than moving a published tag.
- **Switching a development installation** — Preserve your existing `.env`, config and downloads. Copy existing host paths from the old Compose file and `.env` into the release copy’s volume mappings, verify all mounts, then run `docker compose pull` and `docker compose up -d` in the original directory.

## Next release

Update the Saverr version in `Cargo.toml` and `Cargo.lock`, check the README’s download links and examples, and prepare new release notes. Repeat the checks and publish with a matching `v` tag. For a rollback, restore the compatible configuration backup and pin the previous image number in `SAVERR_VERSION`.
