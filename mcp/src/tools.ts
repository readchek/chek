import { mkdir, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { checkArguments } from "./arguments.ts";
import type { Answer, ChekClient } from "./client.ts";
import { closest, hintFor, invalid, ToolFailure, type ToolError } from "./errors.ts";
import { exportChapter, type ExportRequest } from "./export.ts";
import { overview } from "./overview.ts";
import { extensionFor, sniffImage } from "./images.ts";
import { type Operation, operations, type Schema } from "./spec.ts";

export interface Tool {
	name: string;
	title: string;
	description: string;
	inputSchema: Schema & { type: "object" };
	annotations: { readOnlyHint: boolean; destructiveHint: boolean; idempotentHint: boolean; openWorldHint: boolean };
}

export type Content = { type: "text"; text: string } | { type: "image"; data: string; mimeType: string };

export interface ToolResult {
	content: Content[];
	isError?: boolean;
	/** On a failure, `{ error }`: the same failure as data, for clients that read it. */
	structuredContent?: { error: ToolError };
	[key: string]: unknown;
}

type Env = Record<string, string | undefined>;

// Images larger than this are saved to disk instead of sent inline, since
// clients reject very large tool results.
const inlineImageLimit = 3_500_000;

/**
 * Rewrites a schema into the subset every client takes. OpenAPI 3.1 writes
 * optional values as `type: [T, "null"]` and `oneOf: [T, null]`, which some
 * clients, Codex among them, reject or misread. Leaving a value out means
 * the same thing here.
 */
export function portableSchema(node: unknown): unknown {
	if (Array.isArray(node)) return node.map(portableSchema);
	if (node === null || typeof node !== "object") return node;
	const out: Record<string, unknown> = {};
	for (const [key, value] of Object.entries(node)) {
		if (key === "format" || key === "readOnly" || key === "writeOnly") continue;
		if (key === "type" && Array.isArray(value)) {
			const types = value.filter((type) => type !== "null");
			out.type = types.length === 1 ? types[0] : types;
		} else if ((key === "oneOf" || key === "anyOf") && Array.isArray(value)) {
			const variants = value.filter((variant) => (variant as { type?: unknown })?.type !== "null");
			if (variants.length === 1) Object.assign(out, portableSchema(variants[0]));
			else out[key] = portableSchema(variants);
		} else {
			out[key] = portableSchema(value);
		}
	}
	return out;
}

/** The arguments an operation takes: its path and query parameters by name, plus `body` or `bodyFile`. */
export function inputSchema(operation: Operation): Tool["inputSchema"] {
	const properties: Record<string, unknown> = {};
	const required: string[] = [];
	for (const parameter of operation.parameters) {
		properties[parameter.name] = {
			...parameter.schema,
			...(parameter.description ? { description: parameter.description } : {}),
		};
		if (parameter.required) required.push(parameter.name);
	}
	if (operation.body?.kind === "json") {
		properties.body = operation.body.schema;
		if (operation.body.required) required.push("body");
	} else if (operation.body?.kind === "file") {
		properties.bodyFile = { type: "string", description: `Local path of the file to send as ${operation.body.mediaType}.` };
		required.push("bodyFile");
	}
	if (operation.response === "image" || operation.response === "file") {
		properties.saveTo = {
			type: "string",
			description: "Local path to save the bytes to. Without it, files go to the downloads folder and images come back inline.",
		};
	}
	return portableSchema({
		type: "object",
		properties,
		...(required.length > 0 ? { required } : {}),
	}) as Tool["inputSchema"];
}

function annotationsFor(method: string): Tool["annotations"] {
	const readOnly = method === "GET";
	return {
		readOnlyHint: readOnly,
		destructiveHint: method === "DELETE",
		idempotentHint: readOnly || method === "PUT" || method === "DELETE",
		openWorldHint: true,
	};
}

function describe(operation: Operation): string {
	return [`${operation.summary}. ${operation.method} ${operation.path}`, operation.description.trim()]
		.filter(Boolean)
		.join("\n\n");
}

const exportTool: Tool = {
	name: "exportChapter",
	title: "Save a chapter as one file",
	description:
		"Downloads every page of a chapter and saves them as one PDF or CBZ on this computer, then returns the path. " +
		"Give publicationId for a book or chapter in a library, or extensionId and chapterId for a chapter from a source " +
		"(chapter ids come from the listRemoteChapters operation). WebP and AVIF pages are converted to JPEG for PDF; " +
		"CBZ keeps the original images. A chapter that is a file, such as an EPUB, is saved unchanged.",
	inputSchema: {
		type: "object",
		properties: {
			publicationId: { type: "string", description: "A publication in one of the server's libraries." },
			extensionId: { type: "string", description: "An installed extension's id." },
			chapterId: { type: "string", description: "The source's own chapter id." },
			format: { type: "string", enum: ["pdf", "cbz"], description: "pdf (default) or cbz." },
			title: { type: "string", description: "File name and PDF title, such as 'One Piece 1100'." },
			outputPath: { type: "string", description: "Full path to write. Defaults to the downloads folder." },
		},
	},
	annotations: { readOnlyHint: false, destructiveHint: false, idempotentHint: true, openWorldHint: true },
};

const overviewTool: Tool = {
	name: "getOverview",
	title: "See what's on this Chek server",
	description:
		"Returns, in one call, who is signed in, the server's version, the libraries, what the person is reading, " +
		"what was added lately and the installed extensions. Start here: the ids it returns are the ones other " +
		"operations take. A part that fails is reported in its place and the rest still comes back.",
	inputSchema: { type: "object", properties: {} },
	annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: true },
};

// The compact tool set: look operations up and call them on demand, so the
// client holds three small schemas instead of one per operation.
const findTool: Tool = {
	name: "findOperations",
	title: "Find Chek API operations",
	description:
		"Searches the Chek server API for operations matching a few words, such as 'search books', 'reading progress' " +
		"or 'source chapters'. Returns each operation's id, method, path and summary. Leave query empty to list all of " +
		"them. Each line ends with the arguments the operation can't run without. Then read one with " +
		"describeOperation and run it with callOperation.",
	inputSchema: {
		type: "object",
		properties: {
			query: { type: "string", description: "Words to look for in operation names and descriptions." },
			tag: {
				type: "string",
				description: "Only this group: Accounts, Libraries, Catalog, Reading, Progress, Annotations or Extensions.",
			},
		},
	},
	annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
};

const describeTool: Tool = {
	name: "describeOperation",
	title: "Describe a Chek API operation",
	description:
		"Returns an operation's full description and the JSON Schema of its arguments, as callOperation expects them.",
	inputSchema: {
		type: "object",
		properties: { operationId: { type: "string", description: "An id from findOperations, such as searchPublications." } },
		required: ["operationId"],
	},
	annotations: { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false },
};

const callOperationTool: Tool = {
	name: "callOperation",
	title: "Call a Chek API operation",
	description:
		"Runs an operation on the signed-in Chek server. arguments holds its path and query parameters by name, plus " +
		"body for a JSON request body or bodyFile for an upload's local path, as describeOperation lists them. JSON " +
		"answers come back as text, images inline, and files are saved to disk. Operations other than GET change data " +
		"on the server. A failure comes back with isError and structuredContent.error, which holds a code, the " +
		"message, the HTTP status when the server answered, and a hint for what to try next.",
	inputSchema: {
		type: "object",
		properties: {
			operationId: { type: "string", description: "An id from findOperations." },
			arguments: { type: "object", description: "The operation's arguments.", additionalProperties: true },
		},
		required: ["operationId"],
	},
	annotations: { readOnlyHint: false, destructiveHint: true, idempotentHint: false, openWorldHint: true },
};

/** Which operations to offer, narrowed by CHEK_MCP_READ_ONLY and CHEK_MCP_TAGS. */
export function offeredOperations(env: Env = process.env): Operation[] {
	const readOnly = env.CHEK_MCP_READ_ONLY === "1" || env.CHEK_MCP_READ_ONLY === "true";
	const tags = env.CHEK_MCP_TAGS?.split(",").map((tag) => tag.trim().toLowerCase()).filter(Boolean);
	return operations.filter(
		(operation) =>
			(!readOnly || operation.method === "GET") && (!tags || tags.includes(operation.tag.toLowerCase())),
	);
}

/** `CHEK_MCP_TOOLS=all` lists every operation as its own tool instead of the compact set. */
function listsEveryOperation(env: Env): boolean {
	return env.CHEK_MCP_TOOLS === "all";
}

export function listTools(env: Env = process.env): Tool[] {
	if (!listsEveryOperation(env)) return [overviewTool, findTool, describeTool, callOperationTool, exportTool];
	return [
		overviewTool,
		exportTool,
		...offeredOperations(env).map((operation) => ({
			name: operation.id,
			title: operation.summary,
			description: describe(operation),
			inputSchema: inputSchema(operation),
			annotations: annotationsFor(operation.method),
		})),
	];
}

/** Words in a question that say nothing about which operation answers it. */
const fillerWords = new Set(
	"a all an and any are as at be by can do does for from get how i in is it me my of on or show that the this to was what which with you your".split(" "),
);

/** What people call things, next to what the API calls them. */
const otherNames: Record<string, string> = {
	book: "publication",
	comic: "publication",
	volume: "publication",
	people: "user",
	person: "user",
	error: "failure",
	problem: "failure",
	unread: "progres",
	place: "progres",
};

/** The words of a text, each without the ending that tells `book` from `books`. */
function stems(text: string): string[] {
	return text
		.replace(/([a-z])([A-Z])/g, "$1 $2")
		.toLowerCase()
		.split(/[^a-z0-9]+/)
		.filter((word) => word.length > 1)
		.map((word) => (word.length > 4 ? word.replace(/(ing|ed|es|s)$/, "") : word.replace(/s$/, "")));
}

/**
 * Ranks operations by the query's words they mention. A word in the name
 * counts most, and a word few operations mention counts more than one most
 * of them do. Keep it in step with the server's `operations.rs`.
 */
export function findOperations(query: string, tag: string | undefined, env: Env = process.env): Operation[] {
	const asked = stems(query).filter((word) => !fillerWords.has(word));
	const words = [...new Set(asked.flatMap((word) => [word, otherNames[word] ?? word]))];
	const candidates = offeredOperations(env).filter(
		(operation) => !tag || operation.tag.toLowerCase() === tag.toLowerCase(),
	);
	if (words.length === 0) return candidates;
	const texts = candidates.map((operation) => ({
		operation,
		name: stems(`${operation.id} ${operation.summary}`),
		rest: stems(`${operation.path} ${operation.tag} ${operation.description}`),
	}));
	// A longer word with the same start is another form of it, but not when much longer: `book` isn't `bookmark`.
	const mentions = (text: string[], word: string) =>
		text.some((other) => other.startsWith(word) && other.length - word.length <= 3);
	const weights = words.map((word) => {
		const found = texts.filter(({ name, rest }) => mentions(name, word) || mentions(rest, word)).length;
		return Math.log(1 + texts.length / Math.max(found, 1));
	});
	return texts
		.map(({ operation, name, rest }) => ({
			operation,
			score: words.reduce(
				(sum, word, index) => sum + (weights[index] ?? 0) * ((mentions(name, word) ? 3 : 0) + (mentions(rest, word) ? 1 : 0)),
				0,
			),
		}))
		.filter((entry) => entry.score > 0)
		.sort((a, b) => b.score - a.score)
		.slice(0, 15)
		.map((entry) => entry.operation);
}

function summaryLine(operation: Operation): string {
	const needed = operation.parameters.filter((parameter) => parameter.required).map((parameter) => parameter.name);
	if (operation.body?.kind === "json" && operation.body.required) needed.push("body");
	if (operation.body?.kind === "file") needed.push("bodyFile");
	const needs = needed.length > 0 ? ` Needs ${needed.join(", ")}.` : "";
	return `${operation.id}: ${operation.method} ${operation.path} (${operation.tag}). ${operation.summary}.${needs}`;
}

async function save(path: string, bytes: Uint8Array): Promise<string> {
	await mkdir(dirname(path), { recursive: true });
	await writeFile(path, bytes);
	return path;
}

function defaultPath(operation: Operation, answer: Answer, args: Record<string, unknown>): string {
	const folder = process.env.CHEK_DOWNLOADS ?? join(homedir(), "Downloads");
	if (answer.fileName) return join(folder, answer.fileName);
	const ids = operation.parameters.filter((p) => p.in === "path").map((p) => String(args[p.name]));
	const type = sniffImage(answer.bytes);
	const extension = type === "unknown" ? (answer.mediaType.split("/")[1] ?? "bin") : extensionFor[type];
	return join(folder, `${[operation.id, ...ids].join("-").replace(/[^\w.-]+/g, "_")}.${extension}`);
}

async function present(
	operation: Operation,
	answer: Answer,
	args: Record<string, unknown>,
	inlineImages: boolean,
): Promise<ToolResult> {
	if (answer.bytes.length === 0) return text(`Done (HTTP ${answer.status}).`);
	if (answer.mediaType.includes("json")) return text(new TextDecoder().decode(answer.bytes));
	const saveTo = typeof args.saveTo === "string" ? args.saveTo : undefined;
	const type = sniffImage(answer.bytes);
	const isImage = answer.mediaType.startsWith("image/") || type !== "unknown";
	if (isImage && inlineImages && !saveTo && answer.bytes.length <= inlineImageLimit) {
		const mimeType = type === "unknown" ? answer.mediaType : `image/${type}`;
		return { content: [{ type: "image", data: Buffer.from(answer.bytes).toString("base64"), mimeType }] };
	}
	const path = await save(saveTo ?? defaultPath(operation, answer, args), answer.bytes);
	return text(`Saved ${answer.bytes.length} bytes of ${answer.mediaType || "data"} to ${path}`);
}

function text(value: string): ToolResult {
	return { content: [{ type: "text", text: value }] };
}

/** A failure as MCP expects it: `isError`, the message and hint as text, and the same as data. */
export function failure(error: ToolError): ToolResult {
	return {
		content: [
			{
				type: "text",
				text: [error.message, error.details && JSON.stringify(error.details), error.hint].filter(Boolean).join("\n\n"),
			},
		],
		isError: true,
		structuredContent: { error },
	};
}

/** The operation by that id, or a failure that names the ids that are close. */
function offered(id: unknown, env: Env): Operation {
	if (typeof id !== "string" || id === "") throw invalid("operationId is required, such as searchPublications.");
	const available = offeredOperations(env);
	const operation = available.find((candidate) => candidate.id === id);
	if (operation) return operation;
	if (operations.some((candidate) => candidate.id === id)) {
		throw new ToolFailure({
			code: "unknown_operation",
			operationId: id,
			message: `${id} isn't offered here.`,
			hint: "This MCP server is set to offer only some operations, with CHEK_MCP_READ_ONLY or CHEK_MCP_TAGS.",
		});
	}
	const near = closest(id, available.map((candidate) => candidate.id));
	throw new ToolFailure({
		code: "unknown_operation",
		operationId: id,
		message: `There's no operation named ${id}.`,
		hint: near.length > 0 ? `Did you mean ${near.join(" or ")}? findOperations lists them all.` : "Look one up with findOperations.",
	});
}

async function runOperation(
	client: ChekClient,
	id: unknown,
	args: unknown,
	inlineImages: boolean,
): Promise<ToolResult> {
	const operation = offered(id, process.env);
	const checked = checkArguments(operation, args);
	return present(operation, await client.call(operation, checked), checked, inlineImages);
}

/** Runs a tool by name. Errors come back as results with `isError`, as MCP expects. */
export async function callTool(
	client: ChekClient,
	name: string,
	args: Record<string, unknown>,
	options: { inlineImages: boolean } = { inlineImages: true },
): Promise<ToolResult> {
	try {
		switch (name) {
			case overviewTool.name:
				return text(JSON.stringify(await overview(client)));
			case exportTool.name:
				return text(JSON.stringify(await exportChapter(client, args as ExportRequest), null, 2));
			case findTool.name: {
				const found = findOperations(String(args.query ?? ""), args.tag as string | undefined);
				return text(found.length > 0 ? found.map(summaryLine).join("\n") : "No operation matches. Try other words.");
			}
			case describeTool.name: {
				const operation = offered(args.operationId, process.env);
				return text(`${describe(operation)}\n\nArguments (JSON Schema):\n${JSON.stringify(inputSchema(operation))}`);
			}
			case callOperationTool.name:
				return await runOperation(client, args.operationId, args.arguments, options.inlineImages);
			default:
				// With every operation listed, a tool's name is its operation id.
				if (listsEveryOperation(process.env)) return await runOperation(client, name, args, options.inlineImages);
				return failure({
					code: "unknown_tool",
					message: `There's no tool named ${name}.`,
					hint: `The tools are ${listTools().map((tool) => tool.name).join(", ")}.`,
				});
		}
	} catch (error) {
		if (error instanceof ToolFailure) {
			// Calls a tool makes on its own, such as an export's, carry no operation to hint from.
			return failure({ ...error.detail, hint: error.detail.hint ?? hintFor(error.detail.code) });
		}
		return failure({ code: "failed", message: error instanceof Error ? error.message : String(error) });
	}
}
