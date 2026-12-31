// Starts the real server, the way a person would run it.

import { createServer } from "node:net";
import { join, resolve } from "node:path";

export const SETUP_TOKEN = "an-end-to-end-setup-token-for-checks";

export type Session = { token: string };
export type Publication = { id: number; title: string; format: string; pageCount: number | null };

export type Server = {
	port: number;
	url: string;
	/**
	 * Asks the API, as `token`'s account when there is one, and fails on any
	 * error. A `body` makes it a POST unless `method` says otherwise.
	 */
	api<T>(path: string, options?: { token?: string; method?: string; body?: unknown }): Promise<T>;
	/** Stops it as Docker does, and waits until it has gone. */
	stop(): Promise<void>;
};

const binary = resolve(process.env.CHEK_SERVER ?? join(import.meta.dir, "../target/debug/chek-server"));

/** Starts Chek on `data`. Give `port` to come back at the same address. */
export async function start(data: string, web = "", port?: number): Promise<Server> {
	port ??= await freePort();
	const log = join(data, "server.log");
	const child = Bun.spawn([binary], {
		cwd: data,
		env: {
			PATH: process.env.PATH,
			CHEK_BIND: `127.0.0.1:${port}`,
			CHEK_DATA_DIR: data,
			CHEK_WEB_DIR: web,
			CHEK_SETUP_TOKEN: SETUP_TOKEN,
		},
		stdout: Bun.file(log),
		stderr: Bun.file(log),
	});
	const url = `http://127.0.0.1:${port}`;
	const deadline = Date.now() + 20_000;
	while (!(await fetch(`${url}/health`).then((r) => r.ok, () => false))) {
		if (child.exitCode !== null || Date.now() > deadline) {
			child.kill("SIGKILL");
			throw new Error(`The server didn't start:\n${await Bun.file(log).text()}`);
		}
		await Bun.sleep(50);
	}
	return {
		port,
		url,
		async api(path, { token, body, method = body === undefined ? "GET" : "POST" } = {}) {
			const response = await fetch(url + path, {
				method,
				headers: {
					...(token && { authorization: `Bearer ${token}` }),
					...(body !== undefined && { "content-type": "application/json" }),
				},
				body: body === undefined ? undefined : JSON.stringify(body),
			});
			const text = await response.text();
			if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text}`);
			return text ? JSON.parse(text) : undefined;
		},
		async stop() {
			child.kill("SIGTERM");
			await child.exited;
		},
	};
}

/** Waits until `check` returns something, asking again while it doesn't. */
export async function until<T>(what: string, check: () => Promise<T | undefined | false>): Promise<T> {
	const deadline = Date.now() + 15_000;
	for (;;) {
		const found = await check();
		if (found !== undefined && found !== false) return found;
		if (Date.now() > deadline) throw new Error(`Waited 15 seconds for ${what}.`);
		await Bun.sleep(50);
	}
}

/** Waits for a library's scan to end, and fails if the scan did. */
export async function scanned(server: Server, token: string, library: number) {
	type Scan = { status: string; error: string | null; finishedAt: string | null };
	const scan = await until("the scan to finish", async () => {
		const found = await server.api<{ scan: Scan }>(`/api/v1/libraries/${library}`, { token });
		return found.scan.status !== "scanning" && found.scan.finishedAt !== null && found.scan;
	});
	if (scan.status === "failed") throw new Error(`The scan failed: ${scan.error}`);
}

/** Everything in a library, with its comic and its book. */
export async function publications(server: Server, token: string, library: number) {
	const { items } = await server.api<{ items: Publication[] }>(
		`/api/v1/libraries/${library}/publications`,
		{ token },
	);
	return {
		items,
		comic: items.find((item) => item.format === "cbz"),
		book: items.find((item) => item.format === "epub"),
	};
}

function freePort(): Promise<number> {
	return new Promise((done, fail) => {
		const probe = createServer().once("error", fail);
		probe.listen(0, "127.0.0.1", () => {
			const { port } = probe.address() as { port: number };
			probe.close(() => done(port));
		});
	});
}
