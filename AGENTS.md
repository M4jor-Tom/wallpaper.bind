# wallpaper.bind

Guidance for any coding agent working in this repository. `CLAUDE.md` is a
symlink to this file.

`wallpaper-bind` is the library behind reactive wallpapers: it samples system
signals and evaluates validated mappings ("cables") into numbers and colours.
It knows nothing about SVG, CSS or whoever consumes its output.

## Architecture

- `Sampler::sample()` (`src/signals.rs`) reads `/proc` and `/sys` into a
  `Samples` whose every field is an `Option`: `None` means "no reading", never
  zero. CPU and network values are intervals between two calls, so keep one
  `Sampler` per polling loop; its first sample has neither.
- `src/daylight.rs` turns `$XDG_CONFIG_HOME/wallpaper/location.json`
  (`latitude`, `longitude`) into a 0–100 daylight reading from the sun's
  elevation. The file is read once, when the sampler is built, capped at 4 KiB.
- A `Cable` (`src/mapping.rs`) binds one `Source` to a `Mapping` of kind
  `range`, `color_ramp` or `threshold`. `Cable::resolve(&Samples)` validates on
  every call and returns `Ok(None)` for a missing reading. Percent sources are
  fixed to 0–100; upload, download and temperature need explicit `bounds`;
  `overrides` apply to the battery source only.
- Tests run the sampler on a fake root (`Sampler::rooted`), never on `/proc`.

## Constraints

- `flake.nix` asserts that the dependencies are exactly `serde` and
  `serde_json`, which is why `daylight.rs` spells its open flags as numeric
  literals instead of `libc` constants.
- `wallpaper.play` pins this crate by git revision: a change reaches the player
  only when that pin moves, and the public API is its contract.

## Shared mechanisms

- `.harnesses/` holds the hooks any harness can use; `.claude/` and `.pi/` wire
  them into Claude Code and pi, and `.githooks/pre-commit` runs `make check`
  before a commit whatever the harness.
- `.harnesses/hooks/format.sh <file>` formats a Rust file the way `make check`
  expects. Call it after an edit when your harness has no hook for that.
- Every tool comes from the flake's dev shell: run the commands below as
  `nix develop --command make verify`, and one test as
  `nix develop --command cargo test <name>`.

<!-- bootstrap:begin (managed block: rerun /bootstrap to update) -->
## Commands

```bash
make verify        # the gate: format check, lint, types, tests, mutation on the diff, build
make check         # format check, lint, types (fast)
make test
make mutate        # mutation testing on the diff against master; fails under 80 %
make mutate-full   # mutation testing on the whole code base (CI)
make fmt
```

`make verify` is the command the Definition of Done and CI run. Mutation reports land in `reports/mutation/`;
surviving mutants are printed as `survivor file:line`.
<!-- bootstrap:end -->
