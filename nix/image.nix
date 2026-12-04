# The base image of each Linux platform, `packages.<system>.image`: the base system, which composes
# no host and runs the daemon and the builder, on this flake's nixpkgs with its release as state
# version, as image.nix's raw GPT disk compressed by zstd into the one file
# `base-<system>.raw.zst`, which the releaser uploads to the release of a tag `image-<n>`.
# `images.<system>` is the uploaded file each input `image-<system>` fetches, which lib.outputs
# hands every locket's flake; a platform with no such input has no attribute.
{
  self,
  inputs,
  lib,
  ...
}:
{
  flake.images = lib.mapAttrs' (
    name: input: lib.nameValuePair (lib.removePrefix "image-" name) input.outPath
  ) (lib.filterAttrs (name: _: lib.hasPrefix "image-" name) inputs);

  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    let
      # The base system, as lib.compose composes it: its configuration names no host, membership
      # or store host and takes no part, so it reads no declaration tree.
      base = self.lib.compose {
        configuration = {
          inherit system;
          # `net::PORT`.
          port = 23566;
          state-version = lib.trivial.release;
          modules = [ ];
          users = [ ];
          files = [ ];
          readable = {
            services = { };
            users = { };
          };
          store = [ ];
        };
        infrastructure = null;
        inputs = {
          inherit (inputs) nixpkgs;
          locket = self;
        };
        systems = { };
        modules = self.lib.modules "${self}/modules";
      };
    in
    {
      packages = lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
        image =
          pkgs.runCommand "locket-base-${system}"
            {
              nativeBuildInputs = [ pkgs.zstd ];
              passthru = { inherit base; };
            }
            ''
              mkdir $out
              zstd -q -19 -T$NIX_BUILD_CORES ${base.config.system.build.image}/disk.raw \
                -o $out/base-${system}.raw.zst
            '';
      };
    };
}
