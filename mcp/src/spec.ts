import { parse } from "yaml";
import specText from "../../openapi.yaml" with { type: "text" };

/** JSON Schema as it appears in openapi.yaml, after `$ref`s are inlined. */
export type Schema = Record<string, unknown>;

/** How a successful answer comes back, which decides how a tool returns it. */
export type ResponseKind = "json" | "image" | "file" | "empty";

export interface Parameter {
	name: string;
	in: "path" | "query";
	required: boolean;
	schema: Schema;
	description?: string;
}

export interface Operation {
	id: string;
	method: string;
	path: string;
	tag: string;
	summary: string;
	description: string;
	parameters: Parameter[];
	/** JSON body schema, or `"file"` when the body is a file's raw bytes. */
	body?: { kind: "json"; schema: Schema; required: boolean } | { kind: "file"; mediaType: string };
	response: ResponseKind;
}

// Routes that only make sense in a browser, plus OPDS, which repeats the
// catalog for other reader apps.
const skippedOperations = new Set(["verificationPage", "signInCallback"]);
const skippedTags = new Set(["OPDS", "MCP"]);

const spec = parse(specText) as {
	info: { version: string };
	paths: Record<string, Record<string, unknown>>;
};

export const apiVersion = spec.info.version;

function resolvePointer(ref: string): unknown {
	if (!ref.startsWith("#/")) throw new Error(`openapi.yaml: external $ref ${ref} isn't supported`);
	let node: unknown = spec;
	for (const part of ref.slice(2).split("/")) {
		node = (node as Record<string, unknown>)[part.replaceAll("~1", "/").replaceAll("~0", "~")];
	}
	return node;
}

/** Inlines every `$ref`, so MCP clients that don't follow references still see whole schemas. */
function inline(node: unknown, open: readonly string[] = []): unknown {
	if (Array.isArray(node)) return node.map((item) => inline(item, open));
	if (node === null || typeof node !== "object") return node;
	const object = node as Record<string, unknown>;
	if (typeof object.$ref === "string") {
		const ref = object.$ref;
		// A schema that contains itself is cut at the second level.
		if (open.includes(ref)) return { description: `Recursive ${ref.split("/").pop()}` };
		return inline(resolvePointer(ref), [...open, ref]);
	}
	const out: Record<string, unknown> = {};
	for (const [key, value] of Object.entries(object)) {
		if (key === "example" || key === "examples") continue;
		out[key] = inline(value, open);
	}
	return out;
}

function responseKind(responses: Record<string, { content?: Record<string, unknown> }>): ResponseKind {
	const success = Object.entries(responses).filter(([code]) => code.startsWith("2"));
	const types = success.flatMap(([, response]) => Object.keys(response.content ?? {}));
	if (types.length === 0) return "empty";
	if (types.includes("application/json")) return "json";
	if (types.every((type) => type.startsWith("image/"))) return "image";
	return "file";
}

function readOperations(): Operation[] {
	const operations: Operation[] = [];
	for (const [path, rawItem] of Object.entries(spec.paths)) {
		const item = inline(rawItem) as Record<string, unknown>;
		const shared = (item.parameters ?? []) as Parameter[];
		for (const [method, rawOperation] of Object.entries(item)) {
			if (method === "parameters" || method === "summary" || method === "description") continue;
			const operation = rawOperation as {
				operationId: string;
				tags?: string[];
				summary?: string;
				description?: string;
				parameters?: Parameter[];
				requestBody?: { required?: boolean; content: Record<string, { schema: Schema }> };
				responses: Record<string, { content?: Record<string, unknown> }>;
			};
			const tag = operation.tags?.[0] ?? "";
			if (skippedOperations.has(operation.operationId) || skippedTags.has(tag)) continue;

			// Operation parameters override path-level ones with the same name.
			const byName = new Map<string, Parameter>();
			for (const parameter of [...shared, ...(operation.parameters ?? [])]) {
				if (parameter.in === "path" || parameter.in === "query") byName.set(parameter.name, parameter);
			}

			let body: Operation["body"];
			const content = operation.requestBody?.content;
			if (content) {
				const json = content["application/json"];
				body = json
					? { kind: "json", schema: json.schema, required: operation.requestBody?.required ?? false }
					: { kind: "file", mediaType: Object.keys(content)[0] ?? "application/octet-stream" };
			}

			operations.push({
				id: operation.operationId,
				method: method.toUpperCase(),
				path,
				tag,
				summary: operation.summary ?? operation.operationId,
				description: operation.description ?? "",
				parameters: [...byName.values()],
				body,
				response: responseKind(operation.responses),
			});
		}
	}
	return operations;
}

export const operations = readOperations();
