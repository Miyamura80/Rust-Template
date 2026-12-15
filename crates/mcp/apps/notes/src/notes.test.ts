import { describe, expect, it, vi } from "vitest";
import { extractNotes, render } from "./notes";

const note = { id: "n1", body: "buy milk", created_at: 1 };

describe("extractNotes", () => {
	it("reads structuredContent", () => {
		expect(extractNotes({ structuredContent: { notes: [note] } })).toEqual([
			note,
		]);
	});
	it("falls back to JSON text content", () => {
		const r = {
			content: [{ type: "text", text: JSON.stringify({ notes: [note] }) }],
		};
		expect(extractNotes(r)).toEqual([note]);
	});
	it("returns null for anything else", () => {
		expect(extractNotes(null)).toBeNull();
		expect(
			extractNotes({ content: [{ type: "text", text: "nope" }] }),
		).toBeNull();
	});
});

describe("render", () => {
	it("lists notes and wires add/delete", () => {
		const root = document.createElement("div");
		const on = { add: vi.fn(), remove: vi.fn() };
		render(root, [note], on);
		expect(root.textContent).toContain("buy milk");

		root
			.querySelector<HTMLButtonElement>('button[aria-label="Delete buy milk"]')
			?.click();
		expect(on.remove).toHaveBeenCalledWith("n1");

		const input = root.querySelector("input") as HTMLInputElement;
		input.value = "  call mom ";
		root
			.querySelector("form")
			?.dispatchEvent(new Event("submit", { cancelable: true }));
		expect(on.add).toHaveBeenCalledWith("call mom");
	});

	it("shows an empty state and a status line", () => {
		const root = document.createElement("div");
		render(
			root,
			[],
			{ add: vi.fn(), remove: vi.fn() },
			"PERMISSION_DENIED: nope",
		);
		expect(root.querySelector(".empty")?.textContent).toBe("No notes yet.");
		expect(root.querySelector(".status")?.textContent).toContain(
			"PERMISSION_DENIED",
		);
	});
});
