# >>> bootstrap (managed block: rerun /bootstrap to update)
MUTATION_THRESHOLD ?= 80
BASE ?= master
.PHONY: fmt check test build mutate mutate-full verify
fmt:
	cargo fmt
check:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
test:
	cargo test
build:
	cargo build
mutate:
	THRESHOLD=$(MUTATION_THRESHOLD) BASE=$(BASE) scripts/mutate.sh diff
mutate-full:
	THRESHOLD=$(MUTATION_THRESHOLD) scripts/mutate.sh full
verify: check test mutate build
# <<< bootstrap

# Every tool comes from the flake's dev shell: `nix develop --command make verify`.
# These rules only add prerequisites to the managed targets above; bootstrap.sh
# reports them as redefinitions on a rerun, and they are not.
.PHONY: lint hook-tests schema package
check: lint
test: hook-tests
verify: schema package

tracked = git ls-files -z --

# The files Rust's own tools do not read. Claude Code only loads an AGENTS.md
# through the CLAUDE.md symlink beside it.
lint:
	$(tracked) '*.sh' .githooks | xargs -0 shellcheck
	actionlint
	$(tracked) '*.json' | xargs -0 jq empty
	git ls-files -s | awk '$$1 == 120000 { print $$4 }' | xargs -r -n1 test -e # every tracked symlink resolves
	git ls-files '*AGENTS.md' | while read -r f; do [ "$$(readlink "$${f%AGENTS.md}CLAUDE.md")" = AGENTS.md ] || { echo "$$f: no CLAUDE.md symlink"; exit 1; }; done
	$(tracked) '*AGENTS.md' Makefile .claude .githooks .github .harnesses .pi scripts | xargs -0 typos

# The shared hooks, and each harness's wiring of them.
hook-tests:
	$(tracked) '*.test.ts' | xargs -0 node --test

# Claude Code's settings against their published schema. It downloads that
# schema, so it stays out of `check`, which has to pass offline.
schema:
	check-jsonschema --schemafile https://json.schemastore.org/claude-code-settings.json .claude/settings.json

# What a consumer builds: the flake's own check.
package:
	nix flake check
