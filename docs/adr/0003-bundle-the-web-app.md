# 0003: The server image bundles the web app

Accepted 2026-10-26.

**Context.** Most home servers start on plain HTTP, and a page served over HTTPS
can't call them.

**Decision.** The image builds readchek/app's `web/` at the commit in
`CHEK_WEB_REF` and serves it at `/`, with the admin panel at `/admin`.

**Consequences.** A server works in a browser with no other setup. Web changes
ship to servers only when a release moves `CHEK_WEB_REF`, so the web app has to
tolerate older servers.
