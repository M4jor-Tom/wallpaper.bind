// Claude Code's settings: an edited Rust file is formatted, and the
// end-of-turn check they name is there to run.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

const root = join(import.meta.dirname, "..");

test("the after-edit hook formats an edited Rust file", (t) => {
	const { hooks } = JSON.parse(readFileSync(join(root, ".claude/settings.json"), "utf-8"));
	const sh = (script: string, input = "") =>
		spawnSync("sh", ["-c", script], { env: { ...process.env, CLAUDE_PROJECT_DIR: root }, input }).status;
	// In cargo's ignored build directory: nothing there is ever committed.
	mkdirSync(join(root, "target"), { recursive: true });
	const dir = mkdtempSync(join(root, "target/hooks-"));
	t.after(() => rmSync(dir, { recursive: true }));
	const file = join(dir, "ugly.rs");
	writeFileSync(file, "fn  f( ) {}\n");
	sh(hooks.PostToolUse[0].hooks[0].command, JSON.stringify({ tool_input: { file_path: file } }));
	assert.equal(readFileSync(file, "utf-8"), "fn f() {}\n");
	assert.equal(sh(`test -x ${hooks.Stop[0].hooks[0].command}`), 0);
});
