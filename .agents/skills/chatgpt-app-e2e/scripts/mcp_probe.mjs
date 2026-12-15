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
import { readFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

const E2E_HOME = process.env.E2E_HOME || path.join(os.homedir(), "chatgpt-e2e");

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

function assertScenario(scenarioPath) {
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

const [cmd, arg] = process.argv.slice(2);
if (cmd === "assert" && arg) process.exit(assertScenario(arg));
else if (cmd === "calls" && arg)
	for (const r of sessionEvents(arg)) console.log(JSON.stringify(r));
else {
	console.log(
		"usage: node mcp_probe.mjs assert <scenario.json> | calls <session.jsonl>",
	);
	process.exit(2);
}
