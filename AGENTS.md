# AGENTS.md

Guidance for anyone changing this repository, human or agent. Follow the user's
current scope and explicit decisions first. Guidance and skills don't authorize
extra work.

## What this is

Chek server, a self-hosted library server for books and comics, written in Rust.
It ships as a Docker image (`ghcr.io/readchek/chek`) with the web app from
[readchek/app](https://github.com/readchek/app) built in. The apps live there,
[Chek Reader](https://github.com/readchek/chek-reader) reads publications, and
[chek.page](https://github.com/readchek/chek.page) is the website.

## Build, test, run

Use exactly Rust 1.97 (`rustup override set 1.97`): newer Clippy fails
`-D warnings`. Also install `libvips-dev` and `libarchive-dev` (Debian or Ubuntu
names).

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
bunx @redocly/cli@2.64.1 lint openapi.yaml
# Serves 127.0.0.1:8080 and logs the setup token.
cargo run --bin chek-server   # data in ./data
```

Run the first four before pushing; CI runs them too. To run one test, pass its
name: `cargo test --locked -p chek-server <name>`.

A pull request runs the CI jobs its files need, listed in
`.github/ci/changes.sh`. "All checks" is the one result that counts: it prints
what failed, and it fails when a job is skipped without reason or takes twice
its time in `.github/ci-budgets.json`.

A server started this way has no web app. Run `bun run dev:server` in
readchek/app's `web/` for one that reloads as you edit, or build it there with
`bun run build:server` and set `CHEK_WEB_DIR` to its `dist-server/`.

For `mcp/` (the `@readchek/mcp` package), run there:
`bun install --frozen-lockfile && bun run typecheck && bun run build`.

For `e2e/`, which opens the real server and its bundled web app in a browser,
build `chek-server`, then run there:
`bun install --frozen-lockfile && bun run web && bun run test`. It uses your
Chrome, or the browser `CHROME_PATH` names.

For extensions, `rustup target add wasm32-wasip2`, then see
[extensions/README.md](extensions/README.md). `extensions/` is its own Cargo
workspace, so root `cargo` commands skip it.

## Architecture

| Path | Contents |
| --- | --- |
| `crates/chek-catalog` | Data model, SQLite migrations and queries |
| `crates/chek-formats` | Format detection, metadata, page indexes, covers, PDF and CBZ export |
| `crates/chek-library` | Folder scanning, source syncing and scan jobs |
| `crates/chek-komga`, `crates/chek-kavita` | Clients for those servers' APIs |
| `crates/chek-sources` | WebAssembly extension host; contract in `wit/source.wit` |
| `crates/chek-server` | The server, binary `chek-server` (`chek` in the image): HTTP, auth, OPDS, MCP, config |
| `crates/chek-cli` | The `chek` binary, whose `chek ext` extension authors use |
| `extensions/` | The `chek-extension` SDK |
| `mcp/` | MCP server and CLI, published to npm |
| `e2e/` | The browser checks of a new user's first hour and of an upgrade from an older release |
| `deploy/` | Docker Compose files for a normal server and the demo |

[docs/server.md](docs/server.md) has the settled design and behaviour of every
feature. Read the section for what you're changing. [docs/adr](docs/adr/README.md)
records why the main decisions were made.

## Invariants

- `openapi.yaml` is the API contract. Change it in the same pull request as the
  handlers in `crates/chek-server/src/api.rs`. The docs site and MCP tools are
  generated from it, and the apps' clients are written against it.
- Ids are server-made and never derived from paths or titles. Missing files are
  marked unavailable, not deleted.
- Migrations in `crates/chek-catalog/migrations` are applied by position and
  counted in `PRAGMA user_version`. Add a new file at the end of `MIGRATIONS`;
  never edit, reorder or remove a shipped one.
- A change to `source.wit` that older servers can't run bumps its package
  version and adds a `CONTRACTS` row in `chek-sources`.
- Library grants hide: anything outside a reader's grants answers as not found.
- `unsafe` code is forbidden across the workspace.
- Every listener sets `TCP_NODELAY`.
- Catalog and scan code blocks; call it from async code through `spawn_blocking`.
- Keep scan work capped below the core count so requests stay fast during scans.

## Gotchas

- Bump `wasmtime` and `wasmtime-wasi` together. Separate updates don't build.
- Call libvips operations without `_with_opts`: those set every option of the
  newest libvips and fail on older versions.
- The Docker image builds readchek/app's `web/` at `CHEK_WEB_REF` in the
  `Dockerfile`. Web changes reach a server only when that commit is moved.
- Debug builds keep line tables only for our crates. Run `cargo sweep` now and
  then rather than deleting `target/` wholesale.
- Publishing: every push to `main` builds and pushes the `edge` image. Never
  push a tag: `x.y.z` publishes release images and `mcp-v*` publishes to npm.
  Releases go through the Release workflow only.

## Scope and conduct

- Complete authorized work end to end. Continue routine, reversible steps without
  repeated approval; ask when a missing decision changes scope, risk or
  correctness.
- Research, planning and documentation requests don't authorize implementation.
  Stop when asked and resume only when authorized.
- Research proposals are starting points to validate, not implemented
  capabilities. Check date-sensitive claims against current primary sources.
- Delegate only when asked, or when applicable instructions call for it.
- Stay in this repository unless the task spans others. Don't touch the old Chibi
  Manga checkout without explicit authorization.
- Inspect the working tree before editing. Preserve unrelated changes,
  untracked files and exported `.agents/` skills. Never reset or clean the checkout to make your task easier.
- `main` only takes changes from the merge queue, which runs every CI job on the
  result first. Press "Merge when ready" or turn on auto-merge. A direct merge or
  push is refused.
- Don't commit, push, deploy, publish or send external messages unless asked or
  already authorized. Use conventional commit messages.
- Write concise, plain English. Separate facts, inference and unperformed checks.
- Keep the README short and project-facing. Put durable decisions in `docs/`.

## Editing and tests

1. Read the affected code and docs before changing it.
2. Make focused edits. Don't rewrite source with ad hoc scripts; use
   established formatters, generators or codemods.
3. Prefer concrete types and simple code. Avoid speculative abstractions,
   unrelated refactors and dependencies without a clear benefit. Add a crate
   only for a new responsibility.
4. Inspect the diff. Format only files in scope, and report what you couldn't
   check.

**Add a test only when it pins down behaviour clients rely on.** The tests in
`crates/chek-server/src/tests` drive a real server over HTTP and check what
`openapi.yaml` promises; add to them when a change alters that contract. Don't
add unit tests for what the compiler, an existing test or a quick manual check
already covers. Don't disguise tests as temporary verification scripts. Never
skip or loosen a test to get CI green.

## JavaScript

Use Bun, not Node, npm, pnpm or npx, for everything in this repository. The
`mcp/` package runs on Node once published, so its source uses Node's APIs and
CI starts the built bundle with Node. Bun loads `.env`, so don't add dotenv. In
new code prefer Bun's built-ins (`Bun.serve`, `bun:sqlite`, `Bun.file`), and
don't add Vite or webpack.

## Skills

`.claude/skills` has the repeated workflows: `verify`, `release-server` and
`change-extension-contract`.
