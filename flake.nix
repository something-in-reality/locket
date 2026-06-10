# palm — the tool. Reads a cluster-data repo (the `data` input; the CLI
# overrides it on every invocation) and produces machines from it.
# Surface: nixosConfigurations (from data), packages, checks (tool
# correctness only — data validity is the CLI's job), devShells, formatter.
{
  description = "palm — reads cluster data, produces machines (012 host plane)";

  inputs = {
    nixpkgs.url = "https://channels.nixos.org/nixpkgs-unstable/nixexprs.tar.xz";
    disko = {
      url = "github:nix-community/disko";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The cluster-data repo. Locked for hermetic evaluation; the CLI passes
    # --override-input data on every invocation, so the lock never goes stale
    # in practice.
    data = {
      url = "git+file:///home/dyl/infra";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      disko,
      treefmt-nix,
      rust-overlay,
      data,
    }:
    let
      lib = nixpkgs.lib;
      systems = [
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAll = lib.genAttrs systems;
      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };

      # Stable toolchain with the wasm component target.
      toolchainFor =
        pkgs:
        pkgs.rust-bin.stable.latest.default.override {
          targets = [ "wasm32-wasip2" ];
        };
      rustPlatformFor =
        pkgs:
        pkgs.makeRustPlatform {
          cargo = toolchainFor pkgs;
          rustc = toolchainFor pkgs;
        };

      world = import ./nix/world.nix {
        inherit lib nixpkgs disko;
        root = data.outPath;
      };

      treefmtFor =
        system:
        treefmt-nix.lib.evalModule (pkgsFor system) {
          projectRootFile = "flake.nix";
          programs.nixfmt.enable = true;
          programs.rustfmt.enable = true;
          programs.taplo.enable = true;
        };
    in
    {
      inherit (world) nixosConfigurations;

      packages = forAll (
        system:
        let
          pkgs = pkgsFor system;
          rustPlatform = rustPlatformFor pkgs;
        in
        {
          palm = rustPlatform.buildRustPackage {
            pname = "palm";
            version = "0.1.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [
              "-p"
              "palm"
            ];
          };

          status-component = pkgs.stdenv.mkDerivation {
            pname = "status-component";
            version = "0.1.0";
            src = ./.;
            cargoDeps = rustPlatform.importCargoLock { lockFile = ./Cargo.lock; };
            nativeBuildInputs = [
              rustPlatform.cargoSetupHook
              (toolchainFor pkgs)
            ];
            buildPhase = ''
              runHook preBuild
              cargo build --release --target wasm32-wasip2 -p status-component
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              install -Dm444 \
                target/wasm32-wasip2/release/status_component.wasm \
                $out/lib/status.wasm
              runHook postInstall
            '';
          };
        }
      );

      checks = forAll (system: {
        palm = self.packages.${system}.palm;
        status-component = self.packages.${system}.status-component;
        fmt = (treefmtFor system).config.build.check self;
      });

      devShells = forAll (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          default = pkgs.mkShell {
            packages = [
              (toolchainFor pkgs)
              pkgs.rust-analyzer
              pkgs.nixos-anywhere
              pkgs.nixos-facter
            ];
          };
        }
      );

      formatter = forAll (system: (treefmtFor system).config.build.wrapper);
    };
}
