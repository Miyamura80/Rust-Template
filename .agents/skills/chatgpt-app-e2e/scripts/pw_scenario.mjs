// Drive one MCP-App e2e scenario through the real ChatGPT desktop app (Linux
// build) via Playwright over CDP, then ASSERT ON THE RENDERED ui:// IFRAME.
// Ported from MCP-Template's harness; targets appctl's apps (crates/mcp/apps/*).
//   node pw_scenario.mjs <scenario.json> <shotPath>
//
// Flow: type the prompt -> the app's Codex agent (GPT Luna via OpenRouter, wired by
// configure_chatgpt.sh) calls an app-returning tool -> `appctl serve` returns
// the CallToolResult with _meta.ui -> the app fetches the ui:// resource and renders
// it in a sandboxed iframe -> we locate that iframe and assert its DOM. The render
// is proof of the full round-trip (server returned the app + the iframe received
// its ontoolresult payload); nothing the model writes can produce the app's DOM.
//
// The app is launched with a CDP debug port and Playwright attaches over CDP:
// Playwright's _electron.launch() times out on this build. The turn is over when
// Codex writes `task_complete` to the session log it creates under
// $CODEX_HOME/sessions - a signal from the app itself, not from the model. That
// session file is also the tool-call record mcp_probe.mjs grades.
//
// Writes $E2E_HOME/pw_result_<name>.json for the oracle (mcp_probe.mjs) and a
// screenshot. Exits non-zero on any drive/render failure so run_test.sh aborts
// before grading (a no-op run must FAIL, never fall through to a stale verdict).
import { spawn } from "node:child_process";
import {
	existsSync,
	openSync,
	readdirSync,
	readFileSync,
	statSync,
	writeFileSync,
} from "node:fs";
import path from "node:path";
import { startWebviewProxy } from "./cdp_webview_proxy.mjs";

const PW = process.env.PLAYWRIGHT || "playwright";
const pkg = (await import(PW)).default ?? (await import(PW));
const { chromium } = pkg;

const E2E_HOME = process.env.E2E_HOME;
const BIN = process.env.CHATGPT_BIN || "/usr/lib/chatgpt/ChatGPT";
const PORT = process.env.CDP_PORT || "9333";
// The MCP App lives in a <webview> guest Playwright can't see; connect through
// a proxy that relabels it as a page (cdp_webview_proxy.mjs). Needs `ws`.
const WS_MODULE = process.env.WS_MODULE || "ws";
const TURN_TIMEOUT_MS = Number(process.env.TURN_TIMEOUT_MS || 180000);
// Isolated Codex home (lib.sh default), never the developer's ~/.codex. The app is
// launched with it in its env, so its config and rollouts both land here.
const CODEX_HOME = process.env.CODEX_HOME || path.join(E2E_HOME, "codex-home");
const SESSIONS = path.join(CODEX_HOME, "sessions");
const scenarioPath = process.argv[2];
const shot = process.argv[3];
// `{{run}}` anywhere in the scenario becomes a token unique to this drive, so a
// value the iframe writes (e.g. a new note) cannot already be on screen from an
// earlier run: only this drive's server round-trip can make it appear.
const RUN = `r${Date.now().toString(36)}`;
const sc = JSON.parse(
	readFileSync(scenarioPath, "utf8").replaceAll("{{run}}", RUN),
);
const name = path.basename(scenarioPath).replace(/\.json$/, "");
const resultPath = path.join(E2E_HOME, `pw_result_${name}.json`);

const expect = sc.expect || {};
const want = expect.dom_contains || [];
// Text that must NOT appear in the app iframe. Default catches the host failing an
// app -> server call (ext-apps renders it as "MCP error <code>: ..."), which a
// dom_contains-only check silently passes. A scenario can override with [].
const absent = expect.dom_absent ?? ["MCP error"];
const log = (...a) => console.log("[scenario]", ...a);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const interact = sc.interact || null;
const wantI = interact?.expect_dom_contains || [];
// Optional CSS-selector assertions for post-interaction DOM that plain text
// can't see (e.g. an <img src="data:image/..."> painted after a fetch).
const wantSel = interact?.expect_selectors || [];
// Text that must be GONE after the interaction (e.g. a deleted note). Only
// checked once the present-text and selector expectations hold.
const goneI = interact?.expect_dom_absent || [];
const result = {
	scenario: name,
	run: RUN,
	session: null,
	turn_complete: false,
	rendered: false,
	matched: [],
	missing: want,
	app_uri: sc.app_uri || null,
	// The rendered iframe's document title; mcp_probe checks it against the
	// app /mcp serves at app_uri, so a stray widget cannot pass for it.
	frame_title: null,
	frames: 0,
	// Second-scenario (click -> callServerTool -> re-render) fields. `interacted` is
	// the proof of a USER-initiated round-trip: the iframe called /mcp through the
	// host (bypassing the model) and the returned data re-rendered into the DOM.
	interacted: interact ? false : null,
	interact_matched: [],
	interact_missing: wantI,
	interact_sel_matched: [],
	interact_sel_missing: wantSel,
	interact_still_present: goneI,
	// true when the trusted click never re-rendered and a DOM-dispatched one was used
	click_fallback: null,
};
const writeResult = () =>
	writeFileSync(resultPath, JSON.stringify(result, null, 2));

// Every page of every context on the CDP connection. The MCP App iframe can be
// out-of-process; Playwright's Chromium CDP attach still lists it in frames().
let browser = null;
let proxy = null;
const allPages = () =>
	browser ? browser.contexts().flatMap((c) => c.pages()) : [];

// Codex session rollouts (*.jsonl), oldest first. The drive snapshots this set
// before sending the prompt, so only a file THIS turn created is ever graded.
function sessionFiles() {
	const out = [];
	const walk = (d) => {
		if (!existsSync(d)) return;
		for (const e of readdirSync(d, { withFileTypes: true })) {
			const p = path.join(d, e.name);
			if (e.isDirectory()) walk(p);
			else if (e.name.endsWith(".jsonl")) out.push(p);
		}
	};
	walk(SESSIONS);
	return out.sort((x, y) => statSync(x).mtimeMs - statSync(y).mtimeMs);
}
const newSession = (before) =>
	sessionFiles()
		.filter((f) => !before.has(f))
		.pop() || null;
const turnDone = (f) =>
	readFileSync(f, "utf8").includes('"type":"task_complete"');

// Scan every frame of every app page for the MCP App iframe. It renders in a
// *child* sandboxed iframe, so we skip each page's main frame (the host's own
// chrome, which can also contain words like "Settings") and require ALL expected
// texts - which uniquely identifies the app, not the host UI. Sandboxed
// cross-origin iframes are still readable via Playwright over CDP.
// `stale` holds frames that existed before this run's prompt: a relaunched app can
// restore the previous scenario's conversation, whose widget shows the same seed
// texts with ids the reseed already deleted, so it must never be graded or driven.
async function findAppFrame(stale = new Set()) {
	for (const win of allPages()) {
		const main = win.mainFrame();
		for (const frame of win.frames()) {
			if (frame === main) continue; // the host's own renderer, not the app iframe
			if (stale.has(frame)) continue;
			try {
				const txt = await frame.locator("body").textContent({ timeout: 1500 });
				if (txt && want.length && want.every((w) => txt.includes(w)))
					return frame;
			} catch {
				/* frame detached / navigating / not yet ready */
			}
		}
	}
	return null;
}

// The app is single-instance: a leftover renderer or helper from the previous
// scenario keeps the profile lock, so a new launch hands off to it and exits with
// no CDP port. Kill the previous drive's app first, and this one at the end; only
// processes of this harness's app are matched (its own --user-data-dir in argv, or
// the E2E_APP_PROFILE env it is launched with), never a developer's real app.
const PROFILE =
	process.env.CHATGPT_PROFILE || path.join(E2E_HOME, "chatgpt-profile");
const APP_ARG = `--user-data-dir=${PROFILE}`,
	APP_ENV = `E2E_APP_PROFILE=${PROFILE}`;
const procHas = (pid, file, entry) => {
	try {
		return readFileSync(`/proc/${pid}/${file}`, "utf8")
			.split("\0")
			.includes(entry);
	} catch {
		return false;
	}
};
const appPids = () =>
	readdirSync("/proc").filter(
		(p) =>
			/^\d+$/.test(p) &&
			+p !== process.pid &&
			(procHas(p, "cmdline", APP_ARG) || procHas(p, "environ", APP_ENV)),
	);
const killApp = () => {
	for (const p of appPids())
		try {
			process.kill(+p, "SIGKILL");
		} catch {}
};
killApp();
for (let i = 0; i < 20; i++) {
	if (appPids().length === 0) break;
	await sleep(500);
}
const app = spawn(
	BIN,
	[
		"--no-sandbox",
		"--disable-gpu",
		"--disable-dev-shm-usage",
		`--remote-debugging-port=${PORT}`,
		"--window-size=1400,900",
		APP_ARG,
	],
	{
		env: {
			...process.env,
			CODEX_HOME,
			E2E_APP_PROFILE: PROFILE,
			LIBGL_ALWAYS_SOFTWARE: "1",
		},
		detached: true,
		// The app's own log, for when a launch never opens its CDP port.
		stdio: [
			"ignore",
			...Array(2).fill(
				openSync(`${shot || path.join(E2E_HOME, name)}.app.log`, "w"),
			),
		],
	},
);
// When run_test.sh is recording the display (E2E_VIDEO=1), hold on each
// milestone so the video is watchable.
const linger = (w) =>
	process.env.E2E_VIDEO === "1"
		? w.waitForTimeout(2500).catch(() => {})
		: Promise.resolve();
let ok = false;
let win = null;
let before = new Set();
try {
	for (let i = 0; i < 60 && !browser; i++) {
		proxy ??= await startWebviewProxy(PORT, WS_MODULE);
		browser = await chromium.connectOverCDP(proxy.url).catch(() => null);
		if (!browser) await sleep(1000);
	}
	if (!browser)
		throw new Error(`no CDP endpoint on :${PORT} (see ${shot}.app.log)`);
	for (let i = 0; i < 60 && !win; i++) {
		win = allPages().find((p) => p.url().startsWith("app://"));
		if (!win) await sleep(1000);
	}
	if (!win) throw new Error("app window never opened");
	await win.setViewportSize({ width: 1400, height: 900 }).catch(() => {});

	// First launch in a fresh CODEX_HOME walks through onboarding: "Which best
	// describes your work?" (no Skip: pick a role, Continue), a "Skip setup?" dialog
	// ("Go to ChatGPT"), "Import work from other AI apps" (Skip). The state persists
	// in CODEX_HOME, so later launches go straight in.
	// Visible only: the app alternates home layouts ("Work with ChatGPT" vs. "Do
	// anything" with a project bar), and in the latter the first match is hidden.
	const box = win
		.locator('[contenteditable="true"], textarea')
		.filter({ visible: true })
		.first();
	for (let i = 0; i < 10; i++) {
		if (await box.isVisible().catch(() => false)) break;
		const go = win.getByText("Go to ChatGPT", { exact: true }).first();
		const skip = win.getByText("Skip", { exact: true }).first();
		if (await go.isVisible().catch(() => false)) await go.click();
		else if (await skip.isVisible().catch(() => false)) await skip.click();
		else {
			const role = win.getByText("Operations", { exact: true }).first();
			if (await role.isVisible().catch(() => false)) await role.click();
			const cont = win
				.getByRole("button", { name: "Continue", exact: true })
				.first();
			if (await cont.isEnabled({ timeout: 1000 }).catch(() => false))
				await cont.click().catch(() => {});
		}
		await win.waitForTimeout(2500);
	}
	await win
		.getByText("New chat", { exact: true })
		.first()
		.click({ timeout: 10000 })
		.catch(() => {});
	await box.waitFor({ timeout: 30000 });
	// The picker label paints after the composer, and the first text match is a
	// hidden copy, so wait for the first VISIBLE match rather than sample it.
	const model = await win
		.getByText("GPT Luna", { exact: false })
		.filter({ visible: true })
		.first()
		.waitFor({ timeout: 15000 })
		.then(() => true)
		.catch(() => false);
	if (!model)
		throw new Error(
			"model picker does not show GPT Luna - rerun configure_chatgpt.sh",
		);

	before = new Set(sessionFiles());
	const staleFrames = new Set(allPages().flatMap((w) => w.frames()));
	await box.click();
	await win.keyboard.insertText(sc.prompt);
	await win.keyboard.press("Enter");
	log("prompt sent:", sc.prompt);

	// Poll for the app iframe to render (model turn + tool round-trip + ui:// fetch
	// + mount). A real model is slower than the old mock, so this shares the turn
	// budget; once the turn has completed with no frame, a short grace window
	// covers a host that mounts the iframe just after the reply paints.
	let frame = null;
	const frameDeadline = Date.now() + TURN_TIMEOUT_MS;
	let doneAt = null;
	while (!frame && Date.now() < frameDeadline) {
		frame = await findAppFrame(staleFrames);
		if (frame) break;
		const f = newSession(before);
		if (f && turnDone(f)) {
			doneAt ??= Date.now();
			if (Date.now() - doneAt > 15000) break;
		}
		await win.waitForTimeout(1000);
	}
	result.frames = allPages().reduce((n, w) => n + w.frames().length, 0);
	if (frame) result.frame_title = await frame.title().catch(() => null);

	if (frame) {
		// Let mount-time server calls (e.g. the Notes app's note_list refresh) settle first, so a
		// host-side rejection has rendered before we grade the DOM.
		await win.waitForTimeout(1500);
		const body = await frame
			.locator("body")
			.textContent({ timeout: 4000 })
			.catch(() => "");
		result.matched = want.filter((t) => body.includes(t));
		result.missing = want.filter((t) => !body.includes(t));
		result.forbidden = absent.filter((t) => body.includes(t));
		result.rendered =
			result.matched.length === want.length &&
			want.length > 0 &&
			!result.forbidden.length;
		log(
			`app iframe found; matched [${result.matched}] missing [${result.missing}]` +
				(result.forbidden.length
					? ` FORBIDDEN present [${result.forbidden}]`
					: ""),
		);
		// Screenshot the app iframe's owning window so the shot shows the rendered app.
		const ownWin = allPages().find((w) => w.frames().includes(frame)) || win;
		// Evidence, not a verdict: while the host lays the reply out it can resize the
		// app's <webview> to 0 width for a moment ("Cannot take screenshot with 0
		// width"), so retry briefly and never fail the drive over a screenshot.
		const shootApp = async () => {
			for (let i = 0; i < 5; i++) {
				if (
					await ownWin.screenshot({ path: shot }).then(
						() => true,
						() => false,
					)
				)
					return;
				await win.waitForTimeout(1000);
			}
			log("app screenshot skipped (the host kept the webview at 0 width)");
		};
		if (shot) {
			await shootApp();
			// the whole host window too: the app in context, inline in the chat
			await win
				.screenshot({ path: shot.replace(/\.png$/, ".host.png") })
				.catch(() => {});
			log("screenshot ->", shot);
		}
		await linger(ownWin);

		// --- optional in-iframe interaction (scenario 2: click -> re-render) ---
		// Drive a real control INSIDE the sandboxed app iframe, then assert the DOM
		// that only the server's response can produce. The iframe's callServerTool
		// goes app -> host -> /mcp directly (NOT through the model), so a matched
		// re-render is proof of a genuine user-initiated round-trip - unfakeable here.
		if (result.rendered && interact) {
			try {
				if (interact.fill)
					await frame
						.locator(interact.fill.selector)
						.first()
						.fill(interact.fill.value, { timeout: 6000 });
				// Optional checkbox tick (e.g. a consent box). The host
				// auto-resizes the iframe while pages render, so a coordinate-based
				// click can land stale; fall back to a DOM-dispatched click (fires
				// the same change event React listens to) when Playwright's check
				// can't get a stable hit.
				if (interact.check) {
					const box = frame.locator(interact.check.selector).first();
					await box
						.check({ timeout: 6000, force: true })
						.catch(() => box.evaluate((el) => el.click()));
				}
				if (interact.click) {
					const btn = interact.click.selector
						? frame.locator(interact.click.selector).first()
						: frame.getByText(interact.click.text, { exact: false }).first();
					// Host auto-resizes the iframe while pages render; a first click
					// can land on stale coordinates. Same fallback as the check step.
					await btn
						.click({ timeout: 6000 })
						.catch(() => btn.click({ timeout: 6000, force: true }));
				}
				let ibody = "";
				const grade = async () => {
					ibody = await frame
						.locator("body")
						.textContent({ timeout: 2000 })
						.catch(() => "");
					result.interact_matched = wantI.filter((t) => ibody.includes(t));
					result.interact_missing = wantI.filter((t) => !ibody.includes(t));
					result.interact_still_present = goneI.filter((t) =>
						ibody.includes(t),
					);
					const selHits = [];
					for (const sel of wantSel)
						selHits.push(
							(await frame
								.locator(sel)
								.count()
								.catch(() => 0)) > 0
								? sel
								: null,
						);
					result.interact_sel_matched = wantSel.filter(
						(s, j) => selHits[j] === s,
					);
					result.interact_sel_missing = wantSel.filter(
						(s, j) => selHits[j] !== s,
					);
				};
				const pending = () =>
					result.interact_missing.length ||
					result.interact_sel_missing.length ||
					result.interact_still_present.length;
				for (let i = 0; i < 30 && pending(); i++) {
					await grade();
					if (!pending()) break;
					// The host can hold the app's <webview> at 0 width, or the app can
					// overflow the chat column, so a coordinate click lands nowhere
					// and fails silently. After ~6s with no re-render, dispatch the
					// click on the element itself: the app's own handler still runs
					// callServerTool through the host to /mcp, so the re-render is
					// still only producible by the server. Recorded in pw_result.
					if (i === 8 && interact.click && !result.click_fallback) {
						const target = interact.click.selector
							? frame.locator(interact.click.selector).first()
							: frame.getByText(interact.click.text, { exact: false }).first();
						result.click_fallback = await target
							.evaluate((el) => el.click(), undefined, { timeout: 3000 })
							.then(
								() => true,
								() => false,
							);
						log(`click fallback (DOM dispatch): ${result.click_fallback}`);
					}
					await win.waitForTimeout(700);
				}
				// Same settle as the render phase: an error that lands just after the
				// success text must still fail the run, and so must a removed row that
				// comes back.
				await win.waitForTimeout(1500);
				await grade();
				result.interact_forbidden = absent.filter((t) => ibody.includes(t));
				result.interacted =
					!result.interact_forbidden.length &&
					(wantI.length > 0 || wantSel.length > 0 || goneI.length > 0) &&
					!pending();
				log(
					`interaction: matched [${result.interact_matched}] missing [${result.interact_missing}]` +
						(goneI.length
							? ` still present [${result.interact_still_present}]`
							: "") +
						(wantSel.length
							? ` selectors matched [${result.interact_sel_matched}] missing [${result.interact_sel_missing}]`
							: ""),
				);
				if (shot) await shootApp(); // reshoot the post-interaction DOM
				await linger(ownWin);
			} catch (e) {
				log("interaction ERROR", e.message.split("\n")[0]);
			}
		}
	} else {
		log("app iframe NOT found in any window/frame; dumping frame tree:");
		for (const w of allPages()) {
			for (const f of w.frames()) {
				let snip = "";
				try {
					snip = (await f.locator("body").textContent({ timeout: 1500 }))
						.replace(/\s+/g, " ")
						.slice(0, 120);
				} catch (e) {
					snip = `<no-text: ${e.message.split("\n")[0]}>`;
				}
				log(
					`  frame url=${f.url().slice(0, 80)} main=${f === w.mainFrame()} text="${snip}"`,
				);
			}
		}
		if (shot) {
			await win.screenshot({ path: shot }).catch(() => {});
		}
	}

	// The tool-call record: the session file this turn created, once Codex has
	// marked it complete (bounded; an unfinished file is still recorded, and the
	// oracle grades whatever calls it holds).
	const turnDeadline = Date.now() + 60000;
	while (Date.now() < turnDeadline) {
		const f = newSession(before);
		if (f && turnDone(f)) {
			result.turn_complete = true;
			break;
		}
		await win.waitForTimeout(1000);
	}
	result.session = newSession(before);
	log(`session: ${result.session} (turn_complete=${result.turn_complete})`);

	writeResult();
	ok =
		result.rendered && result.turn_complete && (!interact || result.interacted);
	const why = !result.turn_complete
		? "the Codex turn never completed"
		: !result.rendered
			? result.forbidden?.length
				? `app shows forbidden text [${result.forbidden}]`
				: "app not rendered / DOM mismatch"
			: interact && !result.interacted
				? result.interact_forbidden?.length
					? `interaction shows forbidden text [${result.interact_forbidden}]`
					: "interaction did not re-render"
				: interact
					? "app rendered + interaction re-rendered"
					: "app rendered";
	console.log(ok ? `DRIVE: OK (${why})` : `DRIVE: FAIL (${why})`);
} catch (e) {
	console.log("DRIVE: ERROR", e.message.split("\n")[0]);
	result.session = newSession(before);
	writeResult();
	try {
		if (shot && win) await win.screenshot({ path: shot });
	} catch {}
} finally {
	await browser?.close().catch(() => {});
	proxy?.close();
	try {
		process.kill(-app.pid, "SIGKILL");
	} catch {}
	killApp();
}
process.exit(ok ? 0 : 1);
