// Pure helpers for the Notes app: read a tool result, render the list.
// No SDK imports, so tests drive them with plain objects.

export type Note = { id: string; body: string; created_at: number };

export type Handlers = {
	add: (body: string) => void;
	remove: (id: string) => void;
};

/** The notes in a `note_list` result (structuredContent, or JSON text). */
export function extractNotes(result: unknown): Note[] | null {
	if (!result || typeof result !== "object") return null;
	const r = result as { structuredContent?: unknown; content?: unknown };
	let data: unknown = r.structuredContent;
	if (!data && Array.isArray(r.content)) {
		const text = r.content.find((c) => c?.type === "text")?.text;
		try {
			data = typeof text === "string" ? JSON.parse(text) : undefined;
		} catch {
			data = undefined;
		}
	}
	const notes = (data as { notes?: unknown } | undefined)?.notes;
	return Array.isArray(notes) ? (notes as Note[]) : null;
}

/** Render the list and the add form into `root`. */
export function render(
	root: HTMLElement,
	notes: Note[],
	on: Handlers,
	status = "",
): void {
	const doc = root.ownerDocument;
	root.replaceChildren();

	const form = doc.createElement("form");
	const input = doc.createElement("input");
	input.placeholder = "New note";
	input.setAttribute("aria-label", "New note");
	const add = doc.createElement("button");
	add.type = "submit";
	add.textContent = "Add";
	form.append(input, add);
	form.addEventListener("submit", (e) => {
		e.preventDefault();
		const body = input.value.trim();
		if (body) on.add(body);
	});
	root.append(form);

	if (notes.length === 0) {
		const p = doc.createElement("p");
		p.className = "empty";
		p.textContent = "No notes yet.";
		root.append(p);
	} else {
		const ul = doc.createElement("ul");
		for (const n of notes) {
			const li = doc.createElement("li");
			const text = doc.createElement("span");
			text.textContent = n.body;
			const del = doc.createElement("button");
			del.textContent = "Delete";
			del.setAttribute("aria-label", `Delete ${n.body}`);
			del.addEventListener("click", () => on.remove(n.id));
			li.append(text, del);
			ul.append(li);
		}
		root.append(ul);
	}

	if (status) {
		const s = doc.createElement("p");
		s.className = "status";
		s.textContent = status;
		root.append(s);
	}
}
