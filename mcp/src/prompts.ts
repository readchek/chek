// The server's built-in /mcp offers the same prompts from the same file.
import definitions from "../../crates/chek-server/src/mcp/prompts.json" with { type: "json" };
import { invalid } from "./errors.ts";

interface Definition {
	name: string;
	title: string;
	description: string;
	arguments: { name: string; description: string; required: boolean }[];
	text: string;
}

const prompts = definitions as Definition[];

/** Values for arguments that may be left out. */
const defaults: Record<string, string> = { format: "pdf" };

/** The prompts as `prompts/list` returns them. */
export function listPrompts(): Omit<Definition, "text">[] {
	return prompts.map(({ text: _text, ...listed }) => listed);
}

/** A prompt's message with its arguments filled in, as `prompts/get` returns it. */
export function getPrompt(
	name: string,
	args: Record<string, string> = {},
): { description: string; messages: { role: "user"; content: { type: "text"; text: string } }[] } {
	const prompt = prompts.find((candidate) => candidate.name === name);
	if (!prompt) throw invalid(`There's no prompt named ${name}.`, `The prompts are ${prompts.map((p) => p.name).join(", ")}.`);
	let text = prompt.text;
	for (const argument of prompt.arguments) {
		const value = args[argument.name]?.trim() || defaults[argument.name];
		if (!value) throw invalid(`The ${name} prompt needs ${argument.name}: ${argument.description}`);
		if (argument.name === "format" && value !== "pdf" && value !== "cbz") throw invalid("format must be pdf or cbz.");
		// A function, so "$" in a title isn't read as a replacement pattern.
		text = text.replaceAll(`{{${argument.name}}}`, () => value);
	}
	return { description: prompt.description, messages: [{ role: "user", content: { type: "text", text } }] };
}
