# Chek MCP server and CLI

`chek-mcp` offers every operation in [`openapi.yaml`](../openapi.yaml) as an MCP tool, so an AI assistant can browse, read and manage a Chek server. The same tools run from the command line. Tools are built from the spec when the server starts, so a new operation in `openapi.yaml` becomes a tool with no code change. OPDS routes and the browser-only sign-in callback are left out.

One more tool, `exportChapter`, saves a whole chapter as one PDF or CBZ on your computer. It works for publications in a library and for chapters from a source extension. PDF export converts WebP and AVIF pages to JPEG. CBZ keeps the original images. A chapter that is already a file, such as an EPUB, is saved unchanged.

## Run it

You need [Bun](https://bun.sh).

```sh
cd mcp
bun install
CHEK_URL=https://chek.example.com CHEK_NAME=me CHEK_PASSWORD=secret bun src/main.ts tools
```

To build one file that runs without Bun, run `bun run compile`. It writes `dist/chek-mcp`.

## Add it to an MCP client

For Claude Code:

```sh
claude mcp add chek \
	-e CHEK_URL=https://chek.example.com -e CHEK_NAME=me -e CHEK_PASSWORD=secret \
	-- bun /path/to/chek/mcp/src/main.ts
```

For Claude Desktop and other clients that read `mcpServers` JSON:

```json
{
  "mcpServers": {
    "chek": {
      "command": "bun",
      "args": ["/path/to/chek/mcp/src/main.ts"],
      "env": { "CHEK_URL": "https://chek.example.com", "CHEK_TOKEN": "…" }
    }
  }
}
```

## Settings

| Variable | Meaning |
| --- | --- |
| `CHEK_URL` | The server's address. Required. |
| `CHEK_TOKEN` | A session token. Use it, or `CHEK_NAME` and `CHEK_PASSWORD`. |
| `CHEK_NAME`, `CHEK_PASSWORD` | A user to sign in as. The server signs in again when the token expires. |
| `CHEK_DOWNLOADS` | Where files are saved. The default is `~/Downloads`. |
| `CHEK_MCP_READ_ONLY` | Set to `1` to offer only tools that read. |
| `CHEK_MCP_TAGS` | A comma-separated list of tags to offer, such as `Catalog,Reading,Extensions`. All 83 tools take about 17,000 tokens of context, so narrow them when that matters. |

## Use it from the command line

```sh
chek-mcp call searchPublications '{"q":"dune"}'
chek-mcp call listRemoteChapters '{"extensionId":"page.chek.peppercarrot","seriesId":"peppercarrot"}'
chek-mcp call exportChapter '{"extensionId":"page.chek.peppercarrot","chapterId":"ep01_Potion-of-Flight.html","format":"pdf"}'
```

Arguments are the operation's path and query parameters by name. A JSON request body goes in `body`, and a file upload's local path goes in `bodyFile`. Images and files are saved to disk from the command line. Through MCP, images up to 3.5 MB come back inline, and `saveTo` saves them instead.

To try it without a server of your own, use the demo: `CHEK_URL=https://demo.chek.page CHEK_NAME=demo CHEK_PASSWORD=demochekreader`.
