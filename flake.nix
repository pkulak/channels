{
  description = "A terminal client for Channels DVR";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      nixpkgs,
      flake-utils,
      rust-overlay,
      ...
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };
        rustToolchain = pkgs.rust-bin.stable.latest.default.override {
          extensions = [
            "rust-src"
            "rust-analyzer"
          ];
        };
        rustPlatform = pkgs.makeRustPlatform {
          cargo = rustToolchain;
          rustc = rustToolchain;
        };
        cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
      in
      {
        packages.default = rustPlatform.buildRustPackage {
          pname = cargoToml.package.name;
          inherit (cargoToml.package) version;
          src = pkgs.lib.fileset.toSource {
            root = ./.;
            fileset = pkgs.lib.fileset.unions [
              ./Cargo.lock
              ./Cargo.toml
              ./src
            ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          # nixpkgs makes aws-lc-sys (used by reqwest's TLS) link this rather than build its own
          buildInputs = [ pkgs.aws-lc ];
          nativeBuildInputs = [ pkgs.pkg-config ];
        };

        devShells.default = pkgs.mkShell {
          packages = [
            rustToolchain
            pkgs.bacon
            # for testing: scripts/dvr-proxy.py, and running the TUI headless
            pkgs.python3
            pkgs.tmux
          ];
        };
      }
    );
}
