# 0006: A release is a tag made by the Release workflow

Accepted 2026-10. Draft release pages and CLI binaries added 2026-12.

**Context.** A release has to publish images and CLI binaries that match.

**Decision.** A pull request sets the version, then the Release workflow tags
`main`, drafts the release page and starts the image and CLI workflows. Release
pages are immutable once published.

**Consequences.** A bad release is fixed by a new version, not by moving a tag.
