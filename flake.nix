{
  description = "Independent system sampler for wallpaper bindings";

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
        default = p.mkShell { packages = [ p.cargo p.rustc p.clippy p.rustfmt ]; };
      });
    };
}
