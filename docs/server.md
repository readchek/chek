# Server design

Settled with Arya on 2026-10-18. The full reasoning, options and spike results
are in the planning doc; this page keeps the decisions next to the code.

## Decisions

- **First milestone.** One household points the server at folders of books and
  comics, browses them, reads them in the Chek app and resumes on another
  device. The public release adds uploads, Komga and Kavita import, extension
  sources, more formats, metadata editing, sign-in providers, bookmarks and
  annotations.
- **Stack.** Rust with axum on tokio, SQLite for storage and libvips for images.
  A latency spike on the real reader corpus measured a comic page from disk at
  6.1 ms p50 and 18 ms p99 under 16 concurrent clients.
- **Data model.** Library (folder or source), series, publication, content (a
  file or a remote item), page, user and progress. Remote sources are modelled
  from day one. Ids are server-made and never derived from paths or titles.
  Missing files are marked unavailable, not deleted.
- **API.** A hand-written [`openapi.yaml`](../openapi.yaml) is the contract. The
  app generates its client from a tagged release. An OPDS 2 catalog under
  `/opds/v2` serves other reader apps.
- **Extensions.** WebAssembly components installed per user from extension
  repositories, run in a sandbox with no file or network access except the
  sites they declare. The admin keeps an allow list that ships with the
  official repository and one switch that lets users add any repository.
  Tachiyomi or Mihon compatibility is not part of the core.

## Code layout

| Crate | Responsibility |
| --- | --- |
| `chek-bench` | Benchmark of scans and catalog queries on a synthetic library; see its [README](../crates/chek-bench/README.md) |
| `chek-catalog` | Data model, SQLite migrations and queries |
| `chek-cli` | The `chek` command, whose `chek ext` extension authors use to start a source, run it in the same host as the server, build a repository and deploy it |
| `chek-formats` | Format detection, metadata, page indexes and covers for each format, and chapter export to PDF and CBZ |
| `chek-kavita` | Client for Kavita's REST API, which Kavita source libraries read |
| `chek-komga` | Client for Komga's REST API, which Komga source libraries read |
| `chek-library` | Folder scanning, source syncing, change detection and scan jobs, with workers capped below the core count |
| `chek-sources` | Extension host for WebAssembly sources: the contract in `wit/source.wit` and the sandbox that runs it |
| `chek-server` | The `chek` binary: HTTP handlers, config and logging |

The `chek-extension` SDK lives in [`extensions/`](../extensions/README.md), a
workspace of its own that builds to WebAssembly. Sources themselves live in
their own repositories, and `chek ext build` builds them into a repository folder.

## Serving

- Comic pages are read from the offset stored in the page index, so a request
  never reopens the archive's directory. The page's original bytes are sent
  unchanged.
- CBZ (ZIP) and CBT (tar) comics are indexed this way. Tar stores entries
  uncompressed after their headers, so CBT pages are served like stored ZIP
  entries; ustar, GNU long-name and pax headers are read.
- CBR (RAR 4 and 5) and CB7 (7-Zip) comics are read through libarchive.
  Their entries are compressed, often as one solid stream, so they have no
  offsets to serve from: a page request walks the archive's headers to the
  page and decompresses it. In a solid archive that means decompressing
  every earlier page too, so a solid RAR or a 7-Zip archive stays open for
  five minutes after its last page was read, with the next pages ready.
  7-Zip usually starts its compression afresh every 64 MB, and a page is read
  from the nearest such place. A RAR has none, so opening one far into the
  book is slow once. At most four stay open, each keeping up to 16 MB of
  pages.
- Comic archives are often saved under the wrong comic extension, such as a
  ZIP named `.cbr`, so a file with any comic extension takes its format from
  its bytes.
- Books are served as whole files for the app to lay out: EPUB, PDF, MOBI
  (`.mobi`, `.azw`, `.prc`), AZW3, FB2, plain text (`.txt`) and Markdown
  (`.md`, `.markdown`). Kindle books, like comics, take their format from
  their bytes: the MOBI header's version tells KF8 (AZW3) from older MOBI
  whatever the extension says. Text and Markdown files are accepted when
  their start has no NUL bytes and few control characters. FB2 inside a ZIP
  (`.fb2.zip`, `.fbz`) is read from the archive's `.fb2` entry, listed as
  `fb2` and served as `application/x-zip-compressed-fb2`. DRM-protected
  Kindle books are
  served as they are; Chek doesn't remove DRM.
- Before serving a file or a page, the server compares the file's size and
  modification time with what the scan recorded. If they differ, it starts a
  rescan and answers `409 content_changed`, because stored offsets would no
  longer match the file.
- An admin can point a library at the folder its files moved to, or change a
  Komga or Kavita library's address, account or key, with
  `PATCH /api/v1/libraries/{id}`. Files are known by their path inside the
  folder and source items by their id, so books found again keep their ids and
  everyone's progress; deleting the library and adding it again would lose
  both. Credentials are sent in full each time and never returned, so nobody
  can send a stored key to another address. The folder or source can't change
  while a scan is reading it.
- Covers are JPEG thumbnails that fit within 400 by 600 pixels, made by
  libvips at scan time and stored in the data folder under `covers/`, named
  by the file's content hash. Comic covers come from the first page, EPUB covers
  from the package's cover image and PDF covers from the first page. Poppler
  draws that page straight from the file, since through libvips it would hold
  the whole PDF in memory. MOBI and AZW3 covers are the image record their
  EXTH header marks, and FB2 covers the `<binary>` image its `<coverpage>`
  points at. Text and Markdown books have no cover.
- Every folder library is rescanned at startup to catch changes made while
  the server was down, and again every `CHEK_FOLDER_SCAN_MINUTES` (60 by
  default; 0 turns the timer off) so files added while it runs show up.
  Unchanged files are skipped by size and modification time. A timer
  rather than watching the folders, because file events don't arrive from
  network shares and many container mounts.
- The API's and OPDS's own answers over 1 KB are sent with gzip to clients
  that accept it, which makes a list about a tenth of its size. Pages,
  covers and books are sent as they are.

Every refusal under `/api` and `/opds` is JSON with a `code` and a `message`,
including those the web framework makes itself, such as an id that isn't a
number or a method a route doesn't take.

## Uploads

- Admins upload a file into a folder library by path. The body streams to a
  hidden temporary file beside its destination, so a scan never reads a
  partial file. The file must match its extension, and then it is moved into
  place and recorded the way a scan records it.
- Uploads never replace a file; a taken path answers `409 file_exists`.
  Paths must be plain names that stay inside the library, and folders that
  resolve outside it through a link are refused.
- A scan marks every file it didn't list at its start as unavailable, so
  recording an upload waits for a running scan of the same library. The
  request waits up to 20 seconds and then answers 202 while recording
  carries on.
- `CHEK_MAX_UPLOAD_BYTES` caps each file, 2 GiB by default. Uploads need the
  library folder mounted read-write.

## Komga libraries

- An admin can add a Komga server as a source library, with its address and
  one Komga account's API key, or email and password. Everyone granted the
  Chek library reads what that account sees, optionally narrowed to some of
  its Komga libraries. The account needs Komga's page streaming and file
  download roles. The settings are checked before the library is added and
  stored in the database, so use an account made for Chek. They are never
  returned by the API.
- A sync, which is how a source library scans, lists Komga's series and the
  books Komga has finished analyzing, and records each book with Komga's
  metadata: its title, number, summary, release date and authors, and its
  series' publisher, language and reading direction. Comics also get their
  page list, and every book gets a cover made from Komga's thumbnail. A book
  is read again only when it, its file or its series changes in Komga.
  Books gone from Komga are marked unavailable, like missing files.
- Source libraries sync at startup, on request, and every
  `CHEK_SOURCE_SYNC_MINUTES` (60 by default; 0 turns the timer off), since
  Komga can't tell Chek when something changes.
- Pages and files are fetched from Komga on each request and passed
  through, so Komga keeps the only copy. Pages are the original images.
  Komga sends a whole file even when asked for a range, so readers that open
  ZIPs with range requests download the whole file from these libraries.
- Progress, bookmarks and edits are kept in Chek against the publication,
  as for files, and survive syncs.
- The admin who adds a Komga library has their progress in it written back
  to the Komga account, unless they send `writeProgress: false`, so Komga's
  own apps resume where Chek left off. Only one Chek user is written back,
  because every reader of the library shares that one Komga account. EPUB
  positions go to Komga as Readium locators, which Komga checks against the
  book; comics and PDFs go as a page number, and reaching the last page or a
  `totalProgression` of 1 marks the book read. Writes happen after the save
  answers, one at a time so Komga ends at the newest position, and a write
  Komga refuses is logged, not retried.
- A sync takes the account's place the other way, for that same user, in books
  they have never opened or marked in Chek, so books begun or finished in Komga
  before the library was added aren't unread. Such a place names Komga as its
  device and keeps the time it was read there. It follows Komga until the user
  reads or marks the book in Chek. From then on Chek's place stands: choosing
  between two places is the reader's, and a sync has nobody to ask.
- Komga's books are matched to publications by Komga's book id, so a book
  moved to another series in Komga keeps its publication.

## Kavita libraries

- An admin can add a Kavita server as a source library the same way, with
  its address and the API key of one Kavita account, copied from that
  account's settings page in Kavita. Everyone granted the Chek library reads
  what that account sees, optionally narrowed to some of its Kavita
  libraries. The account needs Kavita's download role for files. The key is
  exchanged for a session token, which the server keeps in memory and
  exchanges again when Kavita stops accepting it, so the key only goes to
  the address the admin gave.
- A sync lists Kavita's series, then each series' volumes and chapters, and
  records one publication per chapter: a file that is a whole volume is
  called "Volume 1", a loose chapter "Chapter 12", and a special by its
  name, unless the file's own metadata gives a title. In a series with both,
  volumes come first, each with its chapters, then the loose chapters, then
  the specials, which is the order Kavita reads them in. A chapter carries its
  summary, release date, language and credits, falling back to the series'
  metadata, and its series' publisher. Every chapter gets a cover made from
  Kavita's cover image. A chapter is read again only when it, its files or
  its series' name change in Kavita, and chapters gone from Kavita are
  marked unavailable.
- Kavita doesn't list a comic's page names, so pages are numbered and each
  page's media type is whatever Kavita sends it with. A folder of images is
  served page by page like a comic, and its file is the ZIP Kavita makes.
- Progress written back to Kavita is the page the reader is on, and
  reaching the last page or a `totalProgression` of 1 marks the chapter
  read, as Kavita's own reader does. Kavita keeps a book's place as a point
  in its own layout, which a Readium locator can't name, so a book is
  written back, or taken from Kavita, only when it's finished. Everything else
  works as for Komga:
  one Chek user is written back, after the save answers, one write at a
  time.

## Accounts

- Two roles: admins manage libraries and users and see every library;
  readers see only the libraries an admin granted them. Libraries and
  publications outside a reader's grants answer as not found.
- The first admin is created with a one-time setup token that the server logs
  when it has no accounts, so only someone with access to the log can claim it.
  The log has it in a link to the admin panel too, after the `#`, which a
  browser never sends, so it can't end up in a proxy's log.
  Deployments that can't read the log set their own in `CHEK_SETUP_TOKEN`,
  which must be at least 32 characters and isn't logged.
- Sign-in returns a random 256-bit session token, sent as a bearer token. The
  database stores only its BLAKE3 hash. Sessions last 90 days after their
  last use.
- Passwords are hashed with Argon2id. Sign-in checks a dummy hash for unknown
  names so timing doesn't reveal which names exist. Changing a password signs
  out the user's other sessions.
- The server keeps at least one admin; demoting or deleting the last one fails.
- `chek reset-password <name>`, run where the server runs, prints a new random
  password for an account and signs it out everywhere, for an admin who lost
  theirs. It writes to the database directly, so it needs no sign-in, and the
  running server needs no restart. Whoever can run it could already read and
  change the database.
- `chek backup` writes a copy of the database to standard output while the
  server runs, through SQLite's backup API, since copying the file alone
  misses what is still in its log.
- People can list their signed-in devices and sign any one out. Sessions have
  a plain id for this, so the token hash never leaves the server.
- `CHEK_DEMO_USERS` names shared demo accounts, whose password is public,
  such as the `demo` reader on demo.chek.page. Changing their password,
  sessions, sign-in providers, extensions, repositories or annotations
  answers `403 demo_account`, so a visitor can't lock the others out or
  change what they see. Their reading positions are answered as saved but
  not kept, and they see only their own session, so visitors never see each
  other's places or devices.
- After 10 wrong passwords from one address within 15 minutes, password
  checks from it answer `429 too_many_attempts` until the oldest failure is
  15 minutes old. Limits are per address, not per account, so a stranger
  can't lock someone out. Session tokens and already accepted Basic
  credentials aren't affected. Behind a reverse proxy, list its address or
  CIDR range in `CHEK_TRUSTED_PROXIES` so the client's address is read from
  `X-Forwarded-For`; otherwise every client shares the proxy's address.
  Behind Cloudflare, set `CHEK_CLIENT_IP_HEADER=CF-Connecting-IP` as well,
  since a tunnel or proxy in between may replace `X-Forwarded-For`. The
  header is read only from trusted proxies, and only helps if every request
  reaches those proxies through Cloudflare; a proxy reachable directly lets
  clients send their own value.
- Requests can also send HTTP Basic credentials, because OPDS reader apps
  can't hold session tokens. A passing check is remembered in memory, keyed
  by the password and the stored hash, so later requests skip Argon2; a
  password change changes the hash and forgets it. OPDS routes answer 401
  with both a Basic challenge and an Authentication for OPDS document, so
  apps prompt for a name and password; KOReader follows the first and
  Thorium needs the second.

## Sign-in providers

- People can sign in through OpenID Connect providers, such as Authentik,
  Authelia, Keycloak, Pocket ID or Google, as well as with a password. Each
  provider is set up with environment variables:
  - `CHEK_PUBLIC_URL`, the address people reach the server at. Register
    `<CHEK_PUBLIC_URL>/api/v1/auth/callback` as the redirect URI with each
    provider; the server logs it at startup.
  - `CHEK_OIDC_PROVIDERS`, comma-separated ids such as `authentik,google`.
  - Per provider, with the id upper-cased and `-` as `_`:
    `CHEK_OIDC_<ID>_ISSUER` (https, except on loopback for testing),
    `_CLIENT_ID`, `_CLIENT_SECRET` (left out for a public client), `_NAME`
    (button label), `_SCOPES` (default `openid profile email`),
    `_CREATE_USERS` (default `false`), `_ADMIN_GROUPS` (comma-separated) and
    `_GROUPS_CLAIM` (default `groups`).
- An app asks for the provider's page with a PKCE challenge of its own and a
  redirect URI, opens the page in a browser, and gets a one-time code at its
  redirect URI. It trades the code and its verifier for a session token. The
  token never appears in a URL, and a code caught by another app is useless
  without the verifier. Redirect URIs must start with the public URL or a
  prefix in `CHEK_OIDC_REDIRECTS` (`chek://` by default), so a sign-in link
  can't deliver someone's code to a stranger's site. Plain `http` addresses
  on `127.0.0.1` or `[::1]` are allowed at any port, for command-line apps
  such as `mcp/` (RFC 8252); a code sent there stays on the person's own
  machine. `localhost` isn't, since it can resolve elsewhere.
- Chek trades the provider's code with its client secret and PKCE, and checks
  the ID token's issuer, audience, expiry and nonce. The signature isn't
  checked: the token comes straight from the provider over TLS, which OpenID
  Connect Core 1.0 section 3.1.3.7 allows instead. Claims missing from the ID
  token are read from userinfo, since Authelia puts them only there.
- People are matched by the provider's subject id, never by email or name.
  Someone unknown gets a new account only with `_CREATE_USERS=true`, named
  from `preferred_username`, `name` or `email`, with a number added if taken.
  It's an admin if they're in one of `_ADMIN_GROUPS` and a reader otherwise;
  roles aren't changed on later sign-ins. Readers start with no libraries.
- Otherwise people link a provider from their account. The link is made when
  the app trades the code, not when the provider sends them back, so a
  stranger can't link a victim's provider account to their own Chek account
  by sending them a sign-in link.
- Accounts made by a provider have no password, so OPDS apps, which sign in
  with Basic auth, need one set first. Setting the first password doesn't
  ask for a current one. A provider can't be unlinked while it's the only way
  to sign in.
- Sign-ins in progress live in memory for 10 minutes, and codes for 5, so a
  restart cancels them. Provider discovery is fetched on first use, so a
  provider that's down doesn't stop the server.

## The web app

- The Chek web app, served from its own origin (app.chek.page), uses each
  person's server from the browser. `CHEK_WEB_ORIGINS` lists the origins
  allowed to (`https://app.chek.page` by default), and only those get CORS
  headers. Requests carry a bearer token and never cookies, so another site
  can't act for someone by sending them a link. They may carry `Range`, which
  the app uses to open a book while the rest of its file downloads.
- An app opens the web app signed in: it asks `POST /api/v1/me/web-link` for
  a code, puts it in the link, and the web app trades it at
  `POST /api/v1/auth/web-link` for a session of its own. Codes work once for
  a minute and live in memory, so the session token never appears in a URL
  and people who sign in with a provider don't need a password.
- `/api/v1/me` says `demo: true` for a demo account, so the web app shows
  its settings without offering changes.
- A page served over https can't call a server on plain http, so the web
  app reaches only servers with https addresses.

## The web app and admin panel

- The server serves the whole Chek web app at its root: reading at `/`,
  and the admin panel at `/admin`, where admins run the setup wizard and
  manage libraries and their scans, people and their library access,
  extension repositories and settings. It's built with
  `bun run build:server` in readchek/app's `web/` and copied into the
  image, which sets `CHEK_WEB_DIR` (`CHEK_ADMIN_DIR` is its old name). The
  same app runs at app.chek.page for servers with https addresses.
- Serving it from the server matters because a page on https can't call a
  server on plain http, which is how most home servers start out. The
  bundled app calls its own origin, so it needs no CORS. Its content
  security policy allows scripts only from the server and connections to
  https servers the reader also signs in to.
- Any address that isn't a file gets the app's page, so its screens work
  when opened directly. Addresses under `/api`, `/opds` and `/assets` never
  do: a missing endpoint or built file answers 404.
- The book reader shows each part of a book in a sandboxed frame from
  `/reader-frame/`, which gets its own policy: no network, only the
  reader's scripts, and only the app may frame it. The
  policy also names the server's address, because `'self'` matches nothing
  in a sandboxed frame in some versions of Safari: over http before 26.5,
  and at all in 26.5 on iPhone. The address is `CHEK_PUBLIC_URL`, and the
  request's `Host` when that's a plain host and port, as https when a proxy
  says so with `X-Forwarded-Proto` and as both http and https otherwise.
- `GET /api/v1/server` answers before sign-in with the version and whether
  setup is still needed, so the panel knows to ask for the setup token.
- `GET /api/v1/server/folders` lists an admin's choice of folder on the
  server, so a library's path is picked rather than typed. It follows links
  and leaves out hidden folders and those past the first thousand.
- Deleting a library deletes its series, publications, progress, edits and
  grants, and leaves its files or source alone. A library being scanned
  can't be deleted, since the scan would go on writing to it.

## MCP

- `/mcp` serves the API to assistants such as Claude and Codex over
  Streamable HTTP. It's stateless and serves both eras of the protocol:
  2026-07-28, with the version in each request's `_meta`, and 2025-11-25
  and older after `initialize`. No session id is issued, so it needs no
  memory between requests.
- It offers five tools instead of one per operation: `getOverview`,
  `findOperations`, `describeOperation`, `callOperation` and `exportChapter`.
  A tool list of 80 schemas costs a client about 17,000 tokens of context on
  every turn; five cost about 1,000. `getOverview` answers what a session
  otherwise opens with five calls for: who is signed in, the libraries,
  what's being read and the installed extensions. Operations are read from `openapi.yaml`, built
  into the binary, so the tools can't drift from the routes.
- `callOperation` sends the request through the API's own router with the
  caller's token, so permissions, library grants and the demo's rules apply
  unchanged. Files and large images come back as a link under
  `/mcp/downloads` that works for an hour, since clients refuse large tool
  results. Downloads are held in memory, 1 GiB at most, oldest dropped first.
- Arguments are checked before the API is called: an unknown name, a body
  field beside `body`, a missing required argument or an id of `.` or `..`
  fails with every problem in one message. A failed call carries
  `structuredContent.error` with the API's own `code`, the `status`, the
  `operationId` and a `hint` naming what to try next, so an assistant can
  recover without a person.
- `prompts/list` offers ready-made requests from
  `crates/chek-server/src/mcp/prompts.json`, which the `@readchek/mcp` package reads too, so the two
  offer the same ones.
- `exportChapter` fetches a chapter's pages four at a time and packs them as
  a CBZ, or as a PDF written by hand in `chek-formats`, with JPEG pages
  embedded unchanged and other formats converted to JPEG through libvips.
- Sign-in follows the MCP authorization spec, with the server as its own
  OAuth 2.1 authorization server: `/mcp`'s 401 names the protected resource
  metadata (RFC 9728), which names the authorization server metadata (RFC
  8414). Clients identify themselves with a Client ID Metadata Document, as
  Codex does, or register (RFC 7591). Registration is stateless: the client
  id holds the client's name and redirect addresses, so a restart doesn't
  forget clients, and it trusts no more than open registration would.
- The person signs in on `/oauth/authorize` with a password, checked by the
  same rate limiter as the API, or through a sign-in provider, with this
  server acting as the app. The access token is an ordinary session token
  labelled "<client> (MCP)", so it shows among the person's devices and can
  be ended there. Sessions last 90 days from last use, so there are no
  refresh tokens. PKCE S256 is required, codes work once for a minute, and
  answers carry `iss` (RFC 9207).
- Addresses in metadata and download links use `CHEK_PUBLIC_URL`, or else
  the request's `Host` and `X-Forwarded-Proto`. Set `CHEK_PUBLIC_URL` behind
  a proxy that rewrites them.
- Fetching a client's metadata document makes the server request an https
  URL the client chose. Bodies are capped at 5 KiB, fetches time out after
  10 seconds, and documents are kept for an hour.

## OPDS

- `/opds` and `/opds/v2` redirect to the catalog, since other servers answer
  there.
- `/opds/v2/catalog` lists "Continue reading", "Recently added" and the
  libraries the user may open. Each library is a navigation feed of its
  series, led by "All publications" and "Recently added" links, and each
  series is a feed of its publications in reading order, 50 per page.
  Publications link back to their series feed. The catalog and each library
  carry a templated `search` link. Files and covers are served
  under `/opds/v2` too, so apps send the credentials they used for the catalog.
- Publication metadata follows the Readium Web Publication model, so roles
  such as penciler or translator keep their own keys.

## Metadata

- Scans read metadata from the file itself: the EPUB package document
  (EPUB 2 and 3, including calibre's series index) and `ComicInfo.xml` in
  comic archives. PDFs give the title, authors and subject from their document
  information, read through poppler; a title that's only a
  source file's name, such as `Microsoft Word - draft.docx`, is ignored.
  MOBI and AZW3 give their EXTH title, authors, publisher, description,
  language and date, reading only the header record. FB2 gives its
  `<title-info>`, including authors, translators, the series from
  `<sequence>`, and the publisher from `<publish-info>`; legacy encodings
  such as Windows-1251 are decoded by the XML declaration. Plain text reads a
  Project Gutenberg header (`Title:`, `Author:`, `Language:`), and Markdown
  reads YAML front matter (`title`, `author`, `series`, `date`, `language`,
  `description`) or else its first `#` heading. A file without metadata
  keeps its file name as its title.
- Lists go series by series, in title order. Within a series, publications
  with a number in their metadata come first in number order, then the rest
  by title. Numbers inside titles and file names compare by value, so
  `Episode 2` comes before `Episode 10` without any metadata.
- A file whose metadata names a series (ComicInfo `Series`, an EPUB 3
  series collection, calibre's `calibre:series`, an FB2 `<sequence>` or
  Markdown front matter's `series`) joins every file with that
  series name in the library, matched ignoring case, wherever the files sit.
  Other files are grouped by the folder they're in. Retagging a file moves
  it to another series, which changes its series id; reading progress is
  kept per publication, so it isn't lost. Series left empty are removed at
  the end of a scan.
- The API lists a library's series in title order with a publication count
  and the publication whose cover stands for the series, and lists each
  series' publications on their own.
- Series can also be listed by what was added last or what the user read
  last, then the rest by title. The first walks publications from the
  newest and stops when a page is full; the second goes through what the
  user has read. Neither needs an index of its own. Their cursor carries
  what placed the last series, so a book added or read between two pages
  doesn't move where the next one starts.
- To jump to a letter, a client asks which letters the titles start with and
  lists the series from one of them. Titles sort by their lowercase letters,
  so accented ones follow Z.

## Search

- Search uses an SQLite FTS5 index over each publication's title, series
  name, contributors and publisher. Scans rewrite a publication's entry
  whenever they record its file, and the migration that adds the index fills
  it from what's already stored.
- Every word of a query must match, ignoring case and accents, and each word
  also matches the start of a longer word so results can follow typing.
  Words are quoted before reaching FTS5, so its query syntax is never
  interpreted. Title matches rank above series, contributor and publisher
  matches, and equal matches stay in reading order.
- Results are paged by position, because relevance has no stable key to page
  by. Only libraries the user can read are searched.
- The tokenizer splits on spaces and punctuation, so a run of Chinese or
  Japanese text without spaces is one word and matches only from its start.
- Metadata that can't be parsed is ignored rather than failing the file,
  since pages and the file are still readable. Text fields are cut at 1,000
  characters and summaries at 20,000.
- Changing what a scan reads forces a rescan of every file through a
  migration that clears the stored file stamps.
- Admins can edit a publication's title, number, description, publisher,
  language, publication date, reading direction and contributors. Edits are
  stored apart from what the file says and written over it each time the
  file is read, so rescans keep them, and the API lists which fields were
  edited. Undoing edits drops them all and reads the file again. Files are
  never rewritten.
- Admins can rename a series the same way. Scans and syncs derive a series'
  title from its folder, the files' metadata or the source on every pass,
  and the edit is written over it afterwards; undoing it brings the scanned
  title back at once. The series' publications are reindexed for search
  under the new title.

## Reading progress

- Each user has one position per publication, stored as a Readium Locator
  so readers built on Readium can use it as is. The server checks the fields
  it relies on and keeps the rest as sent, up to 16 KiB.
- Every save names the revision it builds on. If another device saved in
  between, the save is refused with `409 progress_conflict` and that
  device's position, and the app asks the reader which one to keep. The
  server never picks the position furthest along, because going back to
  reread is as deliberate as moving forward.
- A position records the device name of the session that saved it, so the
  app can say where the other position came from.
- A save can be sent again when its answer was lost. A save of the position
  already stored keeps its revision and device and is answered with it, so
  opening a book without reading on puts no other device in conflict. A stale save of
  any other position is refused, even from the device that made the stored
  save, so an old save that arrives late never moves the position back.
- Order comes from revisions alone. A save can't carry a time, so a device
  whose clock is wrong can't make its position look newer.
- A file that is moved or renamed inside its library keeps its publication,
  and with it everyone's position, when the scan finds the same bytes at a
  new path and the old path gone. A copy whose original is still there is a
  new publication. A file replaced at the same path keeps its publication
  too, so a position past the new end is the app's to bring back in range.
- Continue reading lists publications with a saved position that hasn't
  reached the end (a `totalProgression` below 1, or none), most recently
  saved first. Recently added lists publications by id, newest first, since
  ids grow as scans find new files; a file changed in place keeps its place.
  Both leave out unavailable publications and libraries the user can't read.
- A reader can mark a publication, or a whole series, as finished or unread
  without opening it. Finished keeps the saved position and sets its
  `totalProgression` to 1; one never opened gets a position at its end.
  Unread clears the position but keeps the row, with `null` for a locator,
  so its revision goes on counting and a device's older save is still a
  conflict. Either replaces whatever any device saved, since the reader just
  said so, and is written back to Komga and Kavita like a position.
- A series' publications are listed with the reader's position in each, so
  an app can mark finished ones and offer the next with one request.

## Bookmarks and highlights

- Each user keeps their own bookmarks and highlights per publication, each a
  Readium Locator with an optional color and note. A highlight's locator
  carries the highlighted text in `text.highlight`.
- Changes are last save wins, since two devices editing the same note at
  once is rare and neither position nor text is at stake. Clients fetch the
  whole list for a publication, so deletions on one device show on the next
  fetch elsewhere.
- A publication holds up to 5,000 annotations per user and a note up to
  10,000 characters, so one response always carries the whole list.

## Extension host

- An extension is a WebAssembly component built against the `source` world
  in [`wit/source.wit`](../crates/chek-sources/wit/source.wit). It exports a
  manifest, search, series, chapters, pages and an image transform hook. Series and
  chapter ids are the source's own, stored as remote ids; pages and covers
  come back as URLs with headers, which the server fetches itself. A series
  also says whether it's still going, the year it started, its genres and
  its content rating, where the source knows, which the API passes on as
  it is. Search is given the content ratings the user sees. A chapter
  says, where the source knows, the language it's written in, the group
  that released it and whether that's the publisher. Its `version` is only
  a content revision, so a group's name never goes there.
- The contract's version is in the package name, `chek:source@0.6.0`. A
  component built against another version doesn't link, so every change to
  a record or call bumps it, and every source is rebuilt and republished.
  New abilities that older sources can do without come as optional exports
  alongside `source` instead, so existing components keep working.
- `CONTRACTS` in `chek-sources` maps each contract version to the first
  release that runs it, and `chek ext index` writes that release as each
  build's `minServer`. A server skips builds whose `minServer` is newer
  than itself and takes the newest one it runs from the entry and its
  `previous` builds, so a breaking contract change doesn't strand servers
  that haven't updated yet. Bumping the contract means adding a row there,
  naming the release the change ships in.
- Sources of books and other files export `chapter-content` too. Its
  `formats` lists what the source's chapters come in, `images`, `epub` or
  `pdf`, and is read without network when the component loads, like the
  manifest; a source without the export reads `images`. Its `read` returns
  a chapter as pages, or as one file: a URL with headers, a format, an id
  that changes when the file does, and optionally its size and a file
  name. It may add the license, attribution and source page of an openly
  licensed publication; links in them must be HTTPS. The host refuses
  content in a format the source didn't list.
- Sources whose site shows readers' comments may export `chapter-comments`
  too, read-only. Its `orders` lists how comments can be sorted, read
  without network like `formats`, and is empty for a source that gives only
  a count and a link. `summary`, `list` and `replies` return a count, pages
  of top-level comments and pages of replies, one level deep. Comment text
  is runs of styled plain text, never HTML, so no client parses a site's
  markup. The host trims comments past its limits and drops links that
  aren't HTTPS. Comment calls queue behind the reader's page calls.
- The host downloads a file itself, held to the manifest's sites like an
  image, up to 128 MiB within five minutes, and checks it starts as the
  format does (`PK` for EPUB's ZIP, `%PDF-` for PDF) before sending it with
  that format's media type, so a site's error page never reaches a reader
  as a book. Files aren't kept on the server; clients keep their download
  and revalidate it by `ETag`.
- Each call runs in a fresh instance, so nothing in memory carries over
  between calls. WASI is linked with nothing in it: no files, environment,
  sockets or name lookups. The only ways out are the host's imports: `http`,
  `cache`, `cookies`, `browser`, `browser-session` and `images`.
- `cache` keeps values an extension sets, and a GET can ask for its 2xx
  response to be kept for a number of seconds and reused for the same URL
  and headers. Cached responses don't count toward a call's requests. Values
  and responses are capped at 4 MiB each and 30 days, and an extension's
  entries at 128 MiB together, past which the oldest are dropped.
- Every extension has a cookie jar that requests and image fetches send and
  fill, as a browser would, so a login or a challenge clearance carries over
  between calls. `cookies` reads and sets it directly, held to the
  extension's sites. A jar keeps up to 1,000 cookies, session cookies
  included.
- Requests ask for compressed responses and use HTTP/2 where the site
  offers it, so a chapter's pages share one connection.
- Caches and cookie jars are kept per user, extension id and sites in
  `extensions/state.db` in the data folder, so they survive restarts and
  updates. Existing shared state is not imported into a user's namespace. A
  component that reuses another's id with different sites starts empty, and
  an update that changes the sites does too. None is available while the
  manifest is read.
- `CHEK_OUTBOUND_PROXY_URL`, with optional `CHEK_OUTBOUND_PROXY_USERNAME` and
  `CHEK_OUTBOUND_PROXY_PASSWORD`, routes source HTTP, images and browser traffic
  through one admin-configured HTTP CONNECT proxy. Credentials must be provided
  together. Native browser tunnels still validate and pin public destination IPs.
  A failed proxy never falls back to direct access. Solver requests receive the
  same proxy configuration, but the solver API and other server integrations
  connect directly. See the [normal deployment guide](../deploy/server/README.md).
- For challenge solving, an admin points `CHEK_BROWSER_SOLVER_URL` at a
  FlareSolverr-compatible service, such as `http://flaresolverr:8191/v1`,
  and extensions whose manifest lists the `browser` capability may use it.
  When one of their requests or image fetches meets a challenge (a 403, 429
  or 503 with `cf-mitigated: challenge`, or Cloudflare's challenge page),
  the host has the solver load the URL, keeps the cookies it earned for that
  site and its user agent, and retries once. Later requests send both, so
  they pass without the solver until the clearance expires. A burst of
  challenged requests waits on one solve. Without a solver, or if solving
  fails, the challenge comes back as the site sent it.
- The `browser` interface loads a page in the solver directly and returns
  the rendered HTML, for pages that only work with scripts running. It
  counts as a request. The solver's browser follows the page wherever it
  leads, so the solver is the admin's to trust, like the server itself.
- Interactive pages use a separate `browser-session` capability. With
  `CHEK_BROWSER_EXECUTABLE` set to an absolute Chromium/headless-shell path
  (the browser image supplies CloakBrowser's patched Chromium), Chek starts a
  Rust CDP worker for one export call. Its stealth fingerprint is what lets
  sources pass a site's Turnstile check without a person. It provides async script
  evaluation, click and scroll, with no Playwright or JavaScript runtime on
  the host. Browser HTTP requests are intercepted and relayed through the
  host's HTTPS/site checks, including frames and redirects; a non-forwarding
  proxy blocks direct networking. Cookies merge into the extension's shared
  jar after successful operations. This path does not invoke the solver.
  Sessions allow 128 operations, 30 seconds each and 120 seconds total; script
  input is capped at 64 KiB and JSON results at 1 MiB. Four browser/image
  workers may run together. A supervisor kills the process group and removes
  its temporary directory on close, failure or expiry. Chromium's memory is
  outside the WASM cap; process separation is not an OS security sandbox.
  Navigation during script evaluation returns an error without discarding the
  session. Extensions decide whether their script is safe to retry; the host
  never replays it automatically.
- `CHEK_BROWSER_NATIVE=true` opts browser-session calls into Chromium's native
  HTTP transport through the restricted CONNECT proxy described below. It defaults
  to false. Native sessions retain the 120-second call limit.
- `CHEK_BROWSER_ARGS` is an admin-supplied JSON array of Chromium launch arguments.
  It defaults to `["--headless=new"]`; use `[]` for a visible browser on a host
  with a display. These arguments also apply to verification browsers.
  Extensions cannot supply launch arguments. The host still adds its proxy,
  profile and network restriction arguments, and disables background timer and
  renderer throttling so a covered window can finish within the worker deadline.
- The `/verify` prototype lets a signed-in user open a verification browser
  for an installed source. Frames and clicks require that user's authentication;
  clients cannot send scripts or raw CDP commands. Subsequent extension calls
  reuse the browser until it closes or its ten-minute lifetime expires. Cookies
  persist, but browser processes and DOM state do not survive a server restart.
  Opening this mode is explicit: Chromium makes its own TLS connections through
  a loopback CONNECT proxy limited to declared hosts on port 443. The proxy
  resolves and pins public addresses, rejects private/local targets, limits
  active tunnels to 32 and traffic to 128 MiB per session. The browser still
  blocks direct DNS, QUIC and non-proxied WebRTC. Native requests run without
  CDP interception or paused child frames. This mode differs from the default HTTP
  relay: request counts are not inspected, response sizes are bounded by the
  session traffic budget, and the proxy cannot inspect encrypted traffic.
  The four-worker cap still applies.
  The worker continues processing native browser events between user inputs;
  loading does not depend on preview polling. Live preview is opt-in and requests
  one frame at a time, targeting a 250 ms interval. Each image is decoded before
  it replaces the canvas contents. Browser targets are capped at 24
  concurrently; closed frames and workers leave that count.
  Extension calls and user input are serialized. Verification is confirmed by
  retrying the source operation, never by a click or cookie alone.
- An image may carry source-defined transform parameters. With the
  `image-transform` capability, the host invokes `transform-image` after
  fetching and caches the result by extension scope, version, component
  digest, URL, headers and parameters. The hook has no network or mutable
  state access and must depend only on its inputs and code. Input/output
  bodies are capped at 8 MiB. `images.rearrange` moves tiles using libvips and
  saves in the input's format, JPEG and WebP at quality 90 and PNG lossless,
  in
  a supervised ten-second worker: at most 256 tiles, 8 million pixels, four
  8-bit channels and one operation per hook. See the
  [extension guide](../extensions/README.md) for setup, limits and the required
  rebuild for contract 0.6.
- The manifest names up to 64 hosts the extension may reach, exactly or as
  `*.example.org` for any subdomain. Requests, redirects and image fetches
  go over HTTPS to those hosts only. IP addresses and local names such as
  `localhost` are refused as sites, and the host resolves each name itself
  and refuses one that resolves to a private, loopback, link-local or
  otherwise reserved address, so a declared site can't be pointed at the
  server's own network. The native browser tunnel checks the same way. The
  manifest itself is read with no network.
- A call may use 64 MiB of memory, about 5 billion instructions (half a
  second of a tight loop) and 100 requests. Response bodies are capped at
  16 MiB and images at 32 MiB, and each request times out after 30 seconds.
  Going over a limit fails that call, not the server.

## Extension repositories

- A repository is an `index.json` served over HTTPS that lists its
  extensions: id, name, version, the component file relative to the index,
  its SHA-256 digest, sites, languages and capabilities. Indexes are capped at 1 MiB and
  1,000 extensions.
- Repositories without an owner are the admin's allow list, which everyone
  sees. It starts with the official public catalog,
  `https://extensions.chek.page/index.json`, which an admin can remove. The
  server reads it when it first starts, so a new server has sites to add
  straight away.
- The `allowAnyRepository` setting, off by default, lets other users add
  repositories of their own, which only they see. Turning it off again keeps
  those repositories but marks them unusable, so nothing is installed or run
  from them.
- The server fetches an index when the repository is added, and refuses one
  it can't read. It fetches every index again every six hours, so new
  versions show up as updates. A refresh that fails records why and keeps
  the last good index.
- A private repository that answers `401` names its scheme in
  `WWW-Authenticate`, and adding it without credentials fails with
  `repository_needs_token`, `repository_needs_password` or
  `repository_needs_credentials`, so clients ask for the right ones.
- A repository can be named by its index, by the folder holding
  `index.json` (`chek.page/extensions`), or as `github:owner/repo[@ref][/path]`,
  which reads the repository's raw files. It's stored as its index's URL.
- Private repositories take credentials: a bearer token, a username and
  password, or any header. They're stored in the database like a Komga
  library's settings and never returned. They're sent only to the index's
  origin, so components hosted elsewhere are fetched without them, and a
  signed request isn't followed to another origin. A private GitHub
  repository with a fine-grained, read-only token is the simplest host.
  [Extension repositories](extension-repositories.md) is the format, how a
  private repository asks for credentials, and how to host one.

## Installing extensions

- An admin can provision a reader, including a shared demo account, with
  `PUT /api/v1/users/{userId}/extensions/{extensionId}` and a `repositoryId`.
  This accepts only server-wide repositories and applies the same component
  validation as a self-install. Demo readers still cannot change their installs.

- Each user installs extensions for themselves from the repositories they
  can use. Installing downloads the component the index lists, at most
  32 MiB, checks its SHA-256 digest, and checks that its manifest has the
  index's id, version, sites and capabilities, and that it reads the
  index's formats, so a repository can't show one set and ship another.
  The API lists each extension's formats, from the index before install
  and from the component after, so clients know which readers it needs.
- Components are stored in the data folder as `extensions/<sha256>.wasm`,
  shared by everyone on the same version, and deleted when no install uses
  them. Each component is compiled once and shared by every user of it, and
  the machine code is kept in `extensions/compiled` so a restart loads it
  without compiling again.
- Installing again updates to the newest version the index lists that
  this server runs; the API reports when that differs from the installed
  one, and lists a newer version that needs a newer server as
  `blockedUpdate`. Installing an extension none of whose builds runs here
  fails with `extension_needs_newer_server`, naming the release to update
  to. Removing a repository removes every install from it.

- A component whose file is missing or damaged, such as after restoring a
  backup of only the database, is fetched again from the repository it was
  installed from: at start, with each refresh of the repositories, and when
  the extension or a library on it is used. The server reads the index again
  and takes only the build with the installed digest, through the checks of
  a normal install, so the install, its settings and its libraries stay as
  they were. It never moves to another version on its own, since that one
  may reach other sites. While the file can't be fetched, the API lists the
  extension with `fileMissing` and using it fails with `extension_missing`,
  saying why, with one try at most every 30 seconds. Installing the
  extension again puts it back at the version the index lists now.

## Browsing sources

- The API can search a source through an extension the user installed, and
  read a series, its chapters and a chapter's pages. Each call runs the
  extension on a blocking thread.
- Covers and pages come back as links to `/api/v1/me/extensions/{id}/image`,
  which carry the image request the extension made. The server fetches the
  image, held to the extension's sites, and sends its bytes unchanged with
  `nosniff`, so the app never contacts a source's sites itself.
- `/api/v1/me/extensions/{id}/content` says how to read a chapter: its
  `format`, and either its pages or a link to `/api/v1/me/extensions/{id}/file`
  for an EPUB or PDF, with any rights the source gave. Clients pick a reader
  from `format`, never from a URL. The file route downloads the file
  through the host as above and answers a matching `If-None-Match` with 304
  without downloading. Sources without `chapter-content` answer pages, so
  clients can use this route for every source.
- Covers and pages fetched through extensions, for browsing and for
  extension libraries alike, are kept on disk in `extensions/images` and
  served from there the next time anyone asks for the same image from the
  same extension. An image fetched without the user's cookies is shared by
  every user; one that carried them is kept for that user alone. Cached
  responses follow the same rule, shared only within one component build.
  When a reader lists a chapter's pages or reads one, the server fetches the
  pages after it three at a time into the cache, until a newer read-ahead
  starts, and a page asked for while it's being fetched waits for that
  fetch. `CHEK_EXTENSION_IMAGE_CACHE_MB` caps the folder, 2048 by
  default; past it, the least recently read images are deleted, and an
  image larger than a tenth of the cap isn't kept. 0 turns the cache off and
  empties the folder at startup.
- Each user chooses the content ratings they see, on MangaDex's scale of
  safe, suggestive, erotica and pornographic, through
  `/api/v1/me/content-ratings`. One choice covers every source: it's passed
  to the extension's search, and the server drops results the extension
  rates outside it, so a source that ignores it still can't show them.
  Unrated results are kept. Until a user chooses, and always on a demo
  account, they see safe and suggestive. Only search filters; a series
  opened by id is answered with its rating whatever the choice.
- The iOS app only narrows the choice. Erotica and pornographic are turned
  on in the Chek web app at app.chek.page, after the person confirms they're
  an adult, as App Review Guideline 1.2 asks of NSFW content from a web
  service. See [The web app](#the-web-app).
- An admin turns readers' comments on with `extensionComments` in
  `/api/v1/settings`, off by default. Even then, only extensions from
  server-wide repositories give them, so a user's own repository can't add
  them, and the public catalog doesn't ship any. The extension list shows
  `comments`, the orders a source gives, only where they're available, and
  `/api/v1/me/extensions/{id}/comments`, its `summary` and its `replies`
  answer `comments_unavailable` elsewhere. Answers are kept in memory for
  ten minutes, thirty for a count, per user and component build, and never
  stored. Avatars and pictures are links to the image route.
- Browsing stores nothing; following a series into an extension library
  does.
- Reader page-list calls take priority over queued catalog work. A source
  runs up to four calls at once, or one at a time while a verification browser
  is open (at most its ten minutes, even if nobody closes it), to protect the
  cookies that browser earns; an active call is not
  interrupted. After three reader calls, waiting catalog work gets a turn.
  Only one call per source and user has a `browser-session` browser open at
  a time; another that needs one waits for it to close, so a site check that
  blocks several calls at once is passed by one browser.
  Debug logs report queue time, browser startup and browser operation durations.

## Extension libraries

- An admin makes an extension library, a kind of source library like
  Komga's, from an extension they installed. It runs on that admin's
  install, so readers granted the library read it without installing
  anything. If the admin uninstalls the extension, or its repository stops
  being usable, the library's pages and syncs fail with `source_unavailable`
  until it's installed again.
- Unlike a Komga library, which lists everything its server holds, an
  extension library holds only the series an admin follows into it. Sources
  can hold far more than anyone reads, and every request goes through the
  extension's limits.
- Extensions run in the server, so the server syncs these libraries itself
  rather than through `chek-library`'s scan; they sync on the same schedule
  as Komga libraries.
- Following a series stores it with the source's id as its remote id, and
  each chapter as a publication with format `remote`, backed by remote
  content keyed by the chapter's id. Chapters sort like files: by number,
  then by title. The series' cover becomes every chapter's cover thumbnail.
- A source that reads only EPUBs, or only PDFs, records its chapters as
  `epub` or `pdf` publications instead, so clients open them like any book.
  Their file route downloads the file through the extension on every read;
  they have no pages. A source that mixes pages and files has its chapters
  recorded as `remote` for now, since telling them apart would mean opening
  every chapter at each sync.
- A sync follows each series again. Chapters the source no longer lists are
  marked unavailable, not deleted, so progress survives; a chapter whose
  version changed has its page list dropped. Edits survive syncs, as for
  Komga's books.
- Sources may additionally export chapter pagination without changing the
  required 0.6 contract. Each batch gets a fresh bounded instance; the host
  collects the complete list before updating the catalog. It rejects duplicate
  IDs, cursor cycles, changing totals and incomplete traversals. Complete
  traversals are capped at 20,000 chapters, 32 MiB of text and 256 batches,
  with a 30-minute budget checked between calls. Existing components need no
  rebuild to keep working.
- Browsing clients read `/api/v1/me/extensions/{id}/chapters` a page at a
  time, oldest or newest first, with an offset and limit and the series'
  total, so they can show the newest chapters at once and jump anywhere. An
  extension that exports chapter pages answers each page itself, one call to
  its site. For the rest, a source can only be read forwards, so the first
  page reads the whole list (through the batches above when the source has
  them) and the server keeps it in memory for ten minutes, for up to 64
  series per server, per user and extension; `refresh` reads it again. A page
  that starts after a given chapter is always found in the complete list,
  since a site's next page could hold more releases of that chapter.
- Sites list a chapter once per group that released it; Comix lists One
  Piece's chapter 1196 four times. Browsing answers one item per chapter
  number, with its releases and one picked: the user's preferred group for
  the series, stored on the server so it follows them across devices, then
  an official release, then the newest. Numbers are compared as decimals,
  so `012` meets `12` but `12.5` stays apart, and a release without a plain
  number stays a chapter of its own. A `language` filter keeps releases in
  that language and those whose language the source doesn't give.
- Offsets count releases, since that's what sources page by, and each page
  says where the next starts. From a complete list, a chapter's releases
  are gathered wherever they were listed. An extension that pages chapters
  itself must list a chapter's releases together; the server reads its
  pages until a chapter is complete, up to eight, and leaves a chapter that
  may go on past the last one read for the next page. Such pages can't
  count chapters without reading everything, so only a complete list gives
  a chapter count.
- Browsing answers carry `Cache-Control` so the app can reuse them: search
  and chapter pages for ten minutes, a series for an hour, a chapter's page
  list for ten minutes since page links expire, and images for a day.
- A chapter's page list is asked of the source the first time it's read
  and stored as the image requests the extension returned. Pages are
  fetched through the source on every read, with no cache on the server
  yet. Since sources often hand out page links that expire, a failed fetch
  asks for the page list again and retries once.

## Observability

- Every request is logged with its method, route, path, status, duration,
  client address and user agent, inside a span named after the route (such
  as `GET /opds/v2/libraries/{id}`) so traces group by endpoint.
- With `OTEL_EXPORTER_OTLP_ENDPOINT` set, logs and spans also go to an
  OpenTelemetry collector over OTLP/HTTP, configured by the standard `OTEL_*`
  variables. The exporter has no TLS, since the collector is expected on the
  same private network. Queued data is flushed on shutdown.

## Design rules from the spike

- Page requests read from the page index stored at scan time instead of
  reopening an archive's directory.
- Scans use fewer threads than the machine has cores; a scan on every core
  doubled page p99.
- Every listener sets `TCP_NODELAY`; without it pass-through p99 rose from
  about 50 ms to 84 ms.
