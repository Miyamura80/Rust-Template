// Shared plumbing for the MCP client e2e scenarios in mrtr.ts: start
// `appctl serve` on a free port with a throwaway SQLite DB and auth on, mint
// API keys, and connect real SDK clients whose HTTP traffic is recorded.

import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
	Client,
	type ClientOptions,
	StreamableHTTPClientTransport,
} from "@modelcontextprotocol/client";

const REPO = resolve(import.meta.dir, "../../..");
export const MODERN = "2026-07-28";
export const SDK = "@modelcontextprotocol/client";

export type Json = any;
export type Exchange = { req: Json; res: Json; status: number };
export type Answer = {
	action: "accept" | "decline" | "cancel";
	content?: Json;
};

// ---------------------------------------------------------------- server

export function freePort(): Promise<number> {
	return new Promise((ok, fail) => {
		const s = createServer();
		s.on("error", fail);
		s.listen(0, "127.0.0.1", () => {
			const a = s.address();
			s.close(() => (typeof a === "object" && a ? ok(a.port) : fail(a)));
		});
	});
}

export function appctlPath(): string {
	if (process.env.APPCTL) return process.env.APPCTL;
	const b = spawnSync("cargo", ["build", "-q", "-p", "appctl"], {
		cwd: REPO,
		stdio: "inherit",
	});
	if (b.status !== 0) throw new Error("cargo build -p appctl failed");
	// Cargo resolves a relative CARGO_TARGET_DIR against its cwd (REPO).
	const target = resolve(REPO, process.env.CARGO_TARGET_DIR ?? "target");
	return join(target, "debug", "appctl");
}

export const dir = mkdtempSync(join(tmpdir(), "mcp-client-e2e-"));
export const env = {
	...process.env,
	APP__DATABASE__URL: `sqlite://${dir}/e2e.db?mode=rwc`,
	APP__AUTH__ENABLED: "true",
	RUST_LOG: process.env.RUST_LOG ?? "warn",
};

export function mintKey(appctl: string, user: string): string {
	const r = spawnSync(
		appctl,
		[
			"call",
			"api_key_create",
			"--args",
			JSON.stringify({ user_id: user, name: "mcp-client-e2e" }),
		],
		{ env, encoding: "utf8" },
	);
	if (r.status !== 0) throw new Error(`api_key_create: ${r.stderr}`);
	return JSON.parse(r.stdout).api_key;
}

export async function startServer(appctl: string, port: number) {
	const proc = spawn(
		appctl,
		["serve", "--host", "127.0.0.1", "--port", String(port)],
		{ env, stdio: ["ignore", "inherit", "inherit"] },
	);
	const base = `http://127.0.0.1:${port}`;
	for (let i = 0; i < 100; i++) {
		if (proc.exitCode !== null) throw new Error("appctl serve exited");
		try {
			if ((await fetch(`${base}/healthz`)).ok) return { proc, base };
		} catch {
			// not listening yet
		}
		await Bun.sleep(100);
	}
	await stopServer(proc);
	throw new Error("appctl serve did not become healthy");
}

/** Kill the server and wait for it to exit, so its database is closed.
 * SIGTERM first; if it is still running after 15 s (past its own 10 s
 * shutdown grace), SIGKILL, so a stuck server cannot hang the run. */
export async function stopServer(proc: ReturnType<typeof spawn>) {
	if (proc.exitCode !== null || proc.signalCode !== null) return;
	const exited = new Promise((resolve) => proc.once("exit", resolve));
	proc.kill();
	let timer: ReturnType<typeof setTimeout> | undefined;
	const late = new Promise((resolve) => {
		timer = setTimeout(() => resolve("late"), 15_000);
	});
	if ((await Promise.race([exited, late])) === "late") {
		proc.kill("SIGKILL");
		await exited;
	}
	clearTimeout(timer);
}

// ---------------------------------------------------------------- client

/** A real SDK client whose HTTP traffic is recorded in `wire`. */
export async function connect(
	base: string,
	key: string,
	opts: {
		modern: boolean;
		elicits: boolean;
		answer?: (params: Json) => Answer;
	},
) {
	const wire: Exchange[] = [];
	const asked: Json[] = [];
	const recordingFetch = async (
		url: string | URL | Request,
		init?: RequestInit,
	) => {
		const res = await fetch(url, init);
		const body = typeof init?.body === "string" ? JSON.parse(init.body) : null;
		const type = res.headers.get("content-type") ?? "";
		const out = type.includes("json") ? await res.clone().json() : null;
		if (body) wire.push({ req: body, res: out, status: res.status });
		return res;
	};
	const options: ClientOptions = {
		capabilities: opts.elicits ? { elicitation: { form: {} } } : {},
		...(opts.modern && { versionNegotiation: { mode: { pin: MODERN } } }),
	};
	const client = new Client({ name: "mcp-client-e2e", version: "0" }, options);
	if (opts.elicits) {
		client.setRequestHandler("elicitation/create", async (request: Json) => {
			asked.push(request.params);
			return opts.answer ? opts.answer(request.params) : { action: "cancel" };
		});
	}
	const transport = new StreamableHTTPClientTransport(new URL(`${base}/mcp`), {
		requestInit: { headers: { Authorization: `Bearer ${key}` } },
		fetch: recordingFetch as typeof fetch,
	});
	await client.connect(transport);
	return { client, wire, asked };
}

export const calls = (wire: Exchange[], tool: string) =>
	wire.filter(
		(e) => e.req?.method === "tools/call" && e.req.params?.name === tool,
	);

export async function newNote(c: Client, body: string): Promise<string> {
	const r = await c.callTool({ name: "note_create", arguments: { body } });
	if (r.isError) throw new Error(`note_create: ${JSON.stringify(r.content)}`);
	return (r.structuredContent as Json).id;
}

export async function noteIds(c: Client): Promise<string[]> {
	const r = await c.callTool({ name: "note_list", arguments: {} });
	return ((r.structuredContent as Json).notes as Json[]).map((n) => n.id);
}

export const text = (r: Json) => JSON.stringify(r.content ?? r);
