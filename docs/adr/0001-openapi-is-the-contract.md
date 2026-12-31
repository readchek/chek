# 0001: A hand-written openapi.yaml is the API contract

Accepted 2026-10-18.

**Context.** The apps, the web app and other people's clients need one
description of the API that doesn't drift with the Rust code.

**Decision.** `openapi.yaml` is written by hand and is the contract. Handlers
change in the same pull request. The server tests check what it promises over
HTTP.

**Consequences.** The docs site and the MCP tools are generated from it, so a
wrong description there is wrong everywhere. Nothing generates it from the
handlers, so tests and review have to catch a mismatch.
