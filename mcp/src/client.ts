import type { Operation } from "./spec.ts";

/** Where the server is and who to sign in as, read from the environment. */
export interface Config {
	baseUrl: string;
	token?: string;
	name?: string;
	password?: string;
}

export function readConfig(env: Record<string, string | undefined> = process.env): Config {
	const baseUrl = env.CHEK_URL?.replace(/\/+$/, "");
	if (!baseUrl) throw new Error("Set CHEK_URL to your Chek server, such as https://chek.example.com");
	return { baseUrl, token: env.CHEK_TOKEN, name: env.CHEK_NAME, password: env.CHEK_PASSWORD };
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
		super(`Chek answered ${status}: ${body || "(no body)"}`);
	}
}

export class ChekClient {
	private token: string | undefined;

	constructor(readonly config: Config) {
		this.token = config.token;
	}

	private async signIn(): Promise<string> {
		const { name, password } = this.config;
		if (!name || !password) {
			throw new Error("Set CHEK_TOKEN, or CHEK_NAME and CHEK_PASSWORD, to sign in to Chek");
		}
		const response = await fetch(`${this.config.baseUrl}/api/v1/auth/sign-in`, {
			method: "POST",
			headers: { "content-type": "application/json" },
			body: JSON.stringify({ name, password }),
		});
		if (!response.ok) throw new ChekError(response.status, await response.text());
		const session = (await response.json()) as { token: string };
		this.token = session.token;
		return session.token;
	}

	/** Fetches a path on the server, signing in first if needed and once more if the token expired. */
	async fetch(path: string, init: RequestInit = {}): Promise<Answer> {
		const send = async (token: string) => {
			const headers = new Headers(init.headers);
			headers.set("authorization", `Bearer ${token}`);
			return fetch(new URL(path.replace(/^\/+/, ""), `${this.config.baseUrl}/`), { ...init, headers });
		};
		let response = await send(this.token ?? (await this.signIn()));
		if (response.status === 401 && this.config.name && this.config.password) {
			response = await send(await this.signIn());
		}
		const bytes = new Uint8Array(await response.arrayBuffer());
		if (!response.ok) throw new ChekError(response.status, new TextDecoder().decode(bytes));
		const disposition = response.headers.get("content-disposition") ?? "";
		return {
			status: response.status,
			mediaType: (response.headers.get("content-type") ?? "").split(";")[0]?.trim() ?? "",
			bytes,
			fileName: /filename\*?=(?:UTF-8'')?"?([^";]+)"?/i.exec(disposition)?.[1],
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
			init.body = await Bun.file(args.bodyFile).bytes();
			init.headers = { "content-type": operation.body.mediaType };
		}
		return this.fetch(`${path.slice(1)}${search}`, init);
	}
}
