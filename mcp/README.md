# Chek MCP server

`@readchek/mcp` lets Claude, Codex and other MCP clients use your Chek server. They can search your libraries and sources, read and save reading progress, manage extensions, and save a whole chapter as a PDF or CBZ.

## Connect without installing anything

Chek servers newer than 0.5.4 serve MCP themselves at `/mcp`. Add the address, and your client opens a Chek page in your browser to sign in:

- Claude Code: `claude mcp add --transport http chek https://your-server/mcp`, then run `/mcp` to sign in.
- Codex: `codex mcp add chek --url https://your-server/mcp`, then `codex mcp login chek`.
- Claude on the web and desktop: add a custom connector with the address `https://your-server/mcp`.

The server needs to be reachable over https from wherever the client runs. Use this package instead for an older server, or to save exported chapters straight to your computer.

## Set it up

You need Node.js 20 or later.

1. Sign in to your Chek server:

	```sh
	npx -y @readchek/mcp login
	```

	Give your server's address. If the server has sign-in providers, such as Authentik or Google, choose one and finish signing in in your browser. Otherwise, give your name and password. The session is saved in `~/.config/chek/session.json`, which only you can read. It shows up in Chek as "chek-mcp on" your computer's name, and you can end it there.

2. Add Chek to your MCP clients:

	```sh
	npx -y @readchek/mcp install
	```

	This adds Chek to every client it finds: Claude Code, Claude Desktop and Codex. To pick clients, name them, such as `install claude codex`. Clients start the server with `npx` when they need it, so each start uses the latest release.

To sign out, run `npx -y @readchek/mcp logout`. To see who you are signed in as, run `whoami`.

### Set it up by hand

The server runs over stdio with the command `npx -y @readchek/mcp`.

- Claude Code: `claude mcp add --scope user chek -- npx -y @readchek/mcp`
- Codex: `codex mcp add chek -- npx -y @readchek/mcp`
- Claude Desktop and other clients: add this to `mcpServers` in the client's configuration.

	```json
	{
	  "mcpServers": {
	    "chek": { "command": "npx", "args": ["-y", "@readchek/mcp"] }
	  }
	}
	```

## Tools

The server offers four tools. It doesn't load all of the API's operations into the client's context up front.

| Tool | What it does |
| --- | --- |
| `findOperations` | Finds API operations that match a few words, such as "reading progress" |
| `describeOperation` | Gives an operation's description and the JSON Schema of its arguments |
| `callOperation` | Runs an operation on your server |
| `exportChapter` | Saves a chapter as one PDF or CBZ on your computer |

The operations come from [`openapi.yaml`](../openapi.yaml), so each release of this package matches the API at the time of its release. OPDS routes and the browser-only sign-in callback are left out.

`exportChapter` takes a `publicationId` for a book in a library, or an `extensionId` and a `chapterId` for a chapter from a source. PDF export converts WebP and AVIF pages to JPEG. CBZ keeps the original images. A chapter that is already a file, such as an EPUB, is saved unchanged.

## Settings

These environment variables are optional.

| Variable | Meaning |
| --- | --- |
| `CHEK_URL` with `CHEK_TOKEN`, or with `CHEK_NAME` and `CHEK_PASSWORD` | Credentials to use instead of the saved session, for scripts and CI |
| `CHEK_DOWNLOADS` | Where files are saved. The default is `~/Downloads`. |
| `CHEK_MCP_TOOLS=all` | Offer one tool per operation instead of the four tools above. This takes about 17,000 tokens of context. |
| `CHEK_MCP_READ_ONLY=1` | Offer only operations that read |
| `CHEK_MCP_TAGS` | Offer only these groups of operations, such as `Catalog,Reading,Extensions` |

## Use it from the command line

```sh
npx -y @readchek/mcp call findOperations '{"query":"search"}'
npx -y @readchek/mcp call callOperation '{"operationId":"searchPublications","arguments":{"q":"dune"}}'
npx -y @readchek/mcp call exportChapter '{"publicationId":"42","format":"pdf"}'
```

To try it without a server of your own, sign in to the demo at `https://demo.chek.page` with the name `demo` and the password `demochekreader`.

## Develop

```sh
bun install
bun run dev -- tools     # run from source
bun run typecheck
bun run build            # writes dist/, the package npm gets
```

The package runs on Node, so it uses Node's APIs rather than Bun's. Signing in with a provider needs a server that accepts loopback redirect addresses, which Chek does from the release after 0.5.4.

To publish, set `version` in `package.json` and push a tag such as `mcp-v0.1.0`. The MCP workflow publishes to npm through trusted publishing.
