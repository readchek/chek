---
name: verify
description: Run the checks CI runs before pushing a change to Chek server.
---

Run from the repository root. Needs Rust 1.97, `libvips-dev` and `libarchive-dev`.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
bunx @redocly/cli@2.64.1 lint openapi.yaml
```

If `mcp/` or `openapi.yaml` changed, also run in `mcp/`:

```sh
bun install --frozen-lockfile && bun run typecheck && bun test && bun run build
node dist/chek-mcp.js tools
```

If `extensions/` changed, run in `extensions/`:

```sh
cargo fmt --all --check
cargo test --locked
cargo clippy --locked --target wasm32-wasip2   # generated bindings warn
```

After a failure, fix it and re-run only what failed. Report a check you couldn't
run as not run.
