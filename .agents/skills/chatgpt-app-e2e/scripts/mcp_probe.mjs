// Assertion oracle for the MCP-App e2e harness (Node port of MCP-Template's
// mcp_probe.py). The verdict comes from two INDEPENDENT records, neither of
// which the model can fake by what it says:
//   1. the rendered ui:// iframe  (pw_result_<name>.json, written by Playwright
//      from the real ChatGPT-app DOM): the host rendered the app appctl served;
//   2. the tool-call record       (the Codex session rollout under
//      $CODEX_HOME/sessions this drive created, path in pw_result.session): the
//      MCP calls the app's agent actually issued to /mcp and what came back.
//
//   node mcp_probe.mjs assert <scenario.json>   # exit 0 PASS / 1 FAIL
//   node mcp_probe.mjs calls <session.jsonl>    # print the calls/results of a rollout
import { readFileSync, realpathSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";

const E2E_HOME = process.env.E2E_HOME || path.join(os.homedir(), "chatgpt-e2e");
// lib.sh exports both; the defaults match it for a probe run by hand.
const API_KEY_FILE =
	process.env.API_KEY_FILE || path.join(E2E_HOME, "rust_api_key.txt");
const MCP_URL = process.env.MCP_URL || "http://127.0.0.1:8765/mcp";

// {event: "call"|"result", tool, ok} rows from a rollout. Codex logs MCP calls in
// two shapes depending on the build: an event_msg pair (mcp_tool_call_begin/_end,
// with invocation.{server,tool}) and the model-facing response_item pair
// (function_call named after the server-qualified tool, then
// function_call_output). Read both: tool names are substring-matched.
export function sessionEvents(file) {
	let lines;
	try {
		lines = readFileSync(file, "utf8")
			.split("\n")
			.filter((l) => l.trim())
			.map((l) => JSON.parse(l));
	} catch {
		return [];
	}
	const rows = [];
	const names = new Map(); // call_id -> tool, so an output names its call
	for (const line of lines) {
		const p = line && typeof line === "object" ? (line.payload ?? line) : null;
		if (!p || typeof p !== "object") continue;
		const tool = p.invocation?.tool || p.name || names.get(p.call_id) || "";
		if (p.call_id && tool) names.set(p.call_id, tool);
		if (
			["mcp_tool_call_begin", "function_call", "custom_tool_call"].includes(
				p.type,
			)
		) {
			rows.push({ event: "call", tool });
		} else if (p.type === "mcp_tool_call_end") {
			const r = p.result;
			const ok = !(r && typeof r === "object" && ("Err" in r || r.isError));
			rows.push({ event: "result", tool, ok });
		} else if (
			["function_call_output", "custom_tool_call_output"].includes(p.type)
		) {
			rows.push({ event: "result", tool, ok: !outputIsError(p.output) });
		}
	}
	return rows;
}

// A function_call_output carries the tool result as a string (often JSON) or an
// object; an MCP error (isError: true) or a failed call (success: false) must not
// count as a round-trip.
function outputIsError(out) {
	let o = out;
	if (typeof o === "string") {
		try {
			o = JSON.parse(o);
		} catch {
			return false;
		}
	}
	if (!o || typeof o !== "object") return false;
	if (o.isError === true || o.success === false || "Err" in o) return true;
	return typeof o.content === "string" ? outputIsError(o.content) : false;
}

// One stateless 2026-07-28 request to appctl's /mcp with the harness key.
async function rpc(method, params, name) {
	const headers = {
		"content-type": "application/json",
		accept: "application/json, text/event-stream",
		"mcp-protocol-version": "2026-07-28",
		"mcp-method": method,
		"x-api-key": readFileSync(API_KEY_FILE, "utf8").trim(),
	};
	if (name) headers["mcp-name"] = name;
	const body = {
		jsonrpc: "2.0",
		id: 1,
		method,
		params: {
			...params,
			_meta: {
				"io.modelcontextprotocol/protocolVersion": "2026-07-28",
				"io.modelcontextprotocol/clientInfo": {
					name: "e2e-probe",
					version: "0",
				},
				"io.modelcontextprotocol/clientCapabilities": {},
			},
		},
	};
	const res = await fetch(MCP_URL, {
		method: "POST",
		headers,
		body: JSON.stringify(body),
		// run_test.sh does not bound this process; a stalled /mcp must fail.
		signal: AbortSignal.timeout(30_000),
	});
	const text = await res.text();
	const json = (t) => {
		try {
			return JSON.parse(t);
		} catch {
			return null;
		}
	};
	const msg =
		json(text) ??
		text
			.split("\n")
			.filter((l) => l.startsWith("data:"))
			.map((l) => json(l.slice(5).trim()))
			.find(Boolean);
	if (!res.ok || !msg || msg.error)
		throw new Error(
			`${method}: HTTP ${res.status} ${JSON.stringify(msg?.error ?? text.slice(0, 200))}`,
		);
	return msg.result;
}

// Compare as document.title would read it: entities decoded, whitespace
// collapsed.
const ENTITIES = {
	amp: "&",
	lt: "<",
	gt: ">",
	quot: '"',
	apos: "'",
	nbsp: " ",
};
const titleOf = (html) => {
	const raw = /<title>([^<]*)<\/title>/i.exec(html || "")?.[1];
	if (raw == null) return null;
	return raw
		.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (m, e) => {
			if (e[0] !== "#") return ENTITIES[e.toLowerCase()] ?? m;
			const n =
				e[1] === "x" || e[1] === "X"
					? parseInt(e.slice(2), 16)
					: Number(e.slice(1));
			return String.fromCodePoint(n);
		})
		.replace(/\s+/g, " ")
		.trim();
};

// The iframe must be the app at sc.app_uri: the tool under test declares that
// URI on /mcp, and the frame's title is the title of the HTML served there.
export async function checkAppUri(sc, pw) {
	const fails = [];
	const tool = sc.expect?.tool_called;
	try {
		const { tools = [] } = await rpc("tools/list", {});
		const t = tools.find((x) => x.name === tool);
		const declared = t?._meta?.ui?.resourceUri ?? t?._meta?.["ui/resourceUri"];
		if (declared !== sc.app_uri)
			fails.push(
				`tool '${tool}' declares app ${JSON.stringify(declared)}, scenario expects ${sc.app_uri}`,
			);
		const { contents = [] } = await rpc(
			"resources/read",
			{ uri: sc.app_uri },
			sc.app_uri,
		);
		const served = titleOf(contents[0]?.text);
		if (!served)
			fails.push(`${sc.app_uri} served no <title> to compare against`);
		else if (pw.rendered && pw.frame_title !== served)
			fails.push(
				`rendered iframe is titled ${JSON.stringify(pw.frame_title)}, but ${sc.app_uri} is ${JSON.stringify(served)}`,
			);
	} catch (e) {
		fails.push(`could not check ${sc.app_uri} on ${MCP_URL}: ${e.message}`);
	}
	return fails;
}

async function assertScenario(scenarioPath) {
	const sc = JSON.parse(readFileSync(scenarioPath, "utf8"));
	const name = path.basename(scenarioPath, ".json");
	const exp = sc.expect || {};
	const fails = [];
	let pw = {};
	try {
		pw = JSON.parse(
			readFileSync(path.join(E2E_HOME, `pw_result_${name}.json`), "utf8"),
		);
	} catch {
		/* graded as missing below */
	}

	// --- record 1: the tool calls of the Codex session this drive created ---
	const events = pw.session ? sessionEvents(pw.session) : [];
	if (!events.length) {
		console.log(
			`FAIL: no tool calls in a session created by this drive (session=${pw.session}); ` +
				"the GUI drive produced nothing to grade",
		);
		return 1;
	}
	const calls = events.filter((e) => e.event === "call").map((e) => e.tool);
	const want = exp.tool_called;
	// Without a named tool any successful output would satisfy the round-trip.
	if ((exp.round_trip ?? true) && !want) {
		console.log("FAIL: scenario sets round_trip but no expect.tool_called");
		return 1;
	}
	// A result counts only if it came back for the tool under test: a shell
	// call's output is not an /mcp round-trip.
	const gotResult = events.some(
		(e) =>
			e.event === "result" && e.ok && want && (e.tool || "").includes(want),
	);
	if (want && !calls.some((c) => (c || "").includes(want))) {
		fails.push(
			`expected tool '${want}' called; calls = ${JSON.stringify(calls)}`,
		);
	}
	// Tools the MODEL must not call, so a change the iframe is meant to cause (a
	// deleted row) cannot have come from the agent instead.
	for (const t of exp.tools_not_called || []) {
		if (calls.some((c) => (c || "").includes(t)))
			fails.push(
				`the model called '${t}' itself; calls = ${JSON.stringify(calls)}`,
			);
	}
	if ((exp.round_trip ?? true) && !gotResult) {
		fails.push(
			"expected a tool result to return from /mcp (round-trip); none observed",
		);
	}

	// --- record 2: the rendered iframe (Playwright's DOM readout) ---
	if ((exp.app_rendered ?? true) && !pw.rendered) {
		fails.push(
			`expected ui:// app rendered; pw rendered=${pw.rendered} matched=${JSON.stringify(pw.matched)} ` +
				`missing=${JSON.stringify(pw.missing)} frames=${pw.frames}`,
		);
	}
	if (sc.app_uri && (exp.app_rendered ?? true))
		fails.push(...(await checkAppUri(sc, pw)));
	// --- user-initiated click -> callServerTool -> re-render ---
	// The iframe's callServerTool goes app -> host -> /mcp without the model, so it
	// need not show in the rollout; the re-rendered DOM is the proof.
	if (exp.interaction_rendered && !pw.interacted) {
		fails.push(
			`expected in-iframe interaction to re-render; pw interacted=${pw.interacted} ` +
				`matched=${JSON.stringify(pw.interact_matched)} missing=${JSON.stringify(pw.interact_missing)} ` +
				`still_present=${JSON.stringify(pw.interact_still_present)}`,
		);
	}

	console.log(
		`scenario ${name}: tool_calls=${JSON.stringify(calls)} result_returned=${gotResult} ` +
			`app_rendered=${pw.rendered} matched=${JSON.stringify(pw.matched)} interacted=${pw.interacted} ` +
			`interact_matched=${JSON.stringify(pw.interact_matched)} app=${pw.app_uri}`,
	);
	for (const f of fails) console.log("  FAIL:", f);
	console.log(fails.length ? "RESULT: FAIL" : "RESULT: PASS");
	return fails.length ? 1 : 0;
}

// Run as a script only, so the checks can be imported on their own.
// argv[1] may be a symlink; import.meta.url is always the real path.
const main =
	!!process.argv[1] &&
	import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href;
const [cmd, arg] = main ? process.argv.slice(2) : [];
if (!main) {
	/* imported */
} else if (cmd === "assert" && arg) process.exit(await assertScenario(arg));
else if (cmd === "calls" && arg)
	for (const r of sessionEvents(arg)) console.log(JSON.stringify(r));
else {
	console.log(
		"usage: node mcp_probe.mjs assert <scenario.json> | calls <session.jsonl>",
	);
	process.exit(2);
}
