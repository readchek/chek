import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createServer } from "node:http";
import { hostname } from "node:os";
import { createInterface, type Interface } from "node:readline/promises";
import { findServer, signInWithPassword } from "./client.ts";
import { deleteSession, loadSession, saveSession } from "./session.ts";

const device = `chek-mcp on ${hostname().replace(/\.local$/, "")}`;

// One reader for the whole login, since a second one would miss lines the
// first had already buffered from piped input.
let prompt: Interface | undefined;
let pipedLines: AsyncIterator<string> | undefined;

async function ask(question: string): Promise<string> {
	prompt ??= createInterface({ input: process.stdin, output: process.stderr });
	if (process.stdin.isTTY) return (await prompt.question(question)).trim();
	// Piped input can arrive all at once; the iterator keeps lines no question has asked for yet.
	process.stderr.write(question);
	pipedLines ??= prompt[Symbol.asyncIterator]();
	const line = await pipedLines.next();
	process.stderr.write("\n");
	return line.done ? "" : line.value.trim();
}

function closePrompt(): void {
	prompt?.close();
	prompt = undefined;
	pipedLines = undefined;
}

/** Reads a password without echoing it. */
async function askHidden(question: string): Promise<string> {
	const stdin = process.stdin;
	if (!stdin.isTTY) return ask(question);
	// A terminal holds nothing unread here, so the line reader can go.
	closePrompt();
	process.stderr.write(question);
	stdin.setRawMode(true);
	stdin.resume();
	return new Promise((resolve, reject) => {
		let value = "";
		const onData = (chunk: Buffer) => {
			for (const char of chunk.toString("utf8")) {
				if (char === "\r" || char === "\n" || char === "\u0004") {
					finish();
					resolve(value);
					return;
				}
				if (char === "\u0003") {
					finish();
					reject(new Error("Cancelled"));
					return;
				}
				if (char === "\u007f" || char === "\b") value = value.slice(0, -1);
				else value += char;
			}
		};
		const finish = () => {
			stdin.off("data", onData);
			stdin.setRawMode(false);
			stdin.pause();
			process.stderr.write("\n");
		};
		stdin.on("data", onData);
	});
}

function openBrowser(url: string): void {
	const [command, ...args] =
		process.platform === "darwin"
			? ["open", url]
			: process.platform === "win32"
				? ["cmd", "/c", "start", "", url]
				: ["xdg-open", url];
	spawn(command as string, args, { stdio: "ignore", detached: true }).on("error", () => {}).unref();
}

const base64url = (bytes: Buffer) => bytes.toString("base64url");

/**
 * Signs in through one of the server's OpenID Connect providers. The browser
 * comes back to a one-off listener on 127.0.0.1 with a code that only this
 * process's PKCE verifier can trade for a session (RFC 8252).
 */
async function signInWithProvider(baseUrl: string, providerId: string): Promise<{ token: string; user: { name: string } }> {
	const verifier = base64url(randomBytes(32));
	const challenge = base64url(createHash("sha256").update(verifier).digest());
	// Carried in the return address, so only the browser sent there can answer.
	const state = base64url(randomBytes(32));

	let deliver: (params: URLSearchParams) => void = () => {};
	const returned = new Promise<URLSearchParams>((resolve) => {
		deliver = resolve;
	});
	const listener = createServer((request, response) => {
		// Anything on this computer can ask for an address that can't be read.
		const target = request.url ?? "/";
		const url = new URL(URL.canParse(target, "http://127.0.0.1") ? target : "/", "http://127.0.0.1");
		if (url.pathname !== "/callback" || url.searchParams.get("state") !== state) {
			response.writeHead(404).end();
			return;
		}
		const failed = url.searchParams.has("error");
		response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
		response.end(
			`<!doctype html><meta charset="utf-8"><title>Chek</title><body style="font:16px system-ui;padding:3em;text-align:center">` +
				(failed ? "Sign-in failed. Go back to the terminal for details." : "Signed in to Chek. You can close this tab.") +
				"</body>",
		);
		deliver(url.searchParams);
	});
	await new Promise<void>((resolve) => listener.listen(0, "127.0.0.1", resolve));
	const address = listener.address();
	const port = typeof address === "object" && address ? address.port : 0;
	const redirectUri = `http://127.0.0.1:${port}/callback?state=${state}`;

	try {
		const authorize = await fetch(`${baseUrl}/api/v1/auth/providers/${encodeURIComponent(providerId)}/authorize`, {
			method: "POST",
			headers: { "content-type": "application/json" },
			body: JSON.stringify({ redirectUri, codeChallenge: challenge }),
		});
		if (!authorize.ok) {
			const body = await authorize.text();
			if (authorize.status === 400 && body.includes("redirectUri")) {
				throw new Error(
					"This Chek server doesn't accept sign-in from the command line yet. Update the server, " +
						"or sign in with a name and password.",
				);
			}
			throw new Error(`Couldn't start sign-in (${authorize.status}): ${body}`);
		}
		const { url } = (await authorize.json()) as { url: string };
		console.error(`Opening your browser to sign in. If it doesn't open, go to:\n${url}\n`);
		openBrowser(url);

		const timeout = new Promise<never>((_, reject) =>
			setTimeout(() => reject(new Error("Sign-in timed out after 10 minutes")), 10 * 60_000).unref(),
		);
		const params = await Promise.race([returned, timeout]);
		const error = params.get("error");
		if (error) throw new Error(`Sign-in failed: ${params.get("error_description") ?? error}`);
		const code = params.get("code");
		if (!code) throw new Error("Sign-in failed: the browser came back without a code");

		const exchange = await fetch(`${baseUrl}/api/v1/auth/exchange`, {
			method: "POST",
			headers: { "content-type": "application/json" },
			body: JSON.stringify({ code, codeVerifier: verifier, device }),
		});
		if (!exchange.ok) throw new Error(`Sign-in failed (${exchange.status}): ${await exchange.text()}`);
		const session = (await exchange.json()) as { token?: string; user: { name: string } };
		if (!session.token) throw new Error("Sign-in failed: the server returned no session");
		return { token: session.token, user: session.user };
	} finally {
		listener.close();
	}
}

export interface LoginOptions {
	url?: string;
	/** Sign in with this provider id instead of asking. */
	provider?: string;
	/** Use a name and password even when the server has providers. */
	password?: boolean;
}

export async function login(options: LoginOptions): Promise<void> {
	const saved = await loadSession();
	const entered = options.url ?? process.env.CHEK_URL ?? (await ask(`Chek server${saved ? ` (${saved.url})` : ""}: `));
	if (!entered && !saved) throw new Error("Give the address of your Chek server");
	const { baseUrl, info } = await findServer(entered || saved?.url || "");
	if (info.setupRequired) {
		throw new Error(`The server at ${baseUrl} has no accounts yet. Open ${baseUrl}/admin in a browser to set it up, then sign in.`);
	}

	let provider = options.provider;
	if (!provider && !options.password) {
		const listed = await fetch(`${baseUrl}/api/v1/auth/providers`)
			.then(async (response) => (response.ok ? ((await response.json()) as { items: { id: string; name: string }[] }).items : []))
			.catch(() => []);
		if (listed.length > 0) {
			console.error("How do you sign in?");
			console.error("  1. Name and password");
			listed.forEach((item, index) => console.error(`  ${index + 2}. ${item.name}`));
			const choice = Number.parseInt(await ask("Choose: "), 10);
			provider = choice >= 2 ? listed[choice - 2]?.id : undefined;
		}
	}

	let session: { token: string; user: { name: string } };
	try {
		session = provider
			? await signInWithProvider(baseUrl, provider)
			: await signInWithPassword(baseUrl, await ask("Name: "), await askHidden("Password: "), device);
	} finally {
		closePrompt();
	}

	const path = await saveSession({ url: baseUrl, token: session.token, userName: session.user.name });
	console.error(`Signed in to ${baseUrl} as ${session.user.name}. Session saved to ${path}.`);
}

export async function logout(): Promise<void> {
	const saved = await loadSession();
	if (!saved) {
		console.error("Not signed in.");
		return;
	}
	// End the session on the server too, so the token stops working everywhere.
	await fetch(`${saved.url}/api/v1/auth/sign-out`, {
		method: "POST",
		headers: { authorization: `Bearer ${saved.token}` },
	}).catch(() => undefined);
	await deleteSession();
	console.error(`Signed out of ${saved.url}.`);
}
