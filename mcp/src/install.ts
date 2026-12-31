import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

export const clients = ["claude", "codex", "claude-desktop"] as const;
export type Client = (typeof clients)[number];

const packageName = "@readchek/mcp";

/**
 * How an MCP client should start this server. Run through npx, it stays on
 * npx so every start picks up the latest release; otherwise it points at
 * this copy.
 */
function launchCommand(absolute: boolean): string[] {
	const script = process.argv[1] ?? "";
	if (/[/\\]_npx[/\\]/.test(script)) {
		// Apps opened from the Dock don't get the shell's PATH, so they need npx's full path.
		const npx = join(dirname(process.execPath), process.platform === "win32" ? "npx.cmd" : "npx");
		return [absolute && existsSync(npx) ? npx : "npx", "-y", packageName];
	}
	return [process.execPath, script];
}

function run(command: string, args: string[]): { ok: boolean; output: string } {
	const result = spawnSync(command, args, { encoding: "utf8" });
	if (result.error) return { ok: false, output: result.error.message };
	return { ok: result.status === 0, output: `${result.stdout}${result.stderr}`.trim() };
}

function hasCommand(command: string): boolean {
	return run(command, ["--version"]).ok;
}

async function installClaudeCode(): Promise<string> {
	if (!hasCommand("claude")) throw new Error("Claude Code isn't installed: no `claude` command on PATH");
	const command = launchCommand(false);
	run("claude", ["mcp", "remove", "--scope", "user", "chek"]);
	const added = run("claude", ["mcp", "add", "--scope", "user", "chek", "--", ...command]);
	if (!added.ok) throw new Error(`claude mcp add failed: ${added.output}`);
	return "Added to Claude Code for every project. Check it with `claude mcp list` or /mcp.";
}

function tomlString(value: string): string {
	return JSON.stringify(value);
}

async function installCodex(): Promise<string> {
	const command = launchCommand(false);
	if (hasCommand("codex")) {
		run("codex", ["mcp", "remove", "chek"]);
		const added = run("codex", ["mcp", "add", "chek", "--", ...command]);
		if (added.ok) return "Added to Codex. Check it with `codex mcp list` or /mcp in Codex.";
	}
	// Codex's CLI, IDE extension and app all read this file.
	const path = join(process.env.CODEX_HOME ?? join(homedir(), ".codex"), "config.toml");
	const current = existsSync(path) ? await readFile(path, "utf8") : "";
	if (/^\[mcp_servers\.chek\]/m.test(current)) {
		return `Codex already has a chek server in ${path}. Remove its [mcp_servers.chek] table to set it up again.`;
	}
	const [executable, ...args] = command;
	const table = [
		"[mcp_servers.chek]",
		`command = ${tomlString(executable as string)}`,
		`args = [${args.map(tomlString).join(", ")}]`,
		"startup_timeout_sec = 30",
		"",
	].join("\n");
	await mkdir(dirname(path), { recursive: true });
	await writeFile(path, `${current}${current && !current.endsWith("\n") ? "\n" : ""}\n${table}`);
	return `Added to Codex in ${path}.`;
}

function claudeDesktopConfigPath(): string {
	if (process.platform === "darwin") {
		return join(homedir(), "Library", "Application Support", "Claude", "claude_desktop_config.json");
	}
	if (process.platform === "win32") {
		return join(process.env.APPDATA ?? join(homedir(), "AppData", "Roaming"), "Claude", "claude_desktop_config.json");
	}
	return join(process.env.XDG_CONFIG_HOME ?? join(homedir(), ".config"), "Claude", "claude_desktop_config.json");
}

async function installClaudeDesktop(): Promise<string> {
	const path = claudeDesktopConfigPath();
	if (!existsSync(dirname(path))) throw new Error("Claude Desktop isn't installed");
	const config = existsSync(path) ? (JSON.parse(await readFile(path, "utf8")) as Record<string, unknown>) : {};
	const [command, ...args] = launchCommand(true);
	const servers = (config.mcpServers ?? {}) as Record<string, unknown>;
	servers.chek = { command, args };
	config.mcpServers = servers;
	await writeFile(path, `${JSON.stringify(config, null, 2)}\n`);
	return `Added to Claude Desktop in ${path}. Quit and reopen Claude Desktop to load it.`;
}

const installers: Record<Client, () => Promise<string>> = {
	claude: installClaudeCode,
	codex: installCodex,
	"claude-desktop": installClaudeDesktop,
};

/** Adds the server to the named clients, or to every one found when none is named. */
export async function install(names: string[]): Promise<number> {
	const unknown = names.filter((name) => !(clients as readonly string[]).includes(name));
	if (unknown.length > 0) {
		console.error(`Unknown client ${unknown.join(", ")}. Choose from ${clients.join(", ")}.`);
		return 2;
	}
	const chosen = (names.length > 0 ? names : clients) as Client[];
	let failed = 0;
	for (const client of chosen) {
		try {
			console.error(`${client}: ${await installers[client]()}`);
		} catch (error) {
			// Without a name, skip clients that aren't installed rather than failing.
			if (names.length > 0) failed++;
			console.error(`${client}: ${error instanceof Error ? error.message : error}`);
		}
	}
	return failed > 0 ? 1 : 0;
}
