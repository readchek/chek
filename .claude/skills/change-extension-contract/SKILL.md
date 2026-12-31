---
name: change-extension-contract
description: Change the extension contract in source.wit without breaking older servers or extensions.
---

1. Edit `crates/chek-sources/wit/source.wit`. Prefer an optional export, as
   chapter pagination is, so older components still link.
2. If older servers can't run components built against the change:
   - Bump the `package chek:source@x.y.z` version and `CONTRACT_VERSION`, then
     search for the old `@x.y.z`: it's hard-coded in `chek-sources`, `chek-cli`,
     `extensions/sdk` and `extensions/README.md`.
   - Add a `CONTRACTS` row in `crates/chek-sources/src/lib.rs`, naming the Chek
     release the change ships in, and the same row in
     `crates/chek-cli/src/index.rs`. A test keeps them equal.
3. Update the SDK in `extensions/sdk`.
4. Tell extension repositories to copy their last builds into `previous/`
   before rebuilding (see `extensions/README.md`, "Contract updates").
5. Run the `verify` skill, then update `docs/server.md` ("Extension host").
