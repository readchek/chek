import { chmod, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

/** A signed-in session saved by `chek-mcp login`. */
export interface SavedSession {
	url: string;
	token: string;
	userName: string;
}

/** Where the session lives. Only its owner can read it, like gh's and Codex's credentials. */
export function sessionPath(env: Record<string, string | undefined> = process.env): string {
	const base = env.XDG_CONFIG_HOME ?? join(homedir(), ".config");
	return join(base, "chek", "session.json");
}

export async function loadSession(): Promise<SavedSession | undefined> {
	try {
		return JSON.parse(await readFile(sessionPath(), "utf8")) as SavedSession;
	} catch {
		return undefined;
	}
}

export async function saveSession(session: SavedSession): Promise<string> {
	const path = sessionPath();
	await mkdir(dirname(path), { recursive: true, mode: 0o700 });
	await writeFile(path, `${JSON.stringify(session, null, 2)}\n`, { mode: 0o600 });
	// writeFile keeps the mode of a file that already exists.
	await chmod(path, 0o600);
	return path;
}

export async function deleteSession(): Promise<void> {
	await rm(sessionPath(), { force: true });
}
