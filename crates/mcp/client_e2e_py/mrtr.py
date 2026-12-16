# /// script
# requires-python = ">=3.12"
# dependencies = ["mcp==2.3.0"]
# ///
"""Real-client e2e for 2026-07-28 multi round-trip elicitation (MRTR) on
`appctl serve`'s /mcp, driven by the official MCP Python SDK (`mcp`, pinned
above and in mrtr.py.lock).

A second, independent client next to the TypeScript one in
crates/mcp/client_e2e/. Starts appctl serve on a free port with a throwaway
SQLite DB and auth on, mints API keys (alice, bob), then runs the scenarios
below. Every HTTP exchange is recorded, so the assertions check what went
over the wire, not only what the SDK returned.

Run: make test_mcp_client_e2e_py (or `uv run --locked mrtr.py` here;
APPCTL=<path> skips the cargo build).
"""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import traceback
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from importlib.metadata import version
from pathlib import Path
from typing import Any

import httpx2
import mcp.types as types
from mcp.client import Client
from mcp.client.streamable_http import streamable_http_client
from mcp.shared.exceptions import MCPError

REPO = Path(__file__).resolve().parents[3]
MODERN = "2026-07-28"
INVALID_PARAMS = -32602

Answer = Callable[[types.ElicitRequestFormParams], types.ElicitResult]

# ---------------------------------------------------------------- server


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def appctl_path() -> str:
    if os.environ.get("APPCTL"):
        return os.environ["APPCTL"]
    subprocess.run(["cargo", "build", "-q", "-p", "appctl"], cwd=REPO, check=True)
    # Cargo resolves a relative CARGO_TARGET_DIR against its cwd (REPO).
    target = REPO / os.environ.get("CARGO_TARGET_DIR", "target")
    return str(target / "debug" / "appctl")


def server_env(db_dir: str) -> dict[str, str]:
    return {
        **os.environ,
        "APP__DATABASE__URL": f"sqlite://{db_dir}/e2e.db?mode=rwc",
        "APP__AUTH__ENABLED": "true",
        "RUST_LOG": os.environ.get("RUST_LOG", "warn"),
    }


def mint_key(appctl: str, env: dict[str, str], user: str) -> str:
    args = json.dumps({"user_id": user, "name": "mcp-client-e2e-py"})
    out = subprocess.run(
        [appctl, "call", "api_key_create", "--args", args],
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(out.stdout)["api_key"]


def start_server(appctl: str, env: dict[str, str], port: int) -> tuple[subprocess.Popen[bytes], str]:
    proc = subprocess.Popen([appctl, "serve", "--host", "127.0.0.1", "--port", str(port)], env=env)
    base = f"http://127.0.0.1:{port}"
    for _ in range(100):
        if proc.poll() is not None:
            raise RuntimeError("appctl serve exited")
        try:
            if httpx2.get(f"{base}/healthz", trust_env=False).status_code == 200:
                return proc, base
        except httpx2.TransportError:
            pass  # not listening yet
        time.sleep(0.1)
    stop_server(proc)
    raise RuntimeError("appctl serve did not become healthy")


def stop_server(proc: subprocess.Popen[bytes]) -> None:
    """Kill the server and wait for it, so its database is closed."""
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


# ---------------------------------------------------------------- client


@dataclass
class Exchange:
    req: dict[str, Any]
    res: dict[str, Any] | None
    status: int


@dataclass
class Conn:
    client: Client
    http: httpx2.AsyncClient
    wire: list[Exchange] = field(default_factory=list)
    asked: list[types.ElicitRequestFormParams] = field(default_factory=list)

    def calls(self, tool: str) -> list[Exchange]:
        return [
            e
            for e in self.wire
            if e.req.get("method") == "tools/call" and e.req.get("params", {}).get("name") == tool
        ]

    async def close(self) -> None:
        await self.client.__aexit__(None, None, None)
        await self.http.aclose()


async def connect(base: str, key: str, *, mode: str = "auto", answer: Answer | None = None) -> Conn:
    """A real SDK client whose JSON-RPC traffic is recorded. With `answer`
    it declares elicitation and answers every form through it."""
    wire: list[Exchange] = []

    async def record(response: httpx2.Response) -> None:
        req = response.request
        if req.method != "POST":
            return
        body = None
        if "json" in response.headers.get("content-type", ""):
            await response.aread()
            body = response.json()
        wire.append(Exchange(json.loads(req.content), body, response.status_code))

    http = httpx2.AsyncClient(
        headers={"Authorization": f"Bearer {key}"},
        event_hooks={"response": [record]},
        trust_env=False,
        timeout=30,
    )
    conn = Conn(client=None, http=http, wire=wire)  # type: ignore[arg-type]

    async def on_elicit(_ctx: Any, params: types.ElicitRequestParams) -> types.ElicitResult:
        assert isinstance(params, types.ElicitRequestFormParams), params
        conn.asked.append(params)
        assert answer is not None
        return answer(params)

    client = Client(
        streamable_http_client(f"{base}/mcp", http_client=http),
        mode=mode,  # type: ignore[arg-type]
        elicitation_callback=on_elicit if answer else None,
        client_info=types.Implementation(name="mcp-client-e2e-py", version="0"),
        cache=None,
    )
    await client.__aenter__()
    conn.client = client
    return conn


def schema(params: types.ElicitRequestFormParams) -> dict[str, Any]:
    s = params.requested_schema
    return s if isinstance(s, dict) else s.model_dump(by_alias=True, exclude_none=True)


def host(pick: str | None = None, confirm: bool = True, round2: str = "accept") -> Answer:
    """A host that picks the note titled `pick` (or the first) and then
    answers the confirmation with `round2`."""

    def answer(p: types.ElicitRequestFormParams) -> types.ElicitResult:
        props = schema(p)["properties"]
        if "id" in props:
            options = props["id"]["oneOf"]
            chosen = next((o for o in options if o["title"] == pick), options[0])
            return types.ElicitResult(action="accept", content={"id": chosen["const"]})
        if round2 != "accept":
            return types.ElicitResult(action=round2)  # type: ignore[arg-type]
        return types.ElicitResult(action="accept", content={"confirm": confirm})

    return answer


async def new_note(c: Client, body: str) -> str:
    r = await c.call_tool("note_create", {"body": body})
    assert not r.is_error, r
    return r.structured_content["id"]


async def note_bodies(c: Client) -> list[str]:
    r = await c.call_tool("note_list", {"limit": 100})
    return sorted(n["body"] for n in r.structured_content["notes"])


def text(r: types.CallToolResult) -> str:
    return " ".join(getattr(b, "text", "") for b in r.content)


# ---------------------------------------------------------------- scenarios

results: list[tuple[str, bool, str]] = []


async def scenario(name: str, body: Callable[[], Awaitable[str]]) -> None:
    try:
        results.append((name, True, await body()))
    except Exception as e:  # noqa: BLE001
        # A harness boundary: any failure is reported as this scenario's FAIL.
        detail = "".join(traceback.format_exception_only(e)).strip()
        results.append((name, False, detail))


async def rejected(coro: Awaitable[Any]) -> MCPError:
    try:
        r = await coro
    except MCPError as e:
        return e
    raise AssertionError(f"not rejected: {r}")


async def run(base: str, alice: str, bob: str) -> None:  # noqa: PLR0915
    choice: dict[str, Answer] = {"now": host()}
    a = await connect(base, alice, answer=lambda p: choice["now"](p))
    tag = "py"

    async def negotiates() -> str:
        v = a.client.protocol_version
        assert v == MODERN, v
        assert any(e.req.get("method") == "server/discover" for e in a.wire), "no server/discover"
        tools = (await a.client.list_tools()).tools
        d = next(t for t in tools if t.name == "note_delete")
        assert d.annotations and d.annotations.destructive_hint is True, d
        assert "id" not in (d.input_schema.get("required") or []), d.input_schema
        return f"protocol {v}, {len(tools)} tools"

    await scenario("negotiates 2026-07-28 via server/discover", negotiates)

    async def two_rounds() -> str:
        choice["now"] = host(pick=f"{tag} alpha")
        await new_note(a.client, f"{tag} alpha")
        await new_note(a.client, f"{tag} beta")
        before = len(a.asked)
        r = await a.client.call_tool("note_delete", {})
        assert not r.is_error, text(r)
        assert r.structured_content == {"deleted": True}, r
        q0, q1 = a.asked[before:]
        assert q0.message == "Which note should be deleted?", q0.message
        titles = sorted(o["title"] for o in schema(q0)["properties"]["id"]["oneOf"])
        assert titles == [f"{tag} alpha", f"{tag} beta"], titles
        assert q1.message == f'Delete note "{tag} alpha"? This cannot be undone.', q1.message
        legs = a.calls("note_delete")[-3:]
        assert [e.res["result"].get("resultType") for e in legs] == [
            "input_required",
            "input_required",
            "complete",
        ], [e.res for e in legs]
        for prev, nxt, key in ((legs[0], legs[1], "q0"), (legs[1], legs[2], "q1")):
            assert list(prev.res["result"]["inputRequests"]) == [key]
            assert nxt.req["params"]["requestState"] == prev.res["result"]["requestState"], "state not echoed"
            assert list(nxt.req["params"]["inputResponses"]) == [key], nxt.req["params"]
            assert nxt.req["id"] != prev.req["id"], "retry reused the JSON-RPC id"
        assert await note_bodies(a.client) == [f"{tag} beta"]
        return "3 tools/call legs (q0 pick, q1 confirm, result); alpha deleted, beta kept"

    await scenario("multi-question accept: pick then confirm, two rounds", two_rounds)

    async def single() -> str:
        choice["now"] = host()
        nid = await new_note(a.client, f"{tag} by id")
        before = len(a.asked)
        legs = len(a.calls("note_delete"))
        r = await a.client.call_tool("note_delete", {"id": nid})
        assert r.structured_content == {"deleted": True}, text(r)
        assert len(a.asked) == before + 1 and nid in a.asked[-1].message
        assert len(a.calls("note_delete")) == legs + 2, "one input round, then the result"
        return "one round with an id"

    await scenario("single-question accept (id given)", single)

    def decline_all(_p: types.ElicitRequestFormParams) -> types.ElicitResult:
        return types.ElicitResult(action="decline")

    for when, ans, needle in (
        ("round 1", decline_all, "did not pick"),
        ("round 2", host(round2="decline"), "did not confirm"),
        ("round 2 (cancel)", host(round2="cancel"), "did not confirm"),
    ):

        async def decline(when: str = when, ans: Answer = ans, needle: str = needle) -> str:
            choice["now"] = ans
            body = f"{tag} keep {when}"
            await new_note(a.client, body)
            r = await a.client.call_tool("note_delete", {})
            assert r.is_error, text(r)
            assert "PERMISSION_DENIED" in text(r) and needle in text(r), text(r)
            assert body in await note_bodies(a.client), "note was deleted"
            return text(r)[:80]

        await scenario(f"decline at {when}: tool error, note kept", decline)

    async def tampered() -> str:
        await new_note(a.client, f"{tag} tamper")
        s = a.client.session
        first = await s.call_tool("note_delete", {}, allow_input_required=True)
        assert isinstance(first, types.InputRequiredResult), first
        state = first.request_state
        assert state
        opts = first.input_requests["q0"].params.requested_schema
        pick = (opts if isinstance(opts, dict) else opts.model_dump(by_alias=True))["properties"]["id"]["oneOf"][0]
        q0 = {"q0": types.ElicitResult(action="accept", content={"id": pick["const"]})}
        i = len(state) - 2
        flipped = state[:i] + ("B" if state[i] == "A" else "A") + state[i + 1 :]
        t = await rejected(
            s.call_tool("note_delete", {}, input_responses=q0, request_state=flipped, allow_input_required=True)
        )
        assert t.code == INVALID_PARAMS and "requestState" in t.message, t
        b = await connect(base, bob, answer=host())
        try:
            f = await rejected(
                b.client.session.call_tool(
                    "note_delete", {}, input_responses=q0, request_state=state, allow_input_required=True
                )
            )
        finally:
            await b.close()
        assert f.code == INVALID_PARAMS, f
        # The genuine state still works: round 2, then the delete, once.
        second = await s.call_tool(
            "note_delete", {}, input_responses=q0, request_state=state, allow_input_required=True
        )
        assert isinstance(second, types.InputRequiredResult), second
        assert list(second.input_requests) == ["q1"], second
        yes = {"q1": types.ElicitResult(action="accept", content={"confirm": True})}
        st2 = second.request_state
        done = await s.call_tool("note_delete", {}, input_responses=yes, request_state=st2, allow_input_required=True)
        assert isinstance(done, types.CallToolResult) and done.structured_content == {"deleted": True}, done
        again = await s.call_tool("note_delete", {}, input_responses=yes, request_state=st2, allow_input_required=True)
        assert isinstance(again, types.CallToolResult) and again.is_error and "CONFLICT" in text(again), again
        # The round-1 state replayed after the flow finished: q1 is asked
        # again, but confirming it cannot run the command a second time.
        fork = await s.call_tool("note_delete", {}, input_responses=q0, request_state=state, allow_input_required=True)
        assert isinstance(fork, types.InputRequiredResult), fork
        late = await s.call_tool(
            "note_delete", {}, input_responses=yes, request_state=fork.request_state, allow_input_required=True
        )
        assert isinstance(late, types.CallToolResult) and "CONFLICT" in text(late), late
        return f'tampered {t.code} "{t.message}"; foreign {f.code}; replayed final and round-1 state: CONFLICT'

    await scenario("tampered / foreign / replayed requestState", tampered)

    async def plain_modern() -> str:
        p = await connect(base, alice)
        try:
            nid = await new_note(p.client, f"{tag} plain")
            r = await p.client.call_tool("note_delete", {"id": nid})
            assert r.structured_content == {"deleted": True}, text(r)
            assert len(p.calls("note_delete")) == 1
            r = await p.client.call_tool("note_delete", {})
            assert r.is_error and "INVALID_INPUT" in text(r), text(r)
        finally:
            await p.close()
        return "headless delete by id; no id -> INVALID_INPUT (cannot be asked)"

    await scenario("2026-07-28 client without elicitation: headless", plain_modern)

    async def legacy() -> str:
        sent: list[str] = []

        def ans(p: types.ElicitRequestFormParams) -> types.ElicitResult:
            sent.append(p.message)
            return host()(p)

        l = await connect(base, alice, mode="legacy", answer=ans)
        try:
            v = l.client.protocol_version
            assert v < MODERN, v
            assert any(e.req.get("method") == "initialize" for e in l.wire), "no initialize"
            nid = await new_note(l.client, f"{tag} legacy")
            r = await l.client.call_tool("note_delete", {"id": nid})
            assert r.structured_content == {"deleted": True}, text(r)
            r = await l.client.call_tool("note_delete", {})
            assert r.is_error and "INVALID_INPUT" in text(r), text(r)
            assert not sent, f"legacy HTTP session was elicited: {sent}"
            assert len(l.calls("note_delete")) == 2
            nid2 = await new_note(l.client, f"{tag} legacy state")
            e = await rejected(l.client.session.call_tool("note_delete", {"id": nid2}, request_state="x"))
            assert e.code == INVALID_PARAMS, e
            assert f"{tag} legacy state" in await note_bodies(l.client)
        finally:
            await l.close()
        return f"protocol {v}: headless delete, never elicited; requestState -> {e.code}"

    await scenario("2025-11-25 handshake session over HTTP: can_elicit false", legacy)

    await a.close()


# ---------------------------------------------------------------- main


def main() -> int:
    db_dir = tempfile.mkdtemp(prefix="mcp-client-e2e-py-")
    env = server_env(db_dir)
    proc = None
    base = ""
    try:
        appctl = appctl_path()
        alice = mint_key(appctl, env, "alice")
        bob = mint_key(appctl, env, "bob")
        proc, base = start_server(appctl, env, free_port())
        asyncio.run(run(base, alice, bob))
    finally:
        if proc:
            stop_server(proc)
        shutil.rmtree(db_dir, ignore_errors=True)
    print(f"\nMRTR e2e: mcp (Python SDK) {version('mcp')} -> appctl serve {base}/mcp")
    for name, ok, detail in results:
        print(f"{'PASS' if ok else 'FAIL'}  {name}\n      {detail}")
    failed = sum(1 for _, ok, _ in results if not ok)
    print(f"\n{len(results) - failed}/{len(results)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
