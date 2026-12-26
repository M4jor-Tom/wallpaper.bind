// pi's adapter runs the shared formatter after a write or an edit, and turns a
// failed end-of-turn check into one continuation per run.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { accessSync, constants, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { test } from "node:test";
import { promisify } from "node:util";
import adapter from "./extensions/hooks.ts";

const root = join(import.meta.dirname, "..");

// The adapter's handlers, registered on a pi whose exec is the given one.
function wired(exec: (command: string, args: string[]) => Promise<object>) {
	const handlers: Record<string, (event: object, ctx: object) => unknown> = {};
	adapter({ on: (name: string, handler: never) => (handlers[name] = handler), exec } as never);
	return (name: string, event: object) => handlers[name](event, { cwd: "/work" });
}

test("a write or an edit formats the file it names", async () => {
	const calls: string[][] = [];
	const emit = wired(async (command, args) => {
		calls.push([command, ...args]);
		return { code: 0, stderr: "" };
	});
	await emit("tool_result", { toolName: "bash", input: { command: "ls" }, isError: false });
	await emit("tool_result", { toolName: "write", input: { path: "src/lib.rs" }, isError: true });
	assert.deepEqual(calls, []);
	await emit("tool_result", { toolName: "write", input: { path: "src/lib.rs" }, isError: false });
	await emit("tool_result", { toolName: "edit", input: { path: "/abs/main.rs" }, isError: false });
	assert.deepEqual(calls, [
		[calls[0][0], "/work/src/lib.rs"],
		[calls[0][0], "/abs/main.rs"],
	]);
});

test("a failed end-of-turn check sends the agent back once per run", async () => {
	const calls: string[] = [];
	let code = 0;
	const emit = wired(async (command) => {
		calls.push(command);
		return { code, stderr: "make check failed: boom\n" };
	});
	const earlier = { type: "custom", customType: "earlier" };
	const settle = (outcome = "completed") => emit("agent_before_settle", { entries: [earlier], outcome });
	const failure = { type: "custom_message", customType: "stop-check", content: "make check failed: boom\n", display: true };
	const sentBack = { entries: [earlier, failure], continue: true };

	assert.equal(await settle("error"), undefined);
	assert.equal(calls.length, 0);
	assert.equal(await settle(), undefined);
	code = 2;
	assert.deepEqual(await settle(), sentBack);
	assert.equal(await settle(), undefined);
	assert.equal(calls.length, 2);
	await emit("agent_settled", {});
	assert.deepEqual(await settle(), sentBack);
	accessSync(calls[0], constants.X_OK);
});

const run = promisify(execFile);

// In cargo's ignored build directory: nothing there is ever committed.
function scratch(t: { after: (fn: () => void) => void }): string {
	mkdirSync(join(root, "target"), { recursive: true });
	const dir = mkdtempSync(join(root, "target/hooks-"));
	t.after(() => rmSync(dir, { recursive: true }));
	return dir;
}

test("the formatter it names works from any directory", async (t) => {
	const file = join(scratch(t), "ugly.rs");
	writeFileSync(file, "fn  f( ) {}\n");
	process.chdir(tmpdir());
	await wired(run)("tool_result", { toolName: "write", input: { path: file }, isError: false });
	assert.equal(readFileSync(file, "utf-8"), "fn f() {}\n");
});

test("a file of another kind or outside the repository reaches neither Nix nor rustfmt", async (t) => {
	const dir = scratch(t);
	const outside = mkdtempSync(join(tmpdir(), "hooks-"));
	t.after(() => rmSync(outside, { recursive: true }));
	for (const tool of ["nix", "rustfmt"]) writeFileSync(join(dir, tool), "#!/bin/sh\nexit 97\n", { mode: 0o755 });
	const env = { ...process.env, PATH: dir + delimiter + process.env.PATH };
	const emit = wired((command, args) => run(command, args, { env }));
	const write = async (path: string) => {
		writeFileSync(path, "fn  f( ) {}\n");
		await emit("tool_result", { toolName: "write", input: { path }, isError: false });
	};
	await write(join(dir, "notes.md"));
	await write(join(outside, "ugly.rs"));
	// The control: the same call on a Rust file of the repository does reach the stub.
	await assert.rejects(write(join(dir, "ugly.rs")));
});
