/**
 * What a failed tool call tells the assistant. `code` is the API's own error
 * code when the server answered, or one of the codes below when the call
 * never reached it. `hint` says what to do next.
 */
export interface ToolError {
	code: string;
	message: string;
	/** The HTTP status, when the server answered. */
	status?: number;
	operationId?: string;
	hint?: string;
	/** What else the server said, such as `current` on a `progress_conflict`. */
	details?: Record<string, unknown>;
}

/** Codes for failures that happen before the server answers. */
export type LocalCode =
	| "invalid_arguments"
	| "unknown_operation"
	| "unknown_tool"
	| "not_signed_in"
	| "unreachable"
	| "timed_out"
	| "export_failed";

export class ToolFailure extends Error {
	constructor(readonly detail: ToolError) {
		super(detail.message);
	}
}

export function invalid(message: string, hint?: string, operationId?: string): ToolFailure {
	return new ToolFailure({ code: "invalid_arguments", message, ...(operationId ? { operationId } : {}), ...(hint ? { hint } : {}) });
}

/** What to try after the server refuses a call, by its error code. */
export function hintFor(code: string, operationId?: string): string | undefined {
	switch (code) {
		// A refusal without the API's JSON, such as an id that isn't a number.
		case "http_400":
		case "http_422":
		case "bad_request":
			return operationId
				? `Read the arguments ${operationId} takes with describeOperation, then call it again.`
				: undefined;
		case "unauthorized":
			return "The session has ended. Ask the person to sign in again.";
		case "forbidden":
			return "This account isn't allowed to do this. Operations only an admin may run say so in describeOperation.";
		case "http_404":
		case "not_found":
			return "Check the id. Ids come from list and search operations such as searchPublications, listLibraries and listInstalledExtensions.";
		case "scan_in_progress":
			return "The library is being scanned. Wait, then read its scan status with getLibrary.";
		case "progress_conflict":
			return "A newer position is saved, in details.current. To replace it, save again with its revision as expectedRevision.";
		case "too_many_attempts":
		case "too_many_sign_ins":
			return "The server is limiting attempts. Wait a minute before trying again.";
		case "source_failed":
		case "source_unavailable":
		case "source_check_failed":
			return "The extension's source failed, not Chek. Try again later, or check the extension with listInstalledExtensions.";
		case "extension_missing":
			return "The server lost this extension's file and couldn't fetch it again. Installing the extension again with installExtension puts it back.";
		default:
			return undefined;
	}
}

/** The letters two names differ by, to suggest the one that was meant. */
export function editDistance(a: string, b: string): number {
	let previous = Array.from({ length: b.length + 1 }, (_, index) => index);
	for (let i = 1; i <= a.length; i++) {
		const current = [i];
		for (let j = 1; j <= b.length; j++) {
			current[j] = Math.min(
				(previous[j] ?? 0) + 1,
				(current[j - 1] ?? 0) + 1,
				(previous[j - 1] ?? 0) + (a[i - 1] === b[j - 1] ? 0 : 1),
			);
		}
		previous = current;
	}
	return previous[b.length] ?? 0;
}

/** Up to three of `names` that are close to `wanted`, closest first. */
export function closest(wanted: string, names: string[]): string[] {
	const lower = wanted.toLowerCase();
	return names
		.map((name) => {
			const other = name.toLowerCase();
			const contains = lower.length > 2 && (other.includes(lower) || lower.includes(other));
			return { name, distance: contains ? 1 : editDistance(lower, other) };
		})
		.filter((entry) => entry.distance <= Math.max(2, Math.floor(wanted.length / 5)))
		.sort((a, b) => a.distance - b.distance)
		.slice(0, 3)
		.map((entry) => entry.name);
}
