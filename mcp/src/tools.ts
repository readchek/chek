import { mkdir } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import type { Answer, ChekClient } from "./client.ts";
import { ChekError } from "./client.ts";
import { exportChapter, type ExportRequest } from "./export.ts";
import { extensionFor, sniffImage } from "./images.ts";
import { type Operation, operations, type Schema } from "./spec.ts";

export interface Tool {
	name: string;
	title: string;
	description: string;
	inputSchema: Schema & { type: "object" };
	annotations: { readOnlyHint: boolean; destructiveHint: boolean; idempotentHint: boolean; openWorldHint: boolean };
}

export type Content =
	| { type: "text"; text: string }
	| { type: "image"; data: string; mimeType: string };

export interface ToolResult {
	content: Content[];
	isError?: boolean;
	[key: string]: unknown;
}

const exportToolName = "exportChapter";

// Images larger than this are saved to disk instead of sent inline, since
// clients reject very large tool results.
const inlineImageLimit = 3_500_000;

const saveToProperty = {
	type: "string",
	description: "Local path to save the bytes to. Without it, files go to the downloads folder and images come back inline.",
};

function toolFor(operation: Operation): Tool {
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
	if (operation.response === "image" || operation.response === "file") properties.saveTo = saveToProperty;

	const readOnly = operation.method === "GET";
	return {
		name: operation.id,
		title: operation.summary,
		description: [`${operation.summary}. ${operation.method} ${operation.path}`, operation.description.trim()]
			.filter(Boolean)
			.join("\n\n"),
		inputSchema: { type: "object", properties, ...(required.length > 0 ? { required } : {}) },
		annotations: {
			readOnlyHint: readOnly,
			destructiveHint: operation.method === "DELETE",
			idempotentHint: readOnly || operation.method === "PUT" || operation.method === "DELETE",
			openWorldHint: true,
		},
	};
}

const exportTool: Tool = {
	name: exportToolName,
	title: "Save a chapter as one file",
	description:
		"Downloads every page of a chapter and saves them as one PDF or CBZ on this computer, then returns the path. " +
		"Give publicationId for a book or chapter in a library, or extensionId and chapterId for a chapter from a source " +
		"(chapter ids come from listRemoteChapters). WebP and AVIF pages are converted to JPEG for PDF; CBZ keeps the " +
		"original images. A chapter that is a file, such as an EPUB, is saved unchanged.",
	inputSchema: {
		type: "object",
		properties: {
			publicationId: { type: ["string", "integer"], description: "A publication in one of the server's libraries." },
			extensionId: { type: "string", description: "An installed extension's id." },
			chapterId: { type: "string", description: "The source's own chapter id." },
			format: { type: "string", enum: ["pdf", "cbz"], default: "pdf" },
			title: { type: "string", description: "File name and PDF title, such as 'One Piece 1100'." },
			outputPath: { type: "string", description: "Full path to write. Defaults to the downloads folder." },
		},
	},
	annotations: { readOnlyHint: false, destructiveHint: false, idempotentHint: true, openWorldHint: true },
};

/** Which operations to offer, narrowed by CHEK_MCP_READ_ONLY and CHEK_MCP_TAGS. */
function offeredOperations(env: Record<string, string | undefined>): Operation[] {
	const readOnly = env.CHEK_MCP_READ_ONLY === "1" || env.CHEK_MCP_READ_ONLY === "true";
	const tags = env.CHEK_MCP_TAGS?.split(",").map((tag) => tag.trim().toLowerCase()).filter(Boolean);
	return operations.filter(
		(operation) =>
			(!readOnly || operation.method === "GET") && (!tags || tags.includes(operation.tag.toLowerCase())),
	);
}

export function listTools(env: Record<string, string | undefined> = process.env): Tool[] {
	return [exportTool, ...offeredOperations(env).map(toolFor)];
}

async function save(path: string, bytes: Uint8Array): Promise<string> {
	await mkdir(dirname(path), { recursive: true });
	await Bun.write(path, bytes);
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
	if (answer.bytes.length === 0) return { content: [{ type: "text", text: `Done (HTTP ${answer.status}).` }] };
	if (answer.mediaType.includes("json")) {
		const text = new TextDecoder().decode(answer.bytes);
		return { content: [{ type: "text", text }] };
	}
	const saveTo = typeof args.saveTo === "string" ? args.saveTo : undefined;
	const isImage = answer.mediaType.startsWith("image/") || sniffImage(answer.bytes) !== "unknown";
	if (isImage && inlineImages && !saveTo && answer.bytes.length <= inlineImageLimit) {
		const type = sniffImage(answer.bytes);
		const mimeType = type === "unknown" ? answer.mediaType : `image/${type}`;
		return { content: [{ type: "image", data: Buffer.from(answer.bytes).toString("base64"), mimeType }] };
	}
	const path = await save(saveTo ?? defaultPath(operation, answer, args), answer.bytes);
	return {
		content: [{ type: "text", text: `Saved ${answer.bytes.length} bytes of ${answer.mediaType || "data"} to ${path}` }],
	};
}

/** Runs a tool by name. Errors come back as results with `isError`, as MCP expects. */
export async function callTool(
	client: ChekClient,
	name: string,
	args: Record<string, unknown>,
	options: { inlineImages: boolean } = { inlineImages: true },
): Promise<ToolResult> {
	try {
		if (name === exportToolName) {
			const result = await exportChapter(client, args as ExportRequest);
			return { content: [{ type: "text", text: JSON.stringify(result, null, 2) }] };
		}
		const operation = offeredOperations(process.env).find((candidate) => candidate.id === name);
		if (!operation) return { content: [{ type: "text", text: `No tool named ${name}` }], isError: true };
		return await present(operation, await client.call(operation, args), args, options.inlineImages);
	} catch (error) {
		const text = error instanceof ChekError || error instanceof Error ? error.message : String(error);
		return { content: [{ type: "text", text }], isError: true };
	}
}
