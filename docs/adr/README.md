# Decision records

Why the server's main decisions were made. [server.md](../server.md) describes
how each feature behaves; these records say what was chosen and what it costs.
Add a record when you make or reverse a decision that's hard to undo, numbered
next in line. Don't rewrite an accepted record; add one that supersedes it.

| Record | Decision |
| --- | --- |
| [0001](0001-openapi-is-the-contract.md) | A hand-written `openapi.yaml` is the API contract |
| [0002](0002-wasm-extensions.md) | Sources are sandboxed WebAssembly components |
| [0003](0003-bundle-the-web-app.md) | The server image bundles the web app |
| [0004](0004-extension-contract-versions.md) | Contract changes are versioned with `minServer` |
| [0005](0005-forward-only-migrations.md) | Database migrations only move forward |
| [0006](0006-releases-are-tags.md) | A release is a tag made by the Release workflow |
