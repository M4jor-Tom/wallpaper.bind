#!/usr/bin/env bash
# End-of-turn hook of every harness: runs `make check` once per state of the
# working tree. Exit 2 hands the failure back to the agent.
[ "$(jq -r '.stop_hook_active // false' 2>/dev/null)" = true ] && exit 0
cd "$(dirname "$(realpath "$0")")/../.." || exit 0
[ -n "$(git status --porcelain 2>/dev/null)" ] || exit 0
stamp="$(git rev-parse --git-dir)/bootstrap-stop-check"
state=$({
  git diff HEAD
  git ls-files --others --exclude-standard -z | xargs -0r git hash-object --
} | git hash-object --stdin)
[ "$state" != "$(cat "$stamp" 2>/dev/null)" ] || exit 0
echo "$state" >"$stamp"
# Outside the dev shell, the flake provides make and the tools it calls.
shell=()
command -v rustfmt >/dev/null || shell=(nix develop --no-update-lock-file --command)
log=$("${shell[@]}" make check 2>&1 </dev/null) && exit 0
printf '%s\n' "make check failed:" "$log" | tail -n 50 >&2
exit 2
