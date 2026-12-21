#!/usr/bin/env bun
import { Server } from "@modelcontextprotocol/sdk/server/index.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { CallToolRequestSchema, ListToolsRequestSchema } from "@modelcontextprotocol/sdk/types.js";
import { ChekClient, readConfig } from "./client.ts";
import { apiVersion } from "./spec.ts";
import { callTool, listTools } from "./tools.ts";

const usage = `chek-mcp: the Chek server API as an MCP server and a command line tool.
Built from openapi.yaml ${apiVersion}.

Usage:
  chek-mcp                      Run the MCP server on stdio
  chek-mcp tools                List the tools
  chek-mcp call <tool> [json]   Call a tool with JSON arguments, or read them from stdin with -
  chek-mcp help                 Show this help

Environment:
  CHEK_URL              The server, such as https://chek.example.com (required)
  CHEK_TOKEN            A session token, or instead:
  CHEK_NAME, CHEK_PASSWORD  A user to sign in as
  CHEK_DOWNLOADS        Where files are saved (default ~/Downloads)
  CHEK_MCP_READ_ONLY=1  Offer only tools that read
  CHEK_MCP_TAGS         Offer only these tags, such as Catalog,Reading,Extensions

Examples:
  chek-mcp call searchPublications '{"q":"dune"}'
  chek-mcp call exportChapter '{"publicationId":"…","format":"pdf"}'
`;

async function serve(): Promise<void> {
	const client = new ChekClient(readConfig());
	const server = new Server(
		{ name: "chek", title: "Chek", version: apiVersion },
		{
			capabilities: { tools: {} },
			instructions:
				"Tools for a Chek server: libraries, series, publications, reading progress, annotations, " +
				"source extensions and admin. Find books with searchPublications or listContinueReading; " +
				"find source chapters with searchSource, getRemoteSeries and listRemoteChapters. " +
				"Use exportChapter to save a whole chapter as a PDF or CBZ on this computer.",
		},
	);
	server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: listTools() }));
	server.setRequestHandler(CallToolRequestSchema, async (request) =>
		callTool(client, request.params.name, request.params.arguments ?? {}),
	);
	await server.connect(new StdioServerTransport());
}

async function main(argv: string[]): Promise<number> {
	const [command, ...rest] = argv;
	switch (command) {
		case undefined:
		case "serve":
			await serve();
			return -1;
		case "tools":
			for (const tool of listTools()) console.log(`${tool.name.padEnd(30)} ${tool.title}`);
			return 0;
		case "call": {
			const [name, json] = rest;
			if (!name) {
				console.error(usage);
				return 2;
			}
			const text = json === "-" ? await Bun.stdin.text() : (json ?? "{}");
			const result = await callTool(new ChekClient(readConfig()), name, JSON.parse(text), {
				inlineImages: false,
			});
			for (const part of result.content) if (part.type === "text") console.log(part.text);
			return result.isError ? 1 : 0;
		}
		case "help":
		case "--help":
		case "-h":
			console.log(usage);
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
