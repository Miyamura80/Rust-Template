import { App } from "@modelcontextprotocol/ext-apps";
import { extractNotes, type Note, render } from "./notes";

const root = document.getElementById("root") as HTMLElement;
const app = new App({ name: "notes", version: "0.1.0" });
let notes: Note[] = [];

function show(status = ""): void {
	render(root, notes, { add, remove }, status);
}

async function refresh(): Promise<void> {
	const result = await app.callServerTool({ name: "note_list", arguments: {} });
	notes = extractNotes(result) ?? notes;
	show();
}

async function run(name: string, args: Record<string, unknown>): Promise<void> {
	const result = await app.callServerTool({ name, arguments: args });
	if (result.isError) {
		const text = result.content.find((c) => c.type === "text");
		show(text && "text" in text ? text.text : `${name} failed`);
		return;
	}
	await refresh();
}

function add(body: string): void {
	void run("note_create", { body });
}

function remove(id: string): void {
	void run("note_delete", { id });
}

// The initiating note_list result arrives as the first tool result.
app.ontoolresult = (result) => {
	notes = extractNotes(result) ?? notes;
	show();
};

app.connect().then(
	() => show(),
	(err) => {
		root.textContent = `Connection failed: ${err}`;
	},
);
