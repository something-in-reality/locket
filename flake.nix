{
  description = "Run your machines and accounts";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    # What a Mac's system is composed with.
    nix-darwin = {
      url = "github:nix-darwin/nix-darwin";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # What binds each path a host keeps from /persist onto its tmpfs root.
    impermanence = {
      url = "github:nix-community/impermanence";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.home-manager.follows = "";
    };
    # What places the files of a module's and a user's `home/`.
    hjem = {
      url = "github:feel-co/hjem";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
    # The nixpkgs that builds a Mac's launcher, at one revision and followed by none: macOS names
    # a privacy permission's program by its path and by the hash of its code, and the launcher's
    # change only with this revision or its source.
    launcher-nixpkgs.url = "github:nixos/nixpkgs/f9a75f41be3a74eab55d3a7679d34ad6cc0da977";
    # The Mac's side of the hypervisor that runs a Mac's guests.
    hypervisor = {
      url = "github:something-in-reality/hypervisor";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.rust-overlay.follows = "rust-overlay";
      inputs.crane.follows = "crane";
    };
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{ flake-parts, self, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } (
      { config, withSystem, ... }:
      let
        # The attribute set of `f`'s value on each system, given the system's module arguments.
        each = f: inputs.nixpkgs.lib.genAttrs config.systems (system: withSystem system f);
        # The module of `file`, a function of this flake, keyed by the file, so a system that
        # imports it twice, as `nixosModules.host` imports `nixosModules.locket`, has it once.
        keyed = file: {
          key = toString file;
          imports = [ (import file { inherit self; }) ];
        };
      in
      {
        systems = [
          "aarch64-linux"
          "x86_64-linux"
          "aarch64-darwin"
        ];
        imports = [
          ./nix/package.nix
          ./nix/checks.nix
          ./nix/dev.nix
          ./nix/docs.nix
          ./nix/restore.nix
          ./nix/switching.nix
        ];
        flake = {
          # What a locket's flake applies to its inputs.
          lib.outputs = import ./nix/lib.nix {
            inherit self;
            platforms = config.systems;
          };
          # What an app's flake applies to its inputs, its own source `self`, and to its component: the options of
          # `locket.components.<name>` (nix/modules/components.nix), with its `name`.
          #
          # - `packages.<system>.default`, its component as the release's are built, its world
          #   resolved against this locket's WIT and its dependency `locket` this locket's crate, in
          #   place of the revision its Cargo.lock names.
          # - `nixosModules.default` and `darwinModules.default`, the module that sets the component.
          # - `devShells.<system>.default`, the toolchain and the C toolchain of wasm32-wasip3, which
          #   links that WIT at `deps` and in which cargo writes the app's Cargo.lock.
          lib.app = app: component: rec {
            packages = each ({ workspace, ... }: { default = workspace.app app.self; });
            nixosModules.default =
              { pkgs, ... }:
              {
                key = "locket app ${component.name}";
                config.locket.components.${component.name} = {
                  world = "${app.self}/world.wit";
                  package = packages.${pkgs.stdenv.hostPlatform.system}.default;
                }
                // removeAttrs component [ "name" ];
              };
            darwinModules = nixosModules;
            devShells = each (
              { pkgs, workspace, ... }:
              {
                default = pkgs.mkShell {
                  packages = [ workspace.toolchain ];
                  env = workspace.wasmEnv;
                  shellHook = ''
                    if [ ! -e deps ] || [ -L deps ]; then ln -sfn ${workspace.wit} deps; fi
                  '';
                };
              }
            );
          };
          # What `locket new` instantiates: a locket's directory, and an app.
          templates = {
            locket = {
              path = ./nix/templates/locket;
              description = "A locket: its flake, `locket.nix` and the module `base`";
            };
            app = {
              path = ./nix/templates/app;
              description = "An app: a component in its own repository";
            };
          };
          # A host's kernel, on NixOS and on a Mac, each changing nothing until
          # `services.locket.enable`; and `host`, the profile of a NixOS host of a locket: its
          # disk, its boot and what persists.
          nixosModules = {
            locket = keyed ./nix/modules/nixos.nix;
            host = keyed ./nix/modules/host.nix;
          };
          darwinModules.locket = keyed ./nix/modules/darwin.nix;
        };
      }
    );
}
