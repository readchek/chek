import type { ChekClient } from "./client.ts";
import { ToolFailure } from "./errors.ts";

/** How many publications each list in the overview holds. */
const listed = 5;

interface Publication {
	id: number;
	title: string;
	format: string;
	series?: { id: number; title: string } | null;
}

function brief(publication: Publication): Record<string, unknown> {
	return {
		publicationId: publication.id,
		title: publication.title,
		...(publication.series ? { seriesId: publication.series.id, series: publication.series.title } : {}),
		format: publication.format,
	};
}

/**
 * One answer that orients an assistant: who it is, what the server holds and
 * what the person is reading. Each part is fetched on its own, so one that
 * fails, such as extensions on an older server, doesn't lose the rest.
 */
export async function overview(client: ChekClient): Promise<Record<string, unknown>> {
	const read = async <T>(path: string, shape: (value: T) => unknown): Promise<unknown> => {
		try {
			return shape(JSON.parse(new TextDecoder().decode((await client.fetch(path)).bytes)) as T);
		} catch (error) {
			// Nothing else will work either, so say so once instead of in every part.
			if (error instanceof ToolFailure && ["not_signed_in", "unauthorized", "unreachable"].includes(error.detail.code)) {
				throw error;
			}
			return { error: error instanceof Error ? error.message : String(error) };
		}
	};
	const [server, user, libraries, continueReading, recentlyAdded, extensions] = await Promise.all([
		read<{ version: string }>("api/v1/server", (value) => ({ version: value.version })),
		read<{ id: number; name: string; role: string }>("api/v1/me", (value) => ({
			id: value.id,
			name: value.name,
			role: value.role,
		})),
		read<{ items: { id: number; name: string; kind: string; scan?: { status: string } }[] }>(
			"api/v1/libraries",
			(value) =>
				value.items.map((library) => ({
					libraryId: library.id,
					name: library.name,
					kind: library.kind,
					...(library.scan ? { scan: library.scan.status } : {}),
				})),
		),
		read<{ items: { publication: Publication; progress: { locator?: { locations?: { totalProgression?: number | null } } | null } }[] }>(
			`api/v1/me/continue-reading?limit=${listed}`,
			(value) =>
				value.items.map((item) => {
					// 0 to 1, how far through the person is.
					const read = item.progress.locator?.locations?.totalProgression;
					return { ...brief(item.publication), ...(typeof read === "number" ? { read } : {}) };
				}),
		),
		read<{ items: Publication[] }>(`api/v1/recently-added?limit=${listed}`, (value) => value.items.map(brief)),
		read<{ items: { id: string; name: string }[] }>("api/v1/me/extensions", (value) =>
			value.items.map((extension) => ({ extensionId: extension.id, name: extension.name })),
		),
	]);
	return {
		server,
		user,
		libraries,
		continueReading,
		recentlyAdded,
		installedExtensions: extensions,
		next: [
			"searchPublications finds books and comics in the libraries by title.",
			"listLibraryPublications and listLibrarySeries list a library.",
			"searchSource searches an installed extension's source, and listRemoteChapters lists a series' chapters.",
			"getProgress and saveProgress read and save a reading position.",
			"exportChapter saves a chapter as one PDF or CBZ.",
		],
	};
}
