#!/usr/bin/env bash
# After-edit hook of every harness: formats the Rust file it is given, as
# `make fmt` would. Any other file returns before the dev shell is entered.
set -euo pipefail
root=$(realpath "$(dirname "$0")/../..")
file=$(realpath -m -- "$1")
[[ $file == "$root"/*.rs && -f $file ]] || exit 0
# rustfmt on a single file does not read the edition from Cargo.toml.
edition=$(sed -n 's/^edition *= *"\([0-9]*\)".*/\1/p' "$root/Cargo.toml" | head -1)
# Outside the dev shell, the flake provides rustfmt.
shell=()
command -v rustfmt >/dev/null || shell=(nix develop --no-update-lock-file "$root" --command)
exec "${shell[@]}" rustfmt --edition "${edition:-2021}" "$file"
