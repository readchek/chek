// Builds the web app the Docker image bundles: readchek/app's web/ at
// CHEK_WEB_REF in the Dockerfile, or the commit CHEK_WEB_REF names, to try the
// checks on a newer one. A build that's already there is kept.

import { existsSync } from "node:fs";
import { join } from "node:path";
import { $ } from "bun";

const dockerfile = await Bun.file(join(import.meta.dir, "../Dockerfile")).text();
const ref = process.env.CHEK_WEB_REF ?? dockerfile.match(/^ARG CHEK_WEB_REF=(\w+)$/m)?.[1];
if (!ref) throw new Error("The Dockerfile has no CHEK_WEB_REF.");

/** Where the build is once this file has been run. */
export const web = join(import.meta.dir, ".web", ref, "web/dist-server");

if (import.meta.main && !existsSync(join(web, "index.html"))) {
	const checkout = join(import.meta.dir, ".web", ref);
	await $`git init -q ${checkout}`;
	await $`git fetch -q --depth 1 https://github.com/readchek/app.git ${ref}`.cwd(checkout);
	await $`git checkout -q FETCH_HEAD`.cwd(checkout);
	await $`bun install --frozen-lockfile`.cwd(join(checkout, "web"));
	await $`bun run build:server`.cwd(join(checkout, "web"));
}
