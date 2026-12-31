// Makes fixtures/<version>.db.gz: the database an older server leaves behind,
// for the upgrade check. Run it with that version's own server:
//
//     git worktree add /tmp/chek-old 0.6.0
//     cargo build --locked -p chek-server --manifest-path /tmp/chek-old/Cargo.toml
//     CHEK_SERVER=/tmp/chek-old/target/debug/chek-server bun snapshot.ts

import { Database } from "bun:sqlite";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { READABLE, writeLibrary } from "./files.ts";
import { type Session, SETUP_TOKEN, publications, scanned, start } from "./server.ts";

/** What the snapshot holds, for the check to look for after the upgrade. */
export const kept = {
	admin: { name: "Mira", password: "harbor-lamps" },
	reader: { name: "Theo", password: "ferry-crossing" },
	comic: {
		href: "pages/4",
		type: "image/png",
		locations: { progression: 0, position: 4, totalProgression: 0.6 },
	},
	book: {
		href: "c2.xhtml",
		type: "application/xhtml+xml",
		title: "Crossing 2",
		locations: { progression: 0.5, position: 7, totalProgression: 0.5 },
	},
	note: "Nobody waved",
};

if (import.meta.main) {
	const data = await mkdtemp(join(tmpdir(), "chek-snapshot-"));
	const books = join(data, "books");
	await writeLibrary(books);
	const server = await start(data);
	try {
		const { version } = await server.api<{ version: string }>("/api/v1/server");
		const { token } = await server.api<Session>("/api/v1/setup", {
			body: { setupToken: SETUP_TOKEN, ...kept.admin },
		});
		const library = await server.api<{ id: number }>("/api/v1/libraries", {
			token,
			body: { name: "Shelf", path: books },
		});
		await scanned(server, token, library.id);
		const { comic, book } = await publications(server, token, library.id);
		if (!comic || !book) throw new Error(`The scan didn't find all ${READABLE} books.`);
		await server.api("/api/v1/users", {
			token,
			body: { ...kept.reader, role: "reader", libraryIds: [library.id] },
		});
		const reader = await server.api<Session>("/api/v1/auth/sign-in", {
			body: { ...kept.reader, device: "Snapshot" },
		});
		for (const [id, as, locator] of [
			[comic.id, token, kept.comic],
			[book.id, reader.token, kept.book],
		] as const) {
			await server.api(`/api/v1/publications/${id}/progress`, {
				token: as,
				method: "PUT",
				body: { expectedRevision: 0, locator },
			});
		}
		await server.api(`/api/v1/publications/${book.id}/annotations`, {
			token: reader.token,
			body: { kind: "bookmark", locator: kept.book, note: kept.note },
		});
		await server.stop();

		const path = join(data, "chek.db");
		const db = new Database(path);
		db.run("PRAGMA wal_checkpoint(TRUNCATE)");
		db.close();
		const fixture = join(import.meta.dir, `fixtures/${version}.db.gz`);
		await Bun.write(fixture, Bun.gzipSync(await Bun.file(path).bytes()));
		console.log(`Wrote ${fixture}`);
	} finally {
		await server.stop();
		await rm(data, { recursive: true });
	}
}
