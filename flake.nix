{
  description = "System signal sampling and mapping evaluation for reactive wallpapers";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      checks = forAll (p: {
        bindings = assert builtins.attrNames (builtins.fromTOML (builtins.readFile ./Cargo.toml)).dependencies == [ "serde" "serde_json" ]; p.rustPlatform.buildRustPackage {
          pname = "wallpaper-bind";
          inherit ((builtins.fromTOML (builtins.readFile ./Cargo.toml)).package) version;
          src = p.lib.fileset.toSource {
            root = ./.;
            fileset = p.lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          installPhase = "touch $out";
        };
      });

      devShells = forAll (p: {
        default = p.mkShell {
          # cargo and its components, then what `make verify` and the hooks call.
          packages = [
            p.cargo p.rustc p.clippy p.rustfmt
            p.cargo-mutants p.jq p.nodejs
            p.shellcheck p.actionlint p.check-jsonschema p.typos
          ];
          # Don't point Git at a missing hook when entering from another repo.
          shellHook = ''
            # .githooks/pre-commit re-enters this shell unless it is already in it,
            # which it tells from here: enter from the root of this checkout.
            export HARNESS_DEV_SHELL=$(pwd -P)
            if [ -x .githooks/pre-commit ]; then
              git config core.hooksPath .githooks || true
            fi
          '';
        };
      });
    };
}
