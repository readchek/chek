# 0002: Sources are sandboxed WebAssembly components

Accepted 2026-10-18.

**Context.** Reading from other sites needs third-party code on someone's own
server.

**Decision.** An extension is a WebAssembly component built against
`source.wit`, installed per user from an extension repository. It has no file or
network access beyond the sites its manifest declares. The admin keeps an allow
list of repositories. Tachiyomi and Mihon compatibility isn't part of the core.

**Consequences.** Extensions are portable and contained, but existing Tachiyomi
sources don't run, and every capability has to be added to the host.
