# Self-hosted runner

The Rust job can run on the maintainer's Linux server instead of GitHub's
runners. It is switched on by the `SELF_HOSTED_LINUX` repository variable, so it
can be turned off at any time and the job goes back to GitHub's runners. The
Docker image and OpenAPI jobs always use GitHub's runners.

Pull requests from forks always use GitHub's runners, so code from outside the
repository never runs on the server.

The server is the one set up for chek-reader; its
[RUNNERS.md](https://github.com/readchek/chek-reader/blob/main/.github/RUNNERS.md#linux-server)
covers installing Docker and the runner. The job needs a runner with the
`self-hosted` and `chek-linux` labels that this repository can use:

1. Register the runner for the `readchek` organization rather than one
   repository, so every repository can use it: run `./config.sh` with
   `--url https://github.com/readchek` and a token from **Organization settings
   → Actions → Runners → New runner**. A runner registered to one repository
   only serves that repository.
2. Under **Organization settings → Actions → Runner groups**, let the group the
   runner is in serve this repository.
3. In this repository, under **Settings → Actions → General → Fork pull request
   workflows from outside collaborators**, choose **Require approval for all
   external contributors**.
4. Once the runner shows as **Idle**, add the repository variable
   `SELF_HOSTED_LINUX` set to `true` under **Settings → Secrets and variables →
   Actions → Variables**. Set it to `false` while the server is down, or queued
   jobs wait for it.

Cargo runs in a container of `chek-ci-rust`, an image the job builds from
`.github/ci/rust.Dockerfile`: `rust:1.97-slim-trixie` with libvips, libarchive,
rustfmt and Clippy installed. Docker keeps the image, so the job rebuilds it
only when that file changes or a new week starts. The Cargo registry and target
directory live in the Docker volumes `chek-cargo-registry` and
`chek-cargo-target`. If a build behaves oddly, remove them with
`docker volume rm chek-cargo-registry chek-cargo-target`. The volumes
`chek-apt-cache` and `chek-apt-lists` from the job's earlier setup are no
longer used, and can be removed with
`docker volume rm chek-apt-cache chek-apt-lists`.
