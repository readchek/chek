import { readFileSync } from "node:fs";
import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { CallToolRequestSchema, ListToolsRequestSchema } from "@modelcontextprotocol/sdk/types.js";
import { ChekClient } from "./client.ts";
import { install } from "./install.ts";
import { login, logout } from "./login.ts";
import { loadSession, sessionPath } from "./session.ts";
import { apiVersion } from "./spec.ts";
import { callTool, listTools } from "./tools.ts";

const usage = `chek-mcp: the Chek server API for Claude, Codex and other MCP clients.
Built from openapi.yaml ${apiVersion}.

Get started:
  npx -y @readchek/mcp login       Sign in to your Chek server
  npx -y @readchek/mcp install     Add Chek to Claude Code, Claude Desktop and Codex

Commands:
  (none)                      Run the MCP server on stdio
  login [url]                 Sign in. --password skips sign-in providers, --provider <id> picks one
  logout                      Sign out and forget the saved session
  whoami                      Show the saved session's server and user
  install [client...]         Add the server to claude, claude-desktop and codex (all found by default)
  tools                       List the MCP tools
  call <tool> [json|-]        Call a tool with JSON arguments, or read them from stdin
  help                        Show this help

Environment (optional; they override the saved session):
  CHEK_URL, CHEK_TOKEN, CHEK_NAME, CHEK_PASSWORD
  CHEK_DOWNLOADS        Where files are saved (default ~/Downloads)
  CHEK_MCP_TOOLS=all    One tool per operation instead of the 4 on-demand tools
  CHEK_MCP_READ_ONLY=1  Offer only operations that read
  CHEK_MCP_TAGS         Offer only these groups, such as Catalog,Reading,Extensions
`;

function readStdin(): string {
	return readFileSync(0, "utf8");
}

async function serve(): Promise<void> {
	const client = new ChekClient();
	const server = new Server(
		{ name: "chek", title: "Chek", version: apiVersion },
		{
			capabilities: { tools: {} },
			instructions:
				"Chek is a self-hosted server for books and comics. Find an API operation with findOperations, read its " +
				"arguments with describeOperation, and run it with callOperation. Useful starting points: " +
				"searchPublications, listContinueReading, listInstalledExtensions, searchSource, listRemoteChapters. " +
				"Use exportChapter to save a whole chapter as a PDF or CBZ on this computer. If a call says the person " +
				"isn't signed in, tell them to run `npx -y @readchek/mcp login` in a terminal.",
		},
	);
	server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: listTools() }));
	server.setRequestHandler(CallToolRequestSchema, async (request) =>
		callTool(client, request.params.name, request.params.arguments ?? {}),
	);
	await server.connect(new StdioServerTransport());
}

function flag(args: string[], name: string): string | undefined {
	const index = args.indexOf(name);
	if (index < 0) return undefined;
	const value = args[index + 1];
	args.splice(index, 2);
	return value;
}

async function main(argv: string[]): Promise<number> {
	const [command, ...rest] = argv;
	switch (command) {
		case undefined:
		case "serve":
			await serve();
			return -1;
		case "login": {
			const usePassword = rest.includes("--password");
			const args = rest.filter((arg) => arg !== "--password");
			const provider = flag(args, "--provider");
			await login({ url: args[0], provider, password: usePassword });
			return 0;
		}
		case "logout":
			await logout();
			return 0;
		case "whoami": {
			const saved = await loadSession();
			console.log(saved ? `${saved.userName} on ${saved.url} (${sessionPath()})` : "Not signed in.");
			return saved ? 0 : 1;
		}
		case "install":
			return install(rest);
		case "tools":
			for (const tool of listTools()) console.log(`${tool.name.padEnd(30)} ${tool.title}`);
			return 0;
		case "call": {
			const [name, json] = rest;
			if (!name) {
				console.error(usage);
				return 2;
			}
			const input = json === "-" ? readStdin() : (json ?? "{}");
			const result = await callTool(new ChekClient(), name, JSON.parse(input), { inlineImages: false });
			for (const part of result.content) if (part.type === "text") console.log(part.text);
			return result.isError ? 1 : 0;
		}
		case "help":
		case "--help":
		case "-h":
			console.log(usage);
			return 0;
		case "--version":
		case "-v":
			console.log(apiVersion);
			return 0;
		default:
			console.error(`Unknown command ${command}\n\n${usage}`);
			return 2;
	}
}

try {
	const code = await main(process.argv.slice(2));
	if (code >= 0) process.exit(code);
} catch (error) {
	console.error(error instanceof Error ? error.message : error);
	process.exit(1);
}
