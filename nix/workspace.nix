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
          ../tests/cluster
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

      # The flake input `name`, as a pin a host's configuration holds.
      pin = owner: name: {
        type = "github";
        inherit owner;
        repo = name;
        inherit (inputs.${name}) rev narHash;
      };

      # belmont's own pin without a revision: its source's store path and NAR hash.
      source = {
        BELMONT_SOURCE = self.outPath;
        BELMONT_NAR_HASH = self.narHash;
      };

      # The package's NixOS tests, in `passthru.tests` as nixpkgs holds a package's: outside the
      # checks, each built by name. The cluster test's `belmont` pins its source's store path,
      # which nix reads with no network, where the package built from a clean tree pins its
      # revision: the test's `belmont` is this source, and its pin is the other kind.
      tests = lib.optionalAttrs (system == "x86_64-linux") {
        cluster = import ./tests/cluster.nix {
          inherit self inputs pkgs;
          belmont = binary "belmont" source;
        };
      };

      # The programs the tests run: nix, and on Linux the session daemon.
      tools = [ pkgs.nix ] ++ lib.optional pkgs.stdenv.hostPlatform.isLinux config.packages.shpool;
    in
    {
      packages = {
        default = config.packages.belmont;
        # The `belmont` command, carrying its own pin: the source's store path and NAR hash, and
        # the revision when the tree is clean.
        belmont = binary "belmont" (
          source
          // lib.optionalAttrs (self ? rev) { BELMONT_REVISION = self.rev; }
          // {
            passthru = { inherit tests; };
          }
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
        # The base system of this platform, composed over the test cluster's infra from the
        # configuration build renders of it, with this flake's nixpkgs as its pin.
        base =
          (self.lib.compose (
            lib.importTOML ../tests/cluster/configuration/base.toml
            // {
              platform = system;
              nixpkgs = pin "NixOS" "nixpkgs";
            }
          ) ../tests/cluster/infra).config.system.build.toplevel;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
        # The darwin host of lock's fixture cluster on this platform, composed from the
        # configuration build renders of it, with this flake's inputs as its pins.
        darwin =
          (self.lib.compose (
            lib.importTOML ../crates/build/tests/configuration/laptop.toml
            // {
              platform = system;
              nixpkgs = pin "NixOS" "nixpkgs";
              nix-darwin = pin "nix-darwin" "nix-darwin";
            }
          ) ../crates/lock/tests/fixture).config.system.build.toplevel;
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
