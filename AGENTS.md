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

Rust 1.97, plus `libvips-dev` and `libarchive-dev` (Debian or Ubuntu names).

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
bunx @redocly/cli@2.64.1 lint openapi.yaml
cargo run --bin chek        # serves :8080, data in ./data, logs the setup token
```

Run the first four before pushing; CI runs the same. To run one test, pass its
name: `cargo test --locked -p chek-server <name>`.

A server started with `cargo run` has no web app. Build it in readchek/app's
`web/` with `bun run build:server` and set `CHEK_WEB_DIR` to its `dist-server/`.

For `mcp/` (the `@readchek/mcp` package), run there:
`bun install --frozen-lockfile && bun run typecheck && bun run build`.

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
| `crates/chek-server` | The `chek` binary: HTTP, auth, OPDS, MCP, config |
| `crates/chek-cli` | The `chek ext` command for extension authors |
| `extensions/` | The `chek-extension` SDK |
| `mcp/` | MCP server and CLI, published to npm |
| `deploy/` | Docker Compose files for a normal server and the demo |

[docs/server.md](docs/server.md) has the settled design and behaviour of every
feature. Read the section for what you're changing. [docs/adr](docs/adr/README.md)
records why the main decisions were made.

## Invariants

- `openapi.yaml` is the API contract. Change it in the same pull request as the
  handlers in `crates/chek-server/src/api.rs`. Apps, the docs site and the MCP
  tools are built from it.
- Ids are server-made and never derived from paths or titles. Missing files are
  marked unavailable, not deleted.
- Migrations in `crates/chek-catalog/migrations` are applied by position and
  counted in `PRAGMA user_version`. Add a new file at the end of `MIGRATIONS`;
  never edit, reorder or remove a shipped one.
- A change to `source.wit` that older servers can't run bumps its package
  version and adds a `CONTRACTS` row in both `chek-sources` and `chek-cli`.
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
- Publishing: every push to `main` builds and pushes the `edge` image.
  Releases go through the Release workflow only.

## Scope and conduct

- Complete authorized work end to end. Continue routine, reversible steps without
  repeated approval; ask when a missing decision changes scope, risk or
  correctness.
- Research, planning and documentation requests don't authorize implementation.
- Stay in this repository unless the task spans others. Don't touch the old Chibi
  Manga checkout without explicit authorization.
- Inspect the working tree before editing. Preserve unrelated changes and
  untracked files. Never reset or clean the checkout to make your task easier.
- Don't push to `main`, deploy, publish or send external messages unless asked.
  Use conventional commit messages.
- Write concise, plain English. Separate facts, inference and unperformed checks.
- Keep the README short and project-facing. Put durable decisions in `docs/`.

## Editing and tests

1. Read the affected code and docs before changing it.
2. Make focused edits. Don't rewrite source with ad hoc scripts; use
   established formatters, generators or codemods.
3. Prefer concrete types and simple code. Avoid speculative abstractions,
   unrelated refactors and dependencies without a clear benefit.

**Add a test only when it pins down behaviour clients rely on.** The tests in
`crates/chek-server/src/tests` drive a real server over HTTP and check what
`openapi.yaml` promises; add to them when a change alters that contract. Don't
add unit tests for what the compiler, an existing test or a quick manual check
already covers. Never skip or loosen a test to get CI green.

## JavaScript

Use Bun, not Node, npm, pnpm or npx, for everything in this repository. The
`mcp/` package runs on Node once published, so its source uses Node's APIs.

## Skills

`.claude/skills` has the repeated workflows: `verify`, `release-server` and
`change-extension-contract`.
