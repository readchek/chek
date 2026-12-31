# 0005: Database migrations only move forward

Accepted, in use since the first release.

**Context.** People update a container and expect their data to carry over.

**Decision.** Each SQL file in `crates/chek-catalog/migrations` runs once, in
order, counted by `PRAGMA user_version`. There are no down migrations. A server
refuses a database newer than it knows.

**Consequences.** A shipped migration is never edited. Going back to an older
release needs a backup taken before the update.
