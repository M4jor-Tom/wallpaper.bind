#!/usr/bin/env bash
# After-edit hook of every harness: formats the Rust file it is given, as
# `make fmt` would. Any other file returns before Nix is asked for anything.
set -euo pipefail
root=$(realpath "$(dirname "$0")/../..")
file=$(realpath -m -- "$1")
[[ $file == "$root"/*.rs && -f $file ]] || exit 0
# rustfmt on a single file does not read the edition from Cargo.toml.
edition=$(sed -n 's/^edition *= *"\([0-9]*\)".*/\1/p' "$root/Cargo.toml" | head -1)
# Outside the dev shell, take the dev shell's rustfmt straight from the locked
# nixpkgs: evaluating the whole shell on a dirty tree outlasts a hook's timeout.
shell=()
command -v rustfmt >/dev/null || shell=(nix shell --inputs-from "$root" nixpkgs#rustfmt --command)
exec "${shell[@]}" rustfmt --edition "${edition:?no edition in Cargo.toml}" "$file"
