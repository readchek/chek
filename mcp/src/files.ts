import { mkdir, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

/** Where files go when a call doesn't say. */
export function downloadsFolder(): string {
	return process.env.CHEK_DOWNLOADS ?? join(homedir(), "Downloads");
}

/** Writes a file, making the folders above it. */
export async function save(path: string, bytes: Uint8Array): Promise<void> {
	await mkdir(dirname(path), { recursive: true });
	await writeFile(path, bytes);
}
