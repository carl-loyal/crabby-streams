{
  description = "Debrid media server with a Jellyfin API";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      rust-overlay,
      ...
    }:
    let
      inherit (nixpkgs) lib;

      systems = [ "x86_64-linux" ];

      forAllSystems = lib.genAttrs systems;

      projectFor =
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ (import rust-overlay) ];
          };

          toolchainFor =
            p:
            p.rust-bin.selectLatestNightlyWith (
              toolchain:
              toolchain.minimal.override {
                extensions = [
                  "clippy"
                  "rustfmt"
                  "rust-src"
                ];
              }
            );

          craneLib = (crane.mkLib pkgs).overrideToolchain toolchainFor;
        in
        import ./nix/project.nix {
          inherit lib pkgs craneLib;
          root = ./.;
        };

      project = forAllSystems projectFor;
    in
    {
      packages = forAllSystems (system: {
        default = project.${system}.package;
        crabby-streams = project.${system}.package;
        inherit (project.${system}) golden;
      });

      apps = forAllSystems (system: {
        golden = {
          type = "app";
          program = "${project.${system}.goldenUpdate}/bin/crabby-golden";
        };
      });

      checks = forAllSystems (system: project.${system}.checks);

      nixosModules.default = lib.modules.importApply ./nix/module.nix { inherit (self) packages; };

      devShells = forAllSystems (system: {
        default = project.${system}.devShell;
      });
    };
}
