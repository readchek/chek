---
name: release-server
description: Cut a Chek server release. Use only when a maintainer asks for one.
---

A release publishes images and a release page that can't be changed afterwards.
Do each step only with the maintainer's approval.

1. Open a pull request that sets the new version in `Cargo.toml`, `Cargo.lock`
   (run `cargo check`) and `openapi.yaml`. Move `CHEK_WEB_REF` in the
   `Dockerfile` to the readchek/app commit the release should bundle. Search
   `mcp/README.md` for server versions to update. The release page lists the
   titles of pull requests merged since the last release, so check they read well.
2. Squash-merge it once CI is green.
3. Run the **Release** workflow (`release.yml`) from the Actions tab with the
   version, such as `0.7.0`. It tags `main`, drafts the release page, and starts
   `publish.yml` (images) and `cli.yml` (the `chek` binaries, which publishes
   the page once they're attached).
4. Check the published image: start it on an empty volume and on a copy of the
   previous release's data, and confirm `/health`, sign-in and `/admin`.
5. Open a pull request in readchek/docs that raises `chekRelease`.

If a publish job fails on a network error, re-run the failed jobs. Don't delete
or move a tag.
