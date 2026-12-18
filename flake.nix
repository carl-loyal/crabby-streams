{
  description = "Debrid media server with a Jellyfin API";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      ...
    }:
    let
      inherit (nixpkgs) lib;

      systems = [ "x86_64-linux" ];

      forAllSystems = lib.genAttrs systems;

      projectFor =
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};

          rustPackages = pkgs.rustPackages_1_100;

          craneLib = (crane.mkLib pkgs).overrideScope (
            _final: _previous: {
              inherit (rustPackages)
                cargo
                clippy
                rustc
                rustfmt
                ;
            }
          );
        in
        import ./nix/project.nix {
          inherit
            lib
            pkgs
            craneLib
            rustPackages
            ;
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
