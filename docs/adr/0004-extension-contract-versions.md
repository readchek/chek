# 0004: Contract changes are versioned with minServer

Accepted 2026-11-09, shipped in 0.5.4.

**Context.** A component built against a newer contract fails to link on an
older server.

**Decision.** `chek ext` writes `minServer` for each build from the `CONTRACTS`
table. Servers skip builds they can't run. Repositories keep old builds in
`previous/`.

**Consequences.** A breaking contract change costs a version bump, a table row
(in two crates until `chek ext try` made the command use `chek-sources`), and a rebuild by each repository.
