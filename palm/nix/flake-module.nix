# palm's flake face: `flake.lib.composeLock` — the one interpreter,
# { lock, topology } → nixosConfigurations (compose.nix), with packagesFor
# supplying the plane's binaries at each host's architecture from what the
# crates contribute through `workspace.member` — and the operator binary,
# wrapped over the tools its verbs shell out to: nix for every evaluation
# and build, git for the data repo's ceremonies, opentofu for the cloud
# plane. The crate's tests shell `nix` too (`nix hash path` under check,
# `nix eval` under the compose tests), so palm declares the binary and the
# evaluation inputs for the shared test runs.
{
  inputs,
  withSystem,
  ...
}:
let
  packagesFor = system: withSystem system ({ config, ... }: config.workspace.member);
in
{
  flake.lib = {
    composeLock =
      {
        lock,
        topology ? null,
        trusted ? [ ],
      }:
      (import ./compose.nix {
        lib = inputs.nixpkgs.lib;
        inherit (inputs) impermanence;
        inherit
          lock
          topology
          trusted
          packagesFor
          ;
        belmont = "${inputs.self}";
      }).nixosConfigurations;
  };

  perSystem =
    {
      config,
      pkgs,
      lib,
      ...
    }:
    {
      # palm binary; the crate is palm-cli. The binary pins its own
      # belmont source, so the Rust that authors a lock and the Nix that
      # composes it are the same revision — `palm build` evaluates
      # composeLock from exactly this tree.
      packages.palm = config.workspace.craneLib.buildPackage (
        config.workspace.args
        // {
          pname = "palm";
          cargoExtraArgs = "-p palm-cli";
          doCheck = false;
          BELMONT_FLAKE = "${inputs.self}";
          nativeBuildInputs = [ pkgs.makeBinaryWrapper ];
          postInstall = ''
            wrapProgram $out/bin/palm --prefix PATH : ${
              lib.makeBinPath [
                pkgs.nix
                pkgs.git
                pkgs.opentofu
              ]
            }
          '';
        }
      );

      workspace = {
        tools = [ pkgs.nix ];
        # What the compose tests evaluate against, handed in as paths so
        # evaluation never reaches the network: the flake's own nixpkgs —
        # standing in for the lock's pin, hash and all — and impermanence,
        # pool.nix's one import from outside the tree.
        env = {
          BELMONT_NIXPKGS = "${inputs.nixpkgs.outPath}";
          BELMONT_NIXPKGS_HASH = inputs.nixpkgs.narHash;
          BELMONT_IMPERMANENCE = "${inputs.impermanence.outPath}";
        };
      };
    };
}
