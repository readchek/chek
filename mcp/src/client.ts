import { readFile } from "node:fs/promises";
import { basename } from "node:path";
import { loadSession } from "./session.ts";
import type { Operation } from "./spec.ts";

/** Where the server is and how to sign in to it. */
export interface Config {
	baseUrl: string;
	token?: string;
	name?: string;
	password?: string;
}

export const notSignedIn = "Not signed in to Chek. Run `npx -y @readchek/mcp login` in a terminal, then try again.";

export function normalizeUrl(url: string): string {
	const withScheme = /^https?:\/\//i.test(url) ? url : `https://${url}`;
	return withScheme.replace(/\/+$/, "");
}

/**
 * Reads the environment first, so CI and scripts can pass credentials, then
 * the session `chek-mcp login` saved.
 */
export async function readConfig(env: Record<string, string | undefined> = process.env): Promise<Config> {
	const saved = await loadSession();
	const envUrl = env.CHEK_URL ? normalizeUrl(env.CHEK_URL) : undefined;
	if (env.CHEK_TOKEN || (env.CHEK_NAME && env.CHEK_PASSWORD)) {
		const baseUrl = envUrl ?? saved?.url;
		if (!baseUrl) throw new Error("Set CHEK_URL along with CHEK_TOKEN or CHEK_NAME and CHEK_PASSWORD");
		return { baseUrl, token: env.CHEK_TOKEN, name: env.CHEK_NAME, password: env.CHEK_PASSWORD };
	}
	if (saved && (!envUrl || envUrl === saved.url)) return { baseUrl: saved.url, token: saved.token };
	throw new Error(notSignedIn);
}

/** A name that's safe to save a file as, with no folders in it. */
export function safeName(name: string): string {
	return name.replace(/[/\\?%*:|"<>\x00-\x1f]+/g, " ").trim().slice(0, 120) || "chek-export";
}

/**
 * The file name in a `Content-Disposition` header, as a plain name. A source
 * extension may choose it, and it's joined onto the downloads folder, so a
 * folder or `..` in it must not reach the path.
 */
function suggestedName(disposition: string): string | undefined {
	const raw = /filename\*?=(?:UTF-8'')?"?([^";]+)"?/i.exec(disposition)?.[1];
	if (!raw) return undefined;
	const name = basename(raw.replaceAll("\\", "/"));
	return name === "" || name === "." || name === ".." ? undefined : safeName(name);
}

/** A response from the server, with its body read as bytes. */
export interface Answer {
	status: number;
	mediaType: string;
	bytes: Uint8Array;
	fileName?: string;
}

export class ChekError extends Error {
	constructor(
		readonly status: number,
		readonly body: string,
	) {
		super(
			status === 401
				? `Chek answered 401: the session has ended. ${notSignedIn}`
				: `Chek answered ${status}: ${body || "(no body)"}`,
		);
	}
}

export async function signInWithPassword(
	baseUrl: string,
	name: string,
	password: string,
	device?: string,
): Promise<{ token: string; user: { name: string } }> {
	const response = await fetch(`${baseUrl}/api/v1/auth/sign-in`, {
		method: "POST",
		headers: { "content-type": "application/json" },
		body: JSON.stringify(device ? { name, password, device } : { name, password }),
	});
	if (!response.ok) {
		const body = await response.text();
		throw new Error(`Sign-in failed (${response.status}): ${body || response.statusText}`);
	}
	return (await response.json()) as { token: string; user: { name: string } };
}

/** Loads its config on first use, so the MCP server starts and lists tools before anyone signs in. */
export class ChekClient {
	private config: Promise<Config> | undefined;

	constructor(private readonly load: () => Promise<Config> = () => readConfig()) {}

	private currentConfig(): Promise<Config> {
		this.config ??= this.load().catch((error: unknown) => {
			// Try again on the next call, after the person has signed in.
			this.config = undefined;
			throw error;
		});
		return this.config;
	}

	private async signIn(config: Config): Promise<string> {
		if (!config.name || !config.password) throw new Error(notSignedIn);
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
			return fetch(new URL(path.replace(/^\/+/, ""), `${config.baseUrl}/`), { ...init, headers });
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

	/** Calls an operation with arguments named as its parameters, plus `body` or `bodyFile`. */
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
				// A library file's path keeps its slashes; every other segment is one value.
				const encoded = String(value).split("/").map(encodeURIComponent).join("/");
				path = path.replace(`{${parameter.name}}`, encoded);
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
			init.body = await readFile(args.bodyFile);
			init.headers = { "content-type": operation.body.mediaType };
		}
		return this.fetch(`${path}${search}`, init);
	}
}
