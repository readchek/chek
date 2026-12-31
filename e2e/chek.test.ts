// What a new user depends on, checked against the real server and the web app
// it bundles, in a real browser. The server's own tests stop at the API and
// the web app's use a made-up server, so only this notices when the two stop
// fitting together. Keep it to the paths where that would lose someone their
// library or their place.

import { Database } from "bun:sqlite";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type Browser, type Page, chromium } from "playwright-core";
import { GRAYS, READABLE, writeLibrary } from "./files.ts";
import {
	type Server,
	type Session,
	SETUP_TOKEN,
	publications,
	scanned,
	start,
	until,
} from "./server.ts";
import { kept } from "./snapshot.ts";
import { web } from "./web.ts";

type Progress = { revision: number; locator: { locations: { position: number } } | null };

let browser: Browser;
let data: string;
let books: string;
let server: Server | undefined;

beforeAll(async () => {
	// CI's Chrome, or the one CHROME_PATH names.
	const executablePath = process.env.CHROME_PATH;
	browser = await chromium.launch(executablePath ? { executablePath } : { channel: "chrome" });
});
afterAll(() => browser?.close());

beforeEach(async () => {
	data = await mkdtemp(join(tmpdir(), "chek-e2e-"));
	books = join(data, "books");
	await writeLibrary(books);
});
afterEach(async () => {
	await server?.stop();
	server = undefined;
	await rm(data, { recursive: true });
});

/** A page in a browser of its own, as another device would have. */
async function device(): Promise<Page> {
	const context = await browser.newContext({
		// Taller than wide, so comics show one page at a time.
		viewport: { width: 700, height: 900 },
		reducedMotion: "reduce",
	});
	context.setDefaultTimeout(10_000);
	return context.newPage();
}

async function signIn(page: Page, { name, password }: { name: string; password: string }) {
	await page.goto(server!.url);
	await page.getByRole("textbox", { name: "Name" }).fill(name);
	await page.getByRole("textbox", { name: "Password" }).fill(password);
	await page.getByRole("button", { name: "Sign in" }).click();
	await page.getByRole("heading", { name: "Reading Now" }).waitFor();
}

/** Waits until the comic reader is on `number`, with that page's own picture drawn. */
async function comicPage(page: Page, number: number) {
	await page.getByText(`Page ${number} of 5`, { exact: true }).first().waitFor({ state: "attached" });
	await page.waitForFunction(
		(gray) =>
			[...document.querySelectorAll("img")].some((image) => {
				const box = image.getBoundingClientRect();
				const middle = box.x + box.width / 2;
				if (!image.naturalWidth || box.width < 100 || middle < 0 || middle > innerWidth) return false;
				const canvas = new OffscreenCanvas(1, 1).getContext("2d")!;
				canvas.drawImage(image, 0, 0, 1, 1);
				return Math.abs(canvas.getImageData(0, 0, 1, 1).data[0]! - gray) < 5;
			}),
		GRAYS[number - 1]!,
	);
}

/** Waits until the book reader is in `chapter`, on its page `number` if given, with its text drawn. */
async function bookPage(page: Page, chapter: string, number?: number) {
	await page
		.getByText(new RegExp(`^${chapter} · Page ${number ?? "\\d+"} of \\d+$`))
		.first()
		.waitFor({ state: "attached" });
	await until(`the text of ${chapter}`, async () => {
		for (const frame of page.frames().slice(1)) {
			if (await frame.getByText("The ferry left the harbor").first().isVisible()) return true;
		}
		return false;
	});
}

const progress = (token: string, id: number) =>
	server!.api<Progress>(`/api/v1/publications/${id}/progress`, { token });

test("a new server is set up, reads a folder, and keeps places through a restart", async () => {
	server = await start(data, web);
	const mira = { name: "Mira", password: "harbor-lamps" };

	const setup = await device();
	await setup.goto(`${server.url}/admin`);
	await setup.getByRole("textbox", { name: "Setup token" }).fill(SETUP_TOKEN);
	await setup.getByRole("textbox", { name: "Your name" }).fill(mira.name);
	await setup.getByRole("textbox", { name: "Password", exact: true }).fill(mira.password);
	await setup.getByRole("textbox", { name: "Password again" }).fill(mira.password);
	await setup.getByRole("button", { name: "Create admin account" }).click();
	await setup.getByRole("textbox", { name: "Folder" }).fill(books);
	await setup.getByRole("textbox", { name: "Name" }).fill("Shelf");
	await setup.getByRole("button", { name: "Add library" }).click();
	await setup.getByText("Scanned just now").waitFor();

	// The damaged files don't fail the scan or hide the good ones.
	const { token } = await server.api<Session>("/api/v1/auth/sign-in", {
		body: { ...mira, device: "Check" },
	});
	const { items, comic, book } = await publications(server, token, 1);
	expect(items).toHaveLength(READABLE);
	expect(comic?.pageCount).toBe(5);

	const page = await device();
	await signIn(page, mira);
	await page.getByRole("link", { name: /Harbor Lights 01/ }).first().click();
	await comicPage(page, 1);
	for (const next of [2, 3]) {
		await page.keyboard.press("ArrowRight");
		await comicPage(page, next);
	}
	await until("page 3 to be saved", async () => {
		return (await progress(token, comic!.id)).locator?.locations.position === 3;
	});
	await page.keyboard.press("Escape");

	await page.getByRole("link", { name: /The Long Ferry/ }).first().click();
	await bookPage(page, "Crossing 1", 1);
	await page.keyboard.press("ArrowRight");
	await bookPage(page, "Crossing 1", 2);
	const reading = page.url();
	await until("the book's second page to be saved", async () => {
		return ((await progress(token, book!.id)).locator?.locations.position ?? 0) > 1;
	});

	await server.stop();
	server = await start(data, web, server.port);

	// The same browser is still signed in and in the same place.
	await page.goto(reading);
	await bookPage(page, "Crossing 1", 2);
	// Another one picks up where the first left off.
	const other = await device();
	await signIn(other, mira);
	await other.getByRole("link", { name: /Harbor Lights 01/ }).first().click();
	await comicPage(other, 3);

	// An assistant sees the same place.
	const answer = await server.api<{ result: { isError?: boolean; content: { text: string }[] } }>(
		"/mcp",
		{
			token,
			body: {
				jsonrpc: "2.0",
				id: 1,
				method: "tools/call",
				params: {
					name: "callOperation",
					arguments: { operationId: "getProgress", arguments: { publicationId: comic!.id } },
				},
			},
		},
	);
	expect(answer.result.isError ?? false).toBe(false);
	const place = JSON.parse(answer.result.content[0]!.text) as Progress;
	expect(place.locator?.locations.position).toBe(3);
});

test("a server upgraded from 0.6.0 keeps its accounts, books and places", async () => {
	const path = join(data, "chek.db");
	const fixture = Bun.file(join(import.meta.dir, "fixtures/0.6.0.db.gz"));
	await Bun.write(path, Bun.gunzipSync(await fixture.bytes()));
	// The library was somewhere else when the snapshot was made. Forgetting
	// its last scan shows when the new server's own has finished.
	const db = new Database(path);
	db.run("UPDATE library SET root_path = ?, scanned_at = NULL", [books]);
	const before = db.query<{ id: number }, []>("SELECT id FROM publication ORDER BY id").all();
	db.close();

	server = await start(data, web);
	const theo = await server.api<Session>("/api/v1/auth/sign-in", {
		body: { ...kept.reader, device: "Check" },
	});
	await scanned(server, theo.token, 1);
	const { items, book } = await publications(server, theo.token, 1);
	expect(items.map((item) => item.id).sort()).toEqual(before.map((row) => row.id));
	expect(await progress(theo.token, book!.id)).toMatchObject({ revision: 1, locator: kept.book });
	const annotations = await server.api<{ items: { note: string }[] }>(
		`/api/v1/publications/${book!.id}/annotations`,
		{ token: theo.token },
	);
	expect(annotations.items.map((item) => item.note)).toEqual([kept.note]);

	const reading = await device();
	await signIn(reading, kept.reader);
	await reading.getByRole("link", { name: /The Long Ferry/ }).first().click();
	await bookPage(reading, "Crossing 2");

	const page = await device();
	await signIn(page, kept.admin);
	await page.getByRole("link", { name: /Harbor Lights 01/ }).first().click();
	await comicPage(page, 4);
	// Reading on saves over the old place.
	await page.keyboard.press("ArrowRight");
	await comicPage(page, 5);
});
