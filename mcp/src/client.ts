import { readFile } from "node:fs/promises";
import { basename } from "node:path";
import { encodePathValue } from "./arguments.ts";
import { hintFor, ToolFailure } from "./errors.ts";
import { loadSession } from "./session.ts";
import type { Operation } from "./spec.ts";

/** Where the server is and how to sign in to it. */
export interface Config {
	baseUrl: string;
	token?: string;
	name?: string;
	password?: string;
}

const signInHint = "Ask the person to run `npx -y @readchek/mcp login` in a terminal, then try again.";

/** How long one request may take, a whole file's download included. */
const requestTimeoutMs = 5 * 60_000;

/** Names and addresses that only exist on a home network, or this computer. */
function isAtHome(host: string): boolean {
	return (
		/^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.)[\d.]+$/.test(host) ||
		/\.(local|lan|home|internal|home\.arpa)$/i.test(host) ||
		/^[^.:[]+$/.test(host) ||
		/^\[(::1\]|f[cd]|fe[89ab])/i.test(host)
	);
}

/** What a Chek server says about itself before anyone signs in. */
interface ServerInfo {
	version: string;
	setupRequired: boolean;
}

/**
 * Finds the Chek server at an address as someone typed or pasted it: with or
 * without `https://`, and maybe with a page such as `/admin` on the end. Plain
 * http is only tried by itself for a server at home, since a password sent to
 * it can be read on the way.
 */
export async function findServer(entered: string): Promise<{ baseUrl: string; info: ServerInfo }> {
	const typed = entered.trim();
	const https = normalizeUrl(typed);
	if (!URL.canParse(https)) throw new Error(`${typed} isn't an address. Give one such as https://chek.example.com`);
	const bases = [https];
	if (https !== typed.replace(/\/+$/, "") && isAtHome(new URL(https).hostname)) bases.push(https.replace(/^https:/, "http:"));
	for (const base of [...bases, ...bases.map((base) => new URL(base).origin)]) {
		const response = await fetch(`${base}/api/v1/server`, { signal: AbortSignal.timeout(10_000) }).catch(() => undefined);
		const info = (await response?.json().catch(() => undefined)) as Partial<ServerInfo> | undefined;
		if (response?.ok && typeof info?.version === "string") {
			return { baseUrl: base, info: { version: info.version, setupRequired: info.setupRequired === true } };
		}
	}
	const tried = bases.length > 1 ? `${https} or over http` : https;
	const hint = /^https?:/i.test(typed) ? "" : ` If it's on plain http, give the address with http:// in front.`;
	throw new Error(`No Chek server answered at ${tried}.${hint}`);
}

export function normalizeUrl(url: string): string {
	const withScheme = /^https?:\/\//i.test(url) ? url : `https://${url}`;
	return withScheme.replace(/\/+$/, "");
}

/**
 * Reads the environment first, so CI and scripts can pass credentials, then
 * the session `chek-mcp login` saved.
 */
export async function readConfig(): Promise<Config> {
	const { env } = process;
	const saved = await loadSession();
	const envUrl = env.CHEK_URL ? normalizeUrl(env.CHEK_URL) : undefined;
	if (env.CHEK_TOKEN || (env.CHEK_NAME && env.CHEK_PASSWORD)) {
		const baseUrl = envUrl ?? saved?.url;
		if (!baseUrl) throw new Error("Set CHEK_URL along with CHEK_TOKEN or CHEK_NAME and CHEK_PASSWORD");
		return { baseUrl, token: env.CHEK_TOKEN, name: env.CHEK_NAME, password: env.CHEK_PASSWORD };
	}
	if (saved && (!envUrl || envUrl === saved.url)) return { baseUrl: saved.url, token: saved.token };
	throw new ToolFailure({ code: "not_signed_in", message: "Not signed in to Chek.", hint: signInHint });
}

/** A name that's safe to save a file as, with no folders in it. */
export function safeName(name: string): string {
	const plain = name.replace(/[/\\?%*:|"<>\x00-\x1f]+/g, " ").trim();
	return plain === "" || plain === "." || plain === ".." ? "chek-export" : shortened(plain);
}

/** File systems refuse names over 255 bytes, so a long one loses its end but keeps its extension. */
function shortened(name: string): string {
	const extension = /\.[A-Za-z0-9]{1,8}$/.exec(name)?.[0] ?? "";
	let stem = "";
	let bytes = extension.length;
	for (const letter of name.slice(0, name.length - extension.length)) {
		bytes += Buffer.byteLength(letter);
		if (bytes > 200) break;
		stem += letter;
	}
	return stem.trimEnd() + extension;
}

/**
 * The file name in a `Content-Disposition` header, as a plain name. A source
 * extension may choose it, and it's joined onto the downloads folder, so a
 * folder or `..` in it must not reach the path.
 */
function suggestedName(disposition: string): string | undefined {
	// `filename*` holds the full name, and `filename` one with letters outside ASCII replaced.
	const encoded = /filename\*=UTF-8''([^";\s]+)/i.exec(disposition)?.[1];
	const plain = /filename="?([^";]+)"?/i.exec(disposition)?.[1];
	const raw = (encoded && decoded(encoded)) || plain;
	if (!raw) return undefined;
	const name = basename(raw.replaceAll("\\", "/"));
	return name === "" || name === "." || name === ".." ? undefined : safeName(name);
}

function decoded(encoded: string): string | undefined {
	try {
		return decodeURIComponent(encoded);
	} catch {
		return undefined;
	}
}

/** A response from the server, with its body read as bytes. */
export interface Answer {
	status: number;
	mediaType: string;
	bytes: Uint8Array;
	fileName?: string;
}

/** The server refused a request. Carries the API's own `code` and `message`. */
export class ChekError extends ToolFailure {
	constructor(status: number, body: string) {
		let parsed: { code?: unknown; message?: unknown; [key: string]: unknown } = {};
		try {
			const value: unknown = JSON.parse(body);
			if (value !== null && typeof value === "object" && !Array.isArray(value)) parsed = value as typeof parsed;
		} catch {
			// Not every refusal is JSON, such as a proxy's error page.
		}
		const code = typeof parsed.code === "string" ? parsed.code : status === 401 ? "unauthorized" : `http_${status}`;
		const said = typeof parsed.message === "string" ? parsed.message : body.slice(0, 500) || "(no body)";
		const { code: _code, message: _message, ...details } = parsed;
		super({
			code,
			status,
			message: `Chek answered ${status}: ${said}`,
			...(Object.keys(details).length > 0 ? { details } : {}),
			...(status === 401 ? { hint: `The session has ended. ${signInHint}` } : {}),
		});
	}
}

/** Sends a request, turning a network failure into one that says which server couldn't be reached. */
async function request(url: URL, init: RequestInit): Promise<Response> {
	try {
		return await fetch(url, { ...init, signal: AbortSignal.timeout(requestTimeoutMs) });
	} catch (error) {
		const timedOut = error instanceof Error && error.name === "TimeoutError";
		throw new ToolFailure({
			code: timedOut ? "timed_out" : "unreachable",
			message: timedOut
				? `${url.origin} didn't answer within ${requestTimeoutMs / 60_000} minutes.`
				: `Couldn't reach the Chek server at ${url.origin}: ${error instanceof Error ? error.message : String(error)}`,
			hint: "Check that the server is running and that this computer can reach it. `npx -y @readchek/mcp whoami` shows the saved address.",
		});
	}
}

export async function signInWithPassword(
	baseUrl: string,
	name: string,
	password: string,
	device?: string,
): Promise<{ token: string; user: { name: string } }> {
	const response = await request(new URL(`${baseUrl}/api/v1/auth/sign-in`), {
		method: "POST",
		headers: { "content-type": "application/json" },
		body: JSON.stringify(device ? { name, password, device } : { name, password }),
	});
	if (!response.ok) {
		const body = await response.text();
		const refused = new ChekError(response.status, body).detail;
		throw new ToolFailure({
			...refused,
			message: `Sign-in failed. ${refused.message}`,
			hint: "Check the name and password, or the CHEK_NAME and CHEK_PASSWORD settings.",
		});
	}
	return (await response.json()) as { token: string; user: { name: string } };
}

/** Loads its config on first use, so the MCP server starts and lists tools before anyone signs in. */
export class ChekClient {
	private config: Promise<Config> | undefined;

	constructor(private readonly load: () => Promise<Config> = readConfig) {}

	private currentConfig(): Promise<Config> {
		this.config ??= this.load().catch((error: unknown) => {
			// Try again on the next call, after the person has signed in.
			this.config = undefined;
			throw error;
		});
		return this.config;
	}

	private async signIn(config: Config): Promise<string> {
		if (!config.name || !config.password) {
			throw new ToolFailure({ code: "not_signed_in", message: "Not signed in to Chek.", hint: signInHint });
		}
		const session = await signInWithPassword(config.baseUrl, config.name, config.password);
		config.token = session.token;
		return session.token;
	}

	/** Fetches a path on the server. Signs in again once when a password is set and the token expired. */
	async fetch(path: string, init: RequestInit = {}): Promise<Answer> {
		const config = await this.currentConfig();
		const send = async (token: string) => {
			const headers = new Headers(init.headers);
			headers.set("authorization", `Bearer ${token}`);
			return request(new URL(path.replace(/^\/+/, ""), `${config.baseUrl}/`), { ...init, headers });
		};
		let response = await send(config.token ?? (await this.signIn(config)));
		if (response.status === 401 && config.name && config.password) {
			response = await send(await this.signIn(config));
		}
		if (response.status === 401) {
			// A new login may have replaced the saved session since this process started.
			this.config = undefined;
		}
		const bytes = new Uint8Array(await response.arrayBuffer());
		if (!response.ok) throw new ChekError(response.status, new TextDecoder().decode(bytes));
		const disposition = response.headers.get("content-disposition") ?? "";
		return {
			status: response.status,
			mediaType: (response.headers.get("content-type") ?? "").split(";")[0]?.trim() ?? "",
			bytes,
			fileName: suggestedName(disposition),
		};
	}

	/** Reads a JSON answer. */
	async json<T>(path: string): Promise<T> {
		return JSON.parse(new TextDecoder().decode((await this.fetch(path)).bytes)) as T;
	}

	/**
	 * Calls an operation with arguments named as its parameters, plus `body` or
	 * `bodyFile`. `checkArguments` has already been through them.
	 */
	async call(operation: Operation, args: Record<string, unknown>): Promise<Answer> {
		let path = operation.path;
		const query = new URLSearchParams();
		for (const parameter of operation.parameters) {
			const value = args[parameter.name];
			if (value === undefined || value === null) {
				if (parameter.required) throw new Error(`${operation.id} needs ${parameter.name}`);
				continue;
			}
			if (parameter.in === "path") {
				path = path.replace(`{${parameter.name}}`, encodePathValue(parameter.name, value));
			} else if (Array.isArray(value)) {
				for (const item of value) query.append(parameter.name, String(item));
			} else {
				query.set(parameter.name, String(value));
			}
		}
		const search = query.size > 0 ? `?${query}` : "";

		const init: RequestInit = { method: operation.method };
		if (operation.body?.kind === "json" && args.body !== undefined) {
			init.body = JSON.stringify(args.body);
			init.headers = { "content-type": "application/json" };
		} else if (operation.body?.kind === "file") {
			if (typeof args.bodyFile !== "string") throw new Error(`${operation.id} needs bodyFile, a local file path`);
			try {
				init.body = await readFile(args.bodyFile);
			} catch (error) {
				throw new ToolFailure({
					code: "invalid_arguments",
					operationId: operation.id,
					message: `Couldn't read bodyFile ${args.bodyFile}: ${error instanceof Error ? error.message : String(error)}`,
					hint: "bodyFile is a path on the computer this MCP server runs on.",
				});
			}
			init.headers = { "content-type": operation.body.mediaType };
		}
		try {
			return await this.fetch(`${path}${search}`, init);
		} catch (error) {
			if (error instanceof ChekError) {
				throw new ToolFailure({
					...error.detail,
					operationId: operation.id,
					hint: error.detail.hint ?? hintFor(error.detail.code, operation.id),
				});
			}
			throw error;
		}
	}
}
