// Drives the tools against a small stand-in for a Chek server, and checks
// what an assistant relies on: what reaches the server, and what a failure
// tells it to do next.
import { afterAll, beforeEach, expect, test } from "bun:test";
import { mkdtemp, readFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { unzipSync } from "fflate";
import { ChekClient, findServer, safeName } from "../src/client.ts";
import { getPrompt, listPrompts } from "../src/prompts.ts";
import { callTool, listTools, type ToolResult } from "../src/tools.ts";

// A 1x1 PNG.
const png = Uint8Array.from(
	atob("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="),
	(character) => character.charCodeAt(0),
);

const seen: { method: string; path: string; body: string }[] = [];
const json = (value: unknown, status = 200) => Response.json(value, { status });

const server = Bun.serve({
	port: 0,
	hostname: "127.0.0.1",
	async fetch(request) {
		const url = new URL(request.url);
		seen.push({ method: request.method, path: url.pathname + url.search, body: await request.text() });
		if (url.pathname === "/api/v1/server") return json({ version: "0.6.0", setupRequired: false });
		if (request.headers.get("authorization") !== "Bearer good") {
			return json({ code: "unauthorized", message: "sign in first" }, 401);
		}
		const path = url.pathname;
		if (path === "/api/v1/search") return json({ items: [{ id: 3, title: "Test Comic 1" }] });
		if (path === "/api/v1/me") return json({ id: 1, name: "ada", role: "reader" });
		if (path === "/api/v1/libraries") return json({ items: [{ id: 1, name: "Comics", kind: "folder" }] });
		if (path === "/api/v1/me/continue-reading") {
			return json({
				items: [
					{
						publication: { id: 3, title: "Test Comic 1", format: "cbz", series: { id: 2, title: "Test Comic" } },
						progress: { locator: { locations: { totalProgression: 0.5 } } },
					},
				],
			});
		}
		if (path === "/api/v1/recently-added") return json({ items: [] });
		if (path === "/api/v1/me/extensions") return json({ code: "unavailable", message: "extensions are off" }, 503);
		if (path === "/api/v1/publications/3") return json({ id: 3, title: "Test Comic 1", series: { title: "Test Comic" } });
		if (path === "/api/v1/publications/3/file") {
			return new Response("book", {
				headers: {
					"content-type": "application/epub+zip",
					"content-disposition": `attachment; filename="Caf_.epub"; filename*=UTF-8''Caf%C3%A9.epub`,
				},
			});
		}
		if (path === "/api/v1/publications/3/pages") return json({ items: [{ index: 0 }, { index: 1 }] });
		if (path.startsWith("/api/v1/publications/3/pages/")) return new Response(png, { headers: { "content-type": "image/png" } });
		if (path === "/api/v1/publications/3/progress" && request.method === "PUT") {
			return json({ code: "progress_conflict", message: "progress is at revision 4, not 0", current: { revision: 4 } }, 409);
		}
		return json({ code: "not_found", message: `nothing at ${path}` }, 404);
	},
});
afterAll(() => server.stop(true));

const base = `http://127.0.0.1:${server.port}`;
const client = new ChekClient(async () => ({ baseUrl: base, token: "good" }));
const downloads = await mkdtemp(join(tmpdir(), "chek-mcp-test-"));
process.env.CHEK_DOWNLOADS = downloads;

beforeEach(() => {
	seen.length = 0;
	delete process.env.CHEK_MCP_READ_ONLY;
	delete process.env.CHEK_MCP_TAGS;
});

const call = (operationId: string, args?: unknown): Promise<ToolResult> =>
	callTool(client, "callOperation", { operationId, arguments: args });
const textOf = (result: ToolResult) => (result.content[0] as { text: string }).text;

test("a call reaches the operation's route with its arguments", async () => {
	const result = await call("searchPublications", { q: "test comic", limit: 5 });
	expect(result.isError).toBeUndefined();
	expect(JSON.parse(textOf(result)).items[0].id).toBe(3);
	expect(seen).toEqual([{ method: "GET", path: "/api/v1/search?q=test+comic&limit=5", body: "" }]);
});

test("arguments sent as JSON text are read as the object they hold", async () => {
	const result = await call("searchPublications", '{"q":"test"}');
	expect(result.isError).toBeUndefined();
	expect(seen[0]?.path).toBe("/api/v1/search?q=test");
});

test("mistaken arguments fail before anything is sent, naming every problem", async () => {
	const result = await call("searchPublications", { query: "test", libary: 1 });
	expect(result.isError).toBe(true);
	expect(result.structuredContent?.error).toMatchObject({ code: "invalid_arguments", operationId: "searchPublications" });
	expect(textOf(result)).toContain("there's no argument query (did you mean q?)");
	expect(textOf(result)).toContain("q is required");
	expect(textOf(result)).toContain("describeOperation searchPublications");
	expect(seen).toEqual([]);
});

test("a body's field given beside body is pointed back inside it", async () => {
	const result = await call("saveProgress", { publicationId: 3, locator: {} });
	expect(textOf(result)).toContain("locator belongs inside body");
	expect(textOf(result)).toContain("body is required");
	expect(seen).toEqual([]);
});

test("an id can't walk to another route", async () => {
	for (const id of ["..", ".", ""]) {
		const result = await call("getPublication", { publicationId: id });
		expect(result.structuredContent?.error.code).toBe("invalid_arguments");
	}
	expect(seen).toEqual([]);
	// A slash stays inside the one path segment the id fills.
	await call("getPublication", { publicationId: "../libraries" });
	expect(seen.map((request) => request.path)).toEqual(["/api/v1/publications/..%2Flibraries"]);
});

test("the server's refusal comes back with its code, status and a hint", async () => {
	const result = await call("getPublication", { publicationId: 999 });
	expect(result.isError).toBe(true);
	expect(result.structuredContent?.error).toMatchObject({
		code: "not_found",
		status: 404,
		operationId: "getPublication",
		message: "Chek answered 404: nothing at /api/v1/publications/999",
	});
	expect(result.structuredContent?.error.hint).toContain("searchPublications");
});

test("a refusal keeps what else the server said", async () => {
	const result = await call("saveProgress", { publicationId: 3, body: { expectedRevision: 0, locator: { href: "1", type: "image/png" } } });
	expect(result.structuredContent?.error).toMatchObject({ code: "progress_conflict", status: 409, details: { current: { revision: 4 } } });
	expect(textOf(result)).toContain('{"current":{"revision":4}}');
	expect(textOf(result)).toContain("expectedRevision");
});

test("an ended session says how to sign in again", async () => {
	const signedOut = new ChekClient(async () => ({ baseUrl: base, token: "old" }));
	const result = await callTool(signedOut, "callOperation", { operationId: "listLibraries" });
	expect(result.structuredContent?.error).toMatchObject({ code: "unauthorized", status: 401 });
	expect(textOf(result)).toContain("npx -y @readchek/mcp login");
});

test("a server that can't be reached is named", async () => {
	const nowhere = new ChekClient(async () => ({ baseUrl: "http://127.0.0.1:1", token: "good" }));
	const result = await callTool(nowhere, "callOperation", { operationId: "listLibraries" });
	expect(result.structuredContent?.error.code).toBe("unreachable");
	expect(textOf(result)).toContain("http://127.0.0.1:1");
});

test("an unknown operation suggests the one that was meant", async () => {
	const result = await call("searchPublication", { q: "x" });
	expect(result.structuredContent?.error.code).toBe("unknown_operation");
	expect(textOf(result)).toContain("searchPublications");
	const tool = await callTool(client, "searchEverything", {});
	expect(tool.structuredContent?.error.code).toBe("unknown_tool");
});

test("read only offers nothing that writes, however it's asked for", async () => {
	process.env.CHEK_MCP_READ_ONLY = "1";
	const result = await call("saveProgress", { publicationId: 3, body: {} });
	expect(result.structuredContent?.error.code).toBe("unknown_operation");
	const described = await callTool(client, "describeOperation", { operationId: "deleteLibrary" });
	expect(described.isError).toBe(true);
	const found = await callTool(client, "findOperations", { query: "" });
	expect(textOf(found)).not.toMatch(/: (PUT|POST|PATCH|DELETE) /);
	expect(seen).toEqual([]);
});

test("findOperations says what each operation can't run without", async () => {
	const found = textOf(await callTool(client, "findOperations", { query: "save progress" }));
	expect(found).toContain("saveProgress: PUT /api/v1/publications/{publicationId}/progress (Progress). Save your reading position. Needs publicationId, body.");
});

// The server's own tools are tested with the same questions.
test.each([
	["search books", "searchPublications"],
	["upload a book", "uploadFile"],
	["mark a book as read", "markFinished"],
	["what am I reading", "listContinueReading"],
	["scan errors", "listScanFailures"],
	["source chapters", "listRemoteChapters"],
	["devices", "listSessions"],
])("findOperations answers %p with %s", async (query, expected) => {
	const found = textOf(await callTool(client, "findOperations", { query }));
	expect(found.split("\n").slice(0, 3).join("\n")).toContain(`${expected}: `);
});

test("login finds the server from a pasted page or a bare home address", async () => {
	for (const typed of [`${base}/admin`, base.replace("http://", "")]) {
		expect((await findServer(typed)).baseUrl).toBe(base);
	}
	expect(findServer("http://127.0.0.1:1")).rejects.toThrow("No Chek server answered");
});

test("getOverview keeps the parts that worked when one fails", async () => {
	const overview = JSON.parse(textOf(await callTool(client, "getOverview", {})));
	expect(overview.user).toEqual({ id: 1, name: "ada", role: "reader" });
	expect(overview.libraries).toEqual([{ libraryId: 1, name: "Comics", kind: "folder" }]);
	expect(overview.continueReading[0]).toMatchObject({ publicationId: 3, series: "Test Comic", read: 0.5 });
	expect(overview.installedExtensions.error).toContain("extensions are off");
});

test("getOverview fails once, not in every part, when nobody is signed in", async () => {
	const signedOut = new ChekClient(async () => ({ baseUrl: base, token: "old" }));
	const result = await callTool(signedOut, "getOverview", {});
	expect(result.structuredContent?.error.code).toBe("unauthorized");
});

test("a downloaded file keeps the letters outside ASCII in its name", async () => {
	const result = await call("getPublicationFile", { publicationId: 3 });
	expect(textOf(result)).toContain("Café.epub");
});

test("safeName leaves a name any folder can hold", () => {
	expect(safeName("\x01..")).toBe("chek-export");
	const long = safeName(`${"転".repeat(100)}.epub`);
	expect(long).toEndWith("転.epub");
	expect(Buffer.byteLength(long)).toBeLessThanOrEqual(255);
});

test("exportChapter writes every page into one CBZ", async () => {
	const result = await callTool(client, "exportChapter", { publicationId: 3, format: "cbz" });
	const saved = JSON.parse(textOf(result)) as { path: string; pages: number };
	expect(saved).toMatchObject({ path: join(downloads, "Test Comic 1.cbz"), pages: 2 });
	expect(Object.keys(unzipSync(new Uint8Array(await readFile(saved.path))))).toEqual(["1.png", "2.png"]);
});

test("exportChapter refuses arguments it would otherwise guess at", async () => {
	for (const args of [{ publicationId: 3, format: "docx" }, {}, { publicationId: "../3" }, { publicationId: 3, chapterId: "c1" }, { publicationID: 3 }, { publicationId: ["3"] }, { extensionId: "..", chapterId: "c1" }, { publicationId: 3, title: 5 }]) {
		const result = await callTool(client, "exportChapter", args);
		expect(result.structuredContent?.error.code).toBe("invalid_arguments");
	}
	expect(seen).toEqual([]);
});

test("every tool has a description and an object schema", () => {
	const names = listTools({}).map((tool) => tool.name);
	expect(names).toEqual(["getOverview", "findOperations", "describeOperation", "callOperation", "exportChapter"]);
	const all = listTools({ CHEK_MCP_TOOLS: "all" });
	expect(all.length).toBeGreaterThan(70);
	for (const tool of all) {
		expect(tool.description.length).toBeGreaterThan(10);
		expect(tool.inputSchema.type).toBe("object");
	}
});

test("prompts fill in their arguments and refuse without them", () => {
	expect(listPrompts().map((prompt) => prompt.name)).toEqual(["reading-now", "find", "export-chapter", "server-checkup"]);
	const text = getPrompt("export-chapter", { title: "Dune 1" }).messages[0]?.content.text;
	expect(text).toContain('"Dune 1" as one pdf file');
	expect(getPrompt("find", { title: "Ca$$h $& $' off" }).messages[0]?.content.text).toContain("\"Ca$$h $& $' off\"");
	expect(() => getPrompt("export-chapter", { title: "Dune", format: "exe" })).toThrow("pdf or cbz");
	expect(() => getPrompt("find", {})).toThrow("needs title");
	expect(() => getPrompt("nope")).toThrow("no prompt named nope");
});
