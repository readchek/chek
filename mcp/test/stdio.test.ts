// Starts the MCP server the way a client does, over stdio, and speaks the
// protocol to it with the SDK's own client.
import { afterAll, expect, test } from "bun:test";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const api = Bun.serve({
	port: 0,
	hostname: "127.0.0.1",
	fetch(request) {
		const path = new URL(request.url).pathname;
		if (path === "/api/v1/libraries") return Response.json({ items: [{ id: 1, name: "Comics", kind: "folder" }] });
		return Response.json({ code: "not_found", message: "library 9 does not exist" }, { status: 404 });
	},
});
afterAll(() => api.stop(true));

test("a client lists the tools and prompts, calls one and reads a failure", async () => {
	const transport = new StdioClientTransport({
		command: process.execPath,
		args: [join(import.meta.dir, "../src/main.ts")],
		env: { PATH: process.env.PATH ?? "", CHEK_URL: `http://127.0.0.1:${api.port}`, CHEK_TOKEN: "token" },
	});
	const client = new Client({ name: "test", version: "1" });
	await client.connect(transport);
	try {
		expect(client.getInstructions()).toContain("getOverview");
		const tools = await client.listTools();
		expect(tools.tools.map((tool) => tool.name)).toContain("callOperation");
		const prompts = await client.listPrompts();
		expect(prompts.prompts.map((prompt) => prompt.name)).toContain("reading-now");
		const prompt = await client.getPrompt({ name: "find", arguments: { title: "Dune" } });
		expect(JSON.stringify(prompt.messages)).toContain("Dune");

		const listed = await client.callTool({ name: "callOperation", arguments: { operationId: "listLibraries" } });
		expect(listed.isError).toBeFalsy();

		const missing = await client.callTool({
			name: "callOperation",
			arguments: { operationId: "getLibrary", arguments: { libraryId: 9 } },
		});
		expect(missing.isError).toBe(true);
		expect(missing.structuredContent).toMatchObject({
			error: { code: "not_found", status: 404, operationId: "getLibrary" },
		});
	} finally {
		await client.close();
	}
});
