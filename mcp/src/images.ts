import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { basename } from "node:path";
import { fileURLToPath } from "node:url";
import decodeAvif, { init as initAvif } from "@jsquash/avif/decode";
import encodeJpeg, { init as initJpeg } from "@jsquash/jpeg/encode";
import decodeWebp, { init as initWebp } from "@jsquash/webp/decode";

export type ImageType = "jpeg" | "png" | "webp" | "avif" | "gif" | "unknown";

/** Reads the format from the file's first bytes, since sources often send the wrong media type. */
export function sniffImage(bytes: Uint8Array): ImageType {
	const ascii = (start: number, end: number) => String.fromCharCode(...bytes.subarray(start, end));
	if (bytes[0] === 0xff && bytes[1] === 0xd8) return "jpeg";
	if (bytes[0] === 0x89 && ascii(1, 4) === "PNG") return "png";
	if (ascii(0, 4) === "RIFF" && ascii(8, 12) === "WEBP") return "webp";
	if (ascii(4, 8) === "ftyp" && ["avif", "avis"].includes(ascii(8, 12))) return "avif";
	if (ascii(0, 3) === "GIF") return "gif";
	return "unknown";
}

export const extensionFor: Record<ImageType, string> = {
	jpeg: "jpg",
	png: "png",
	webp: "webp",
	avif: "avif",
	gif: "gif",
	unknown: "bin",
};

/**
 * Finds a codec next to the bundle, where the build copies them, or in
 * node_modules when running from source.
 */
async function compile(specifier: string): Promise<WebAssembly.Module> {
	const bundled = fileURLToPath(new URL(`./${basename(specifier)}`, import.meta.url));
	const path = existsSync(bundled) ? bundled : createRequire(import.meta.url).resolve(specifier);
	return new WebAssembly.Module(await readFile(path));
}

export const codecFiles = [
	"@jsquash/webp/codec/dec/webp_dec.wasm",
	"@jsquash/avif/codec/dec/avif_dec.wasm",
	"@jsquash/jpeg/codec/enc/mozjpeg_enc.wasm",
] as const;

let codecs: Promise<void> | undefined;

function loadCodecs(): Promise<void> {
	const [webp, avif, jpeg] = codecFiles;
	codecs ??= Promise.all([
		compile(webp).then((module) => initWebp(module)),
		compile(avif).then((module) => initAvif(module)),
		compile(jpeg).then((module) => initJpeg(module)),
	]).then(() => undefined);
	return codecs;
}

/** Re-encodes a WebP or AVIF page as JPEG, the formats a PDF can hold being JPEG and PNG. */
export async function toJpeg(bytes: Uint8Array, type: "webp" | "avif"): Promise<Uint8Array> {
	await loadCodecs();
	const buffer = bytes.slice().buffer;
	const pixels = type === "webp" ? await decodeWebp(buffer) : await decodeAvif(buffer);
	if (!pixels) throw new Error(`Couldn't decode a ${type} page`);
	return new Uint8Array(await encodeJpeg(pixels, { quality: 92 }));
}
