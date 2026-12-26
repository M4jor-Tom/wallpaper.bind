// The end-of-turn hook hands a failed pre-commit gate back once per state of
// the working tree, and keeps quiet when the harness says it already did.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

test("a failing gate is handed back once per working-tree state", (t) => {
	const repo = mkdtempSync(join(tmpdir(), "stop-check-"));
	t.after(() => rmSync(repo, { recursive: true }));
	const hook = join(repo, ".harnesses/hooks/stop-check.sh");
	mkdirSync(join(repo, ".harnesses/hooks"), { recursive: true });
	mkdirSync(join(repo, ".githooks"));
	cpSync(join(import.meta.dirname, "hooks/stop-check.sh"), hook);
	writeFileSync(join(repo, ".githooks/pre-commit"), "#!/bin/sh\necho boom\nexit 1\n", { mode: 0o755 });
	spawnSync("git", ["init", "-q"], { cwd: repo });
	const stop = (input: string) => spawnSync(hook, { input, encoding: "utf-8" });

	assert.equal(stop('{"stop_hook_active":true}').status, 0);
	const failed = stop("{}");
	assert.equal(failed.status, 2);
	assert.match(failed.stderr, /^make check failed:\nboom$/m);
	assert.equal(stop("{}").status, 0);
	writeFileSync(join(repo, "edit.txt"), "another state\n");
	assert.equal(stop("{}").status, 2);
});
