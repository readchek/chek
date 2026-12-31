import { closest, invalid } from "./errors.ts";
import type { Operation } from "./spec.ts";

/** The path parameter that names a file under a library's folder, so it keeps its slashes. */
const filePathParameter = "path";

/** The names an operation's arguments may have. */
export function argumentNames(operation: Operation): string[] {
	const names = operation.parameters.map((parameter) => parameter.name);
	if (operation.body?.kind === "json") names.push("body");
	if (operation.body?.kind === "file") names.push("bodyFile");
	if (operation.response === "image" || operation.response === "file") names.push("saveTo");
	return names;
}

function bodyProperties(operation: Operation): string[] {
	if (operation.body?.kind !== "json") return [];
	const properties = (operation.body.schema as { properties?: Record<string, unknown> }).properties;
	return properties ? Object.keys(properties) : [];
}

/**
 * Checks arguments before anything is sent, so a mistake comes back as one
 * message that names every problem, not as the server's answer to a request
 * the assistant didn't mean to make. Returns the arguments as an object.
 */
export function checkArguments(operation: Operation, raw: unknown): Record<string, unknown> {
	const describe = `Read them with describeOperation ${operation.id}.`;
	let value = raw ?? {};
	// Some clients send the arguments object as JSON text.
	if (typeof value === "string") {
		try {
			value = JSON.parse(value);
		} catch {
			throw invalid("arguments must be an object, and this text isn't JSON.", describe, operation.id);
		}
	}
	if (value === null || typeof value !== "object" || Array.isArray(value)) {
		throw invalid("arguments must be an object of the operation's arguments by name.", describe, operation.id);
	}
	const args = value as Record<string, unknown>;

	const allowed = argumentNames(operation);
	const problems: string[] = [];
	const inBody = bodyProperties(operation);
	for (const name of Object.keys(args)) {
		if (allowed.includes(name)) continue;
		if (inBody.includes(name)) {
			problems.push(`${name} belongs inside body`);
			continue;
		}
		const near = closest(name, allowed);
		problems.push(near.length > 0 ? `there's no argument ${name} (did you mean ${near.join(" or ")}?)` : `there's no argument ${name}`);
	}

	const present = (name: string) => args[name] !== undefined && args[name] !== null;
	const missing = operation.parameters.filter((parameter) => parameter.required && !present(parameter.name)).map((p) => p.name);
	if (operation.body?.kind === "json" && operation.body.required && !present("body")) missing.push("body");
	if (operation.body?.kind === "file" && !present("bodyFile")) missing.push("bodyFile");
	if (missing.length > 0) problems.push(`${missing.join(" and ")} ${missing.length > 1 ? "are" : "is"} required`);

	for (const parameter of operation.parameters) {
		if (!present(parameter.name)) continue;
		const given = args[parameter.name];
		if (parameter.in === "query") {
			const items = Array.isArray(given) ? given : [given];
			if (items.some((item) => item === null || typeof item === "object")) {
				problems.push(`${parameter.name} must be text, a number or true or false`);
			}
			continue;
		}
		if (typeof given !== "string" && typeof given !== "number") {
			problems.push(`${parameter.name} must be text or a number`);
			continue;
		}
		const text = String(given);
		// "." and ".." would be folded into the path and reach another operation.
		const segments = parameter.name === filePathParameter ? text.split("/") : [text];
		if (segments.some((segment) => segment === "" || segment === "." || segment === "..")) {
			problems.push(`${parameter.name} can't be empty, "." or ".."`);
		}
	}
	if (present("body") && operation.body?.kind === "json") {
		const body = args.body;
		const schemaType = (operation.body.schema as { type?: unknown }).type;
		if (schemaType === "object" && (typeof body !== "object" || Array.isArray(body))) {
			problems.push("body must be an object");
		}
	}
	for (const name of ["bodyFile", "saveTo"]) {
		if (allowed.includes(name) && present(name) && typeof args[name] !== "string") problems.push(`${name} must be a local file path`);
	}

	if (problems.length > 0) {
		throw invalid(
			`${operation.id}: ${problems.join("; ")}.`,
			`${operation.id} takes ${allowed.length > 0 ? allowed.join(", ") : "no arguments"}. ${describe}`,
			operation.id,
		);
	}
	return args;
}

/** A path parameter as it goes into the address. */
export function encodePathValue(name: string, value: unknown): string {
	const text = String(value);
	return name === filePathParameter ? text.split("/").map(encodeURIComponent).join("/") : encodeURIComponent(text);
}
