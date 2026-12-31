import { mkdir, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { zipSync } from "fflate";
import { PDFDocument } from "pdf-lib";
import { type ChekClient, safeName } from "./client.ts";
import { invalid, ToolFailure } from "./errors.ts";
import { extensionFor, sniffImage, toJpeg } from "./images.ts";

export interface ExportRequest {
	/** A publication in one of the server's libraries. */
	publicationId?: string | number;
	/** An installed extension, with `chapterId` from its chapter list. */
	extensionId?: string;
	chapterId?: string;
	format?: "pdf" | "cbz";
	/** Where to write the file. Defaults to a name in `CHEK_DOWNLOADS`, or ~/Downloads. */
	outputPath?: string;
	/** File name to use under the downloads folder when `outputPath` isn't given. */
	title?: string;
}

export interface ExportResult {
	path: string;
	format: string;
	pages: number;
	bytes: number;
	note?: string;
}

const fileExtensions: Record<string, string> = {
	"application/pdf": "pdf",
	"application/epub+zip": "epub",
	"application/zip": "cbz",
	"application/vnd.comicbook+zip": "cbz",
};

function downloadsFolder(): string {
	return process.env.CHEK_DOWNLOADS ?? join(homedir(), "Downloads");
}

async function write(path: string, bytes: Uint8Array): Promise<void> {
	await mkdir(dirname(path), { recursive: true });
	await writeFile(path, bytes);
}

/** Runs `task` over `items` with at most `limit` running at once, keeping order. */
async function mapLimited<T, R>(items: T[], limit: number, task: (item: T) => Promise<R>): Promise<R[]> {
	const results = new Array<R>(items.length);
	let next = 0;
	const worker = async () => {
		while (next < items.length) {
			const index = next++;
			results[index] = await task(items[index] as T);
		}
	};
	await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
	return results;
}

/**
 * Saves a whole chapter or publication as one file. Pages become a PDF or CBZ;
 * a chapter that is already a file, such as an EPUB, is saved as it is.
 */
/** The most pages one export holds, as on the server's own exportChapter. */
const maxPages = 2000;

const exportArguments = ["publicationId", "extensionId", "chapterId", "format", "title", "outputPath"];

function checkRequest(request: ExportRequest): void {
	const problems: string[] = [];
	const unknown = Object.keys(request).filter((name) => !exportArguments.includes(name));
	if (unknown.length > 0) problems.push(`there's no argument ${unknown.join(" or ")}`);
	if (request.format !== undefined && request.format !== "pdf" && request.format !== "cbz") {
		problems.push("format must be pdf or cbz");
	}
	const text = (name: "extensionId" | "chapterId" | "title" | "outputPath") =>
		request[name] === undefined || (typeof request[name] === "string" && request[name] !== "");
	for (const name of ["extensionId", "chapterId", "title", "outputPath"] as const) {
		if (!text(name)) problems.push(`${name} must be text`);
	}
	// "." and ".." would be folded into the address and reach another route.
	if (request.extensionId === "." || request.extensionId === "..") problems.push('extensionId can\'t be "." or ".."');
	const id = request.publicationId;
	if (id !== undefined && !((typeof id === "string" || typeof id === "number") && /^\d+$/.test(String(id)))) problems.push("publicationId must be a publication's number");
	if (id === undefined && !(request.extensionId && request.chapterId)) {
		problems.push("give publicationId, or extensionId and chapterId");
	}
	if (id !== undefined && (request.extensionId || request.chapterId)) {
		problems.push("give publicationId or extensionId and chapterId, not both");
	}
	if (problems.length > 0) {
		throw invalid(
			`exportChapter: ${problems.join("; ")}.`,
			"Publication ids come from searchPublications. Chapter ids come from listRemoteChapters.",
		);
	}
}

export async function exportChapter(client: ChekClient, request: ExportRequest): Promise<ExportResult> {
	checkRequest(request);
	const format = request.format ?? "pdf";
	const publicationId = request.publicationId === undefined ? undefined : String(request.publicationId);
	let title = request.title;
	if (!title && publicationId) {
		// Name the file after the book, such as "Pepper & Carrot - Episode 2".
		const publication = JSON.parse(
			new TextDecoder().decode(
				(await client.fetch(`api/v1/publications/${encodeURIComponent(publicationId)}`)).bytes,
			),
		) as { title: string; series: { title: string } | null };
		const series = publication.series?.title;
		title = series && !publication.title.startsWith(series) ? `${series} - ${publication.title}` : publication.title;
	}
	const baseName = safeName(title ?? String(request.chapterId ?? "chek-export"));
	const target = (extension: string) => request.outputPath ?? join(downloadsFolder(), `${baseName}.${extension}`);

	let pageUrls: string[];
	let fileUrl: string | undefined;
	if (publicationId) {
		const id = encodeURIComponent(publicationId);
		const pages = JSON.parse(
			new TextDecoder().decode((await client.fetch(`api/v1/publications/${id}/pages`)).bytes),
		) as { items: { index: number }[] };
		pageUrls = pages.items.map((page) => `api/v1/publications/${id}/pages/${page.index}`);
		if (pageUrls.length === 0) fileUrl = `api/v1/publications/${id}/file`;
	} else if (request.extensionId && request.chapterId) {
		const id = encodeURIComponent(request.extensionId);
		const content = JSON.parse(
			new TextDecoder().decode(
				(
					await client.fetch(
						`api/v1/me/extensions/${id}/content?chapterId=${encodeURIComponent(String(request.chapterId))}`,
					)
				).bytes,
			),
		) as { pages: { index: number; url: string }[] | null; file: { url: string } | null };
		pageUrls = (content.pages ?? []).toSorted((a, b) => a.index - b.index).map((page) => page.url);
		fileUrl = content.file?.url;
	} else {
		throw invalid("exportChapter: give publicationId, or extensionId and chapterId.");
	}

	// Books without pages, such as EPUB, are already one file: save it unchanged.
	if (pageUrls.length === 0) {
		if (!fileUrl) throw new ToolFailure({ code: "export_failed", message: "The chapter has no pages and no file." });
		const file = await client.fetch(fileUrl);
		const extension = fileExtensions[file.mediaType] ?? file.fileName?.split(".").pop() ?? "bin";
		const path = request.outputPath ?? join(downloadsFolder(), file.fileName ?? `${baseName}.${extension}`);
		await write(path, file.bytes);
		return {
			path,
			format: extension,
			pages: 0,
			bytes: file.bytes.length,
			note: extension === format ? undefined : `This is a ${extension.toUpperCase()} file, so it was saved unchanged.`,
		};
	}

	if (pageUrls.length > maxPages) {
		throw new ToolFailure({ code: "export_failed", message: `The chapter has more than ${maxPages} pages.` });
	}
	const pages = await mapLimited(pageUrls, 4, async (url) => (await client.fetch(url)).bytes);

	if (format === "cbz") {
		const width = String(pages.length).length;
		const entries: Record<string, [Uint8Array, { level: 0 }]> = {};
		pages.forEach((bytes, index) => {
			const name = `${String(index + 1).padStart(width, "0")}.${extensionFor[sniffImage(bytes)]}`;
			entries[name] = [bytes, { level: 0 }];
		});
		const zip = zipSync(entries);
		const path = target("cbz");
		await write(path, zip);
		return { path, format: "cbz", pages: pages.length, bytes: zip.length };
	}

	const pdf = await PDFDocument.create();
	pdf.setTitle(title ?? baseName);
	pdf.setProducer("Chek");
	let converted = 0;
	for (const [index, original] of pages.entries()) {
		let bytes = original;
		let type = sniffImage(bytes);
		if (type === "webp" || type === "avif") {
			bytes = await toJpeg(bytes, type);
			type = "jpeg";
			converted++;
		}
		if (type !== "jpeg" && type !== "png") {
			throw new ToolFailure({
				code: "export_failed",
				message: `Page ${index + 1} is ${type === "unknown" ? "not an image Chek knows" : `a ${type.toUpperCase()}`}, which a PDF can't hold.`,
				hint: "Call exportChapter again with format cbz, which keeps the original images.",
			});
		}
		const image = type === "jpeg" ? await pdf.embedJpg(bytes) : await pdf.embedPng(bytes);
		// One page per image at its own size, so nothing is cropped or scaled.
		pdf.addPage([image.width, image.height]).drawImage(image, { x: 0, y: 0, width: image.width, height: image.height });
	}
	const bytes = await pdf.save();
	const path = target("pdf");
	await write(path, bytes);
	return {
		path,
		format: "pdf",
		pages: pages.length,
		bytes: bytes.length,
		note: converted > 0 ? `${converted} WebP or AVIF pages were converted to JPEG.` : undefined,
	};
}
