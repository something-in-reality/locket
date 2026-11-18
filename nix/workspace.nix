# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names: the packages, the
# dev shell, the formatter and the checks `nix flake check` builds.
{ inputs, self, ... }:
{
  imports = [ inputs.treefmt-nix.flakeModule ];

  perSystem =
    {
      config,
      lib,
      pkgs,
      system,
      ...
    }:
    let
      toolchain =
        pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ../rust-toolchain.toml;
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;

      # The workspace's Cargo sources and the fixtures its tests read.
      src = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          (craneLib.fileset.commonCargoSources ../.)
          ../crates/nix/tests
          ../crates/build/tests
          ../crates/lock/tests
        ];
      };
      commonArgs = {
        inherit src;
        strictDeps = true;
      };
      args = commonArgs // {
        cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      };

      # The workspace member `pname`'s binary, with `env` in its build environment.
      binary =
        pname: env:
        craneLib.buildPackage (
          args
          // env
          // {
            inherit pname;
            cargoExtraArgs = "-p ${pname}";
            doCheck = false;
          }
        );

      # The programs the tests run: nix, and on Linux the session daemon.
      tools = [ pkgs.nix ] ++ lib.optional pkgs.stdenv.hostPlatform.isLinux config.packages.shpool;
    in
    {
      packages = {
        default = config.packages.belmont;
        # The operator's command, carrying its own pin: the source's store path and NAR hash, and
        # the revision when the tree is clean.
        belmont = binary "belmont" (
          {
            BELMONT_SOURCE = self.outPath;
            BELMONT_NAR_HASH = self.narHash;
          }
          // lib.optionalAttrs (self ? rev) { BELMONT_REVISION = self.rev; }
        );
        belmont-nixos = binary "belmont-nixos" { };
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        shpool = pkgs.callPackage ./nixos/shpool.nix { };
      };

      devShells.default = pkgs.mkShell {
        packages = [
          (toolchain pkgs)
          pkgs.cargo-nextest
        ]
        ++ tools;
      };

      checks = {
        inherit (config.packages) belmont belmont-nixos;
        clippy = craneLib.cargoClippy (
          args // { cargoClippyExtraArgs = "--all-targets -- --deny warnings"; }
        );
        nextest = craneLib.cargoNextest (
          args
          // {
            cargoNextestExtraArgs = "--no-tests=pass";
            nativeBuildInputs = tools;
          }
        );
        doctest = craneLib.cargoDocTest args;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        # The generic system of this platform, composed over the test cluster's infra.
        generic =
          (self.lib.compose {
            platform = system;
            nixpkgs = {
              type = "github";
              owner = "NixOS";
              repo = "nixpkgs";
              inherit (inputs.nixpkgs) rev narHash;
            };
            state-version = "26.11";
            modules = [ ];
            packages = [ ];
            users = [ ];
            files = [ ];
          } ../tests/cluster/infra).config.system.build.toplevel;
      };

      treefmt = {
        projectRootFile = "flake.nix";
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = toolchain pkgs;
        };
        # The lock crate's fixture: its bytes are hashed into the lock committed beside it.
        settings.global.excludes = [ "crates/lock/tests/fixture/**" ];
      };
    };
}
