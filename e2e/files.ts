// The library the checks read: small books made here, so nothing
// copyrighted is committed, beside files that are damaged on purpose.

import { mkdir } from "node:fs/promises";
import { dirname, join } from "node:path";
import { crc32, deflateSync } from "node:zlib";
import { strToU8, zipSync } from "fflate";

/** How many books and comics `writeLibrary` makes that Chek can read. */
export const READABLE = 2;

/** The shade of each of the comic's pages, so a check can tell which one is drawn. */
export const GRAYS = [40, 80, 120, 160, 200];

/** Writes the library into `folder`. */
export async function writeLibrary(folder: string) {
	const comic = zipSync(
		Object.fromEntries(GRAYS.map((gray, i) => [`${i + 1}.png`, png(gray)])),
	);
	const files: Record<string, Uint8Array | string> = {
		"Harbor Lights/Harbor Lights 01.cbz": comic,
		"The Long Ferry/The Long Ferry.epub": epub("The Long Ferry", 3),
		// Cut off part-way, as an interrupted copy leaves it.
		"Broken/Cut Short 01.cbz": comic.slice(0, comic.length / 2),
		"Broken/Not A Zip.epub": "this was never a book",
		"Broken/Empty.cbz": "",
		"Broken/Empty.pdf": "",
	};
	for (const [name, data] of Object.entries(files)) {
		const path = join(folder, name);
		await mkdir(dirname(path), { recursive: true });
		await Bun.write(path, data);
	}
}

/** A page of one shade of gray, shaped like a comic's. */
function png(gray: number): Uint8Array {
	const width = 200;
	const height = 300;
	const chunk = (type: string, data: Uint8Array) => {
		const body = Buffer.concat([Buffer.from(type), data]);
		const out = Buffer.alloc(body.length + 8);
		out.writeUInt32BE(data.length, 0);
		body.copy(out, 4);
		out.writeUInt32BE(crc32(body), body.length + 4);
		return out;
	};
	const header = Buffer.alloc(13);
	header.writeUInt32BE(width, 0);
	header.writeUInt32BE(height, 4);
	header[8] = 8; // Bits in each sample; the color type after it is 0, gray.
	const rows = Buffer.alloc((width + 1) * height, gray);
	for (let row = 0; row < height; row++) rows[row * (width + 1)] = 0;
	return Buffer.concat([
		Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
		chunk("IHDR", header),
		chunk("IDAT", deflateSync(rows)),
		chunk("IEND", new Uint8Array()),
	]);
}

/** A book whose chapters each fill several screens. */
function epub(title: string, chapters: number): Uint8Array {
	const numbers = Array.from({ length: chapters }, (_, i) => i + 1);
	const page = (heading: string, body: string) =>
		`<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title>${heading}</title></head><body>${body}</body></html>`;
	const text = "<p>The ferry left the harbor before the lamps were out, and nobody waved.</p>";
	const files: Record<string, string> = {
		"META-INF/container.xml": `<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="book.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>`,
		"book.opf": `<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:identifier id="id">urn:chek:e2e:ferry</dc:identifier><dc:title>${title}</dc:title>
<dc:creator>Chek</dc:creator><dc:language>en</dc:language>
<meta property="dcterms:modified">2026-01-01T00:00:00Z</meta></metadata>
<manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
${numbers.map((n) => `<item id="c${n}" href="c${n}.xhtml" media-type="application/xhtml+xml"/>`).join("\n")}
</manifest><spine>${numbers.map((n) => `<itemref idref="c${n}"/>`).join("")}</spine></package>`,
		"nav.xhtml": page(
			title,
			`<nav epub:type="toc"><ol>${numbers.map((n) => `<li><a href="c${n}.xhtml">Crossing ${n}</a></li>`).join("")}</ol></nav>`,
		),
	};
	for (const n of numbers) {
		files[`c${n}.xhtml`] = page(`Crossing ${n}`, `<h1>Crossing ${n}</h1>${text.repeat(120)}`);
	}
	return zipSync({
		mimetype: [strToU8("application/epub+zip"), { level: 0 }],
		...Object.fromEntries(Object.entries(files).map(([name, data]) => [name, strToU8(data)])),
	});
}
