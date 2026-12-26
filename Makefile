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
.PHONY: lint hook-tests package
check: lint
test: hook-tests
verify: package

# The files Rust's own tools do not read.
lint:
	shellcheck -x .githooks/* .harnesses/hooks/*.sh .claude/hooks/format.sh scripts/*.sh
	actionlint
	jq empty .claude/bootstrap.json
	check-jsonschema --schemafile https://json.schemastore.org/claude-code-settings.json .claude/settings.json
	git ls-files -s | awk '$$1 == 120000 { print $$4 }' | xargs -r -n1 test -e # every tracked symlink resolves
	typos AGENTS.md Makefile .claude .githooks .github .harnesses .pi scripts

# Each harness's wiring of the shared hooks.
hook-tests:
	node --test .pi/hooks.test.ts .claude/hooks.test.ts

# What a consumer builds: the flake's own check.
package:
	nix flake check
