// Bundles the server into dist/ for npm: one Node script with openapi.yaml
// inlined, plus the image codecs it loads at run time.
import { copyFile, mkdir, rm } from "node:fs/promises";
import { basename } from "node:path";
import { codecFiles } from "../src/images.ts";

await rm("dist", { recursive: true, force: true });
await mkdir("dist");

const result = await Bun.build({
	entrypoints: ["src/main.ts"],
	outdir: "dist",
	naming: "chek-mcp.js",
	target: "node",
	minify: true,
	banner: "#!/usr/bin/env node",
});
if (!result.success) {
	for (const log of result.logs) console.error(log);
	process.exit(1);
}

for (const file of codecFiles) {
	await copyFile(Bun.resolveSync(file, import.meta.dir), `dist/${basename(file)}`);
}
