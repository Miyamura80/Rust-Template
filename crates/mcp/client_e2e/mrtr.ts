// Real-client e2e for 2026-07-28 multi round-trip elicitation (MRTR) on
// `appctl serve`'s /mcp, driven by the official MCP TypeScript client
// (@modelcontextprotocol/client, pinned in package.json).
//
// Starts appctl serve on a free port with a throwaway SQLite DB and auth on,
// mints two API keys (alice, bob), then runs the scenarios below. Every
// HTTP exchange is recorded, so the assertions check what went over the wire,
// not only what the SDK returned.
//
// Run: make test_mcp_client_e2e (or `bun run e2e` here; APPCTL=<path> to skip
// the cargo build; E2E_DUMP=1 prints the two tools/call legs of the accept
// round as sent and received).

import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
	Client,
	type ClientOptions,
	StreamableHTTPClientTransport,
} from "@modelcontextprotocol/client";

const REPO = resolve(import.meta.dir, "../../..");
const MODERN = "2026-07-28";
const SDK = "@modelcontextprotocol/client";

type Json = any;
type Exchange = { req: Json; res: Json; status: number };
type Answer = { action: "accept" | "decline" | "cancel"; content?: Json };

// ---------------------------------------------------------------- server

function freePort(): Promise<number> {
	return new Promise((ok, fail) => {
		const s = createServer();
		s.on("error", fail);
		s.listen(0, "127.0.0.1", () => {
			const a = s.address();
			s.close(() => (typeof a === "object" && a ? ok(a.port) : fail(a)));
		});
	});
}

function appctlPath(): string {
	if (process.env.APPCTL) return process.env.APPCTL;
	const b = spawnSync("cargo", ["build", "-q", "-p", "appctl"], {
		cwd: REPO,
		stdio: "inherit",
	});
	if (b.status !== 0) throw new Error("cargo build -p appctl failed");
	const target = process.env.CARGO_TARGET_DIR ?? join(REPO, "target");
	return join(target, "debug", "appctl");
}

const dir = mkdtempSync(join(tmpdir(), "mcp-client-e2e-"));
const env = {
	...process.env,
	APP__DATABASE__URL: `sqlite://${dir}/e2e.db?mode=rwc`,
	APP__AUTH__ENABLED: "true",
	RUST_LOG: process.env.RUST_LOG ?? "warn",
};

function mintKey(appctl: string, user: string): string {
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

async function startServer(appctl: string, port: number) {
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

/** Kill the server and wait for it to exit, so its database is closed. */
async function stopServer(proc: ReturnType<typeof spawn>) {
	if (proc.exitCode !== null || proc.signalCode !== null) return;
	const exited = new Promise((resolve) => proc.once("exit", resolve));
	proc.kill();
	await exited;
}

// ---------------------------------------------------------------- client

/** A real SDK client whose HTTP traffic is recorded in `wire`. */
async function connect(
	base: string,
	key: string,
	opts: { modern: boolean; elicits: boolean; answer?: () => Answer },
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
			return opts.answer ? opts.answer() : { action: "cancel" };
		});
	}
	const transport = new StreamableHTTPClientTransport(new URL(`${base}/mcp`), {
		requestInit: { headers: { Authorization: `Bearer ${key}` } },
		fetch: recordingFetch as typeof fetch,
	});
	await client.connect(transport);
	return { client, wire, asked };
}

const calls = (wire: Exchange[], tool: string) =>
	wire.filter(
		(e) => e.req?.method === "tools/call" && e.req.params?.name === tool,
	);

async function newNote(c: Client, body: string): Promise<string> {
	const r = await c.callTool({ name: "note_create", arguments: { body } });
	if (r.isError) throw new Error(`note_create: ${JSON.stringify(r.content)}`);
	return (r.structuredContent as Json).id;
}

async function noteIds(c: Client): Promise<string[]> {
	const r = await c.callTool({ name: "note_list", arguments: {} });
	return ((r.structuredContent as Json).notes as Json[]).map((n) => n.id);
}

const text = (r: Json) => JSON.stringify(r.content ?? r);

// ---------------------------------------------------------------- scenarios

const results: { name: string; ok: boolean; detail: string }[] = [];
function check(cond: unknown, msg: string): asserts cond {
	if (!cond) throw new Error(msg);
}
async function scenario(name: string, body: () => Promise<string>) {
	try {
		results.push({ name, ok: true, detail: await body() });
	} catch (e) {
		results.push({ name, ok: false, detail: String(e) });
	}
}

async function run(base: string, alice: string, bob: string) {
	let answer: Answer = { action: "accept", content: { confirm: true } };
	const a = await connect(base, alice, {
		modern: true,
		elicits: true,
		answer: () => answer,
	});
	const version = a.client.getNegotiatedProtocolVersion();

	await scenario("negotiates 2026-07-28 via server/discover", async () => {
		check(version === MODERN, `negotiated ${version}`);
		check(
			a.wire.some((e) => e.req?.method === "server/discover"),
			"no server/discover on the wire",
		);
		const tools = (await a.client.listTools()).tools;
		const del = tools.find((t) => t.name === "note_delete");
		check(del?.annotations?.destructiveHint === true, "note_delete hints");
		return `protocol ${version}, ${tools.length} tools`;
	});

	await scenario(
		"accept: SDK auto-fulfils the round, note deleted",
		async () => {
			answer = { action: "accept", content: { confirm: true } };
			const id = await newNote(a.client, "accept me");
			const before = a.asked.length;
			const r = await a.client.callTool({
				name: "note_delete",
				arguments: { id },
			});
			check(!r.isError, `isError: ${text(r)}`);
			check((r.structuredContent as Json)?.deleted === true, text(r));
			check(a.asked.length === before + 1, "handler not called exactly once");
			const q = a.asked.at(-1);
			check(q.message.includes(id), `message: ${q.message}`);
			check(q.requestedSchema?.properties?.confirm, "no confirm field");
			const [first, retry] = calls(a.wire, "note_delete").slice(-2);
			check(first.res.result.resultType === "input_required", "round 1 type");
			const [k] = Object.keys(first.res.result.inputRequests);
			const state = first.res.result.requestState;
			check(
				first.res.result.inputRequests[k].method === "elicitation/create",
				k,
			);
			check(retry.req.id !== first.req.id, "retry reused the JSON-RPC id");
			check(
				retry.req.params.requestState === state,
				"state not echoed exactly",
			);
			check(
				retry.req.params.inputResponses?.[k]?.action === "accept",
				"answer",
			);
			check(
				retry.req.params._meta?.["io.modelcontextprotocol/protocolVersion"] ===
					MODERN,
				"meta",
			);
			check(!(await noteIds(a.client)).includes(id), "note still listed");
			if (process.env.E2E_DUMP)
				console.log(JSON.stringify([first, retry], null, 1));
			return `2 tools/call legs, key ${k}, state ${state.length} chars echoed`;
		},
	);

	for (const action of ["decline", "cancel"] as const) {
		await scenario(`${action}: tool error, note kept`, async () => {
			answer = { action };
			const id = await newNote(a.client, `${action} me`);
			const r = await a.client.callTool({
				name: "note_delete",
				arguments: { id },
			});
			check(r.isError === true, `not an error: ${text(r)}`);
			check(text(r).includes("PERMISSION_DENIED"), text(r));
			const retry = calls(a.wire, "note_delete").at(-1);
			const sent = Object.values(retry?.req.params.inputResponses ?? {}) as {
				action?: string;
			}[];
			check(sent.length > 0, "no retry leg");
			check(
				sent.every((r) => r.action === action),
				`retry did not carry ${action}: ${JSON.stringify(sent)}`,
			);
			check((await noteIds(a.client)).includes(id), "note was deleted");
			return text(r).slice(0, 90);
		});
	}

	await scenario("headless tool (greet) on the same client", async () => {
		const n = a.asked.length;
		const r = await a.client.callTool({
			name: "greet",
			arguments: { name: "e2e" },
		});
		check(!r.isError && r.structuredContent, text(r));
		check(a.asked.length === n, "a headless tool elicited");
		const leg = calls(a.wire, "greet").at(-1);
		check(leg, "no greet leg recorded");
		check(leg?.res.result.resultType !== "input_required", "input_required");
		return JSON.stringify(r.structuredContent).slice(0, 90);
	});

	// Manual mode: the SDK hands back the input_required result, and the
	// harness plays a misbehaving client with it. Through `request`, not
	// `callTool`: 2.5.0's callTool checks the outputSchema even on an
	// input_required result (which has no structuredContent) and throws.
	const manual = (c: Client, id: string, extra: Json = {}) =>
		c.request(
			{
				method: "tools/call",
				params: { name: "note_delete", arguments: { id }, ...extra },
			},
			{ allowInputRequired: true },
		) as Promise<Json>;
	const rejection = async (p: Promise<unknown>): Promise<Json> => {
		try {
			return { ok: await p };
		} catch (e) {
			return { err: e as Json };
		}
	};
	const yes = { action: "accept", content: { confirm: true } };

	await scenario("tampered / foreign requestState rejected", async () => {
		const id = await newNote(a.client, "tamper target");
		const first = await manual(a.client, id);
		check(first.resultType === "input_required", JSON.stringify(first));
		const [k] = Object.keys(first.inputRequests);
		const state: string = first.requestState;
		const i = state.length - 2;
		const flipped =
			state.slice(0, i) + (state[i] === "A" ? "B" : "A") + state.slice(i + 1);
		const t = await rejection(
			manual(a.client, id, {
				inputResponses: { [k]: yes },
				requestState: flipped,
			}),
		);
		check(t.err?.code === -32602, `tampered: ${JSON.stringify(t)}`);
		check(String(t.err?.message).includes("requestState"), t.err?.message);
		// Bob replays alice's genuine state on his own key.
		const b = await connect(base, bob, { modern: true, elicits: true });
		const f = await rejection(
			manual(b.client, id, {
				inputResponses: { [k]: yes },
				requestState: state,
			}),
		);
		await b.client.close();
		check(f.err?.code === -32602, `foreign: ${JSON.stringify(f)}`);
		check((await noteIds(a.client)).includes(id), "note was deleted");
		// The genuine state still works for alice, exactly once.
		const ok = await manual(a.client, id, {
			inputResponses: { [k]: yes },
			requestState: state,
		});
		check(ok.structuredContent?.deleted === true, JSON.stringify(ok));
		const again = await manual(a.client, id, {
			inputResponses: { [k]: yes },
			requestState: state,
		});
		check(
			again.isError === true && JSON.stringify(again).includes("CONFLICT"),
			JSON.stringify(again),
		);
		return `tampered ${t.err.code} "${t.err.message}"; foreign ${f.err.code}; replay CONFLICT`;
	});

	await scenario(
		"2026-07-28 client without elicitation: headless",
		async () => {
			const p = await connect(base, alice, { modern: true, elicits: false });
			const id = await newNote(p.client, "plain");
			const r = await p.client.callTool({
				name: "note_delete",
				arguments: { id },
			});
			await p.client.close();
			check(
				!r.isError && (r.structuredContent as Json).deleted === true,
				text(r),
			);
			const legs = calls(p.wire, "note_delete");
			check(legs.length === 1, `${legs.length} legs`);
			return "no input_required; ran headless (destructiveHint is the host's gate)";
		},
	);

	await scenario(
		"2025-11-25 handshake session over HTTP: can_elicit false",
		async () => {
			const l = await connect(base, alice, {
				modern: false,
				elicits: true,
				answer: () => yes as Answer,
			});
			const v = l.client.getNegotiatedProtocolVersion();
			check(v && v < MODERN, `negotiated ${v}`);
			check(
				l.wire.some((e) => e.req?.method === "initialize"),
				"no initialize",
			);
			const id = await newNote(l.client, "legacy");
			const r = await l.client.callTool({
				name: "note_delete",
				arguments: { id },
			});
			check(
				!r.isError && (r.structuredContent as Json).deleted === true,
				text(r),
			);
			check(l.asked.length === 0, "legacy HTTP session was elicited");
			check(calls(l.wire, "note_delete").length === 1, "more than one leg");
			// A requestState on an older protocol version is refused, not run
			// headless (headless tools ignore the field: they never issue one).
			const id2 = await newNote(l.client, "legacy state");
			const s = await rejection(
				l.client.request({
					method: "tools/call",
					params: {
						name: "note_delete",
						arguments: { id: id2 },
						requestState: "x",
					},
				}),
			);
			check(
				s.err?.code === -32602,
				`legacy requestState: ${JSON.stringify(s)}`,
			);
			check((await noteIds(l.client)).includes(id2), "note was deleted");
			await l.client.close();
			return `protocol ${v}: headless delete, no elicitation; requestState -> ${s.err.code}`;
		},
	);

	await a.client.close();
}

// ---------------------------------------------------------------- main

const pkg = await Bun.file(
	join(import.meta.dir, "node_modules", SDK, "package.json"),
).json();
let server: Awaited<ReturnType<typeof startServer>> | undefined;
try {
	const appctl = appctlPath();
	const alice = mintKey(appctl, "alice");
	const bob = mintKey(appctl, "bob");
	server = await startServer(appctl, await freePort());
	await run(server.base, alice, bob);
} finally {
	if (server) await stopServer(server.proc);
	rmSync(dir, { recursive: true, force: true });
}
const base = server?.base;

console.log(`\nMRTR e2e: ${SDK}@${pkg.version} -> appctl serve ${base}/mcp`);
for (const r of results) {
	console.log(`${r.ok ? "PASS" : "FAIL"}  ${r.name}\n      ${r.detail}`);
}
const failed = results.filter((r) => !r.ok).length;
console.log(`\n${results.length - failed}/${results.length} passed`);
process.exit(failed ? 1 : 0);
