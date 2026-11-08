# The operator's declared linux builder: a nix-darwin module for the one
# machine outside the cluster. Its options default to values that serve any
# apple-silicon operator machine, and `systems` defaults to every linux system
# the manifest grammar expresses (`lock`'s Architecture), so the builder
# serves every cluster a lock names.
#
# The operator activates it:
#
#   1. add belmont as an input to the darwin flake (~/.config/nix):
#        inputs.belmont.url = "git+file:///Users/dyl/code/belmont";
#   2. import the module in the darwin configuration:
#        imports = [ inputs.belmont.darwinModules.builder ];
#   3. sudo darwin-rebuild switch --flake ~/.config/nix
#
# The switch builds the new VM through the builder still running, then
# replaces it. Activated, every linux system the grammar names is buildable
# here, natively or emulated, so `nix build .#checks.aarch64-linux.*` and
# emulated non-native derivations run. Tests execute the workspace's
# binaries and emulation cannot make a foreign binary native, so the
# x86_64-linux test column runs where a native x86_64-linux builder exists.
{
  lib,
  pkgs,
  config,
  ...
}:
{
  options.belmont.builder = {
    vcpus = lib.mkOption {
      type = lib.types.ints.unsigned;
      # Six parallelise a rustc build while the smallest current operator
      # machine (8 cores) stays interactive beside it.
      default = 6;
      description = "vCPUs the builder VM holds.";
    };
    memory = lib.mkOption {
      type = lib.types.ints.unsigned;
      # Linking a belmont binary under rustc peaks in the low GiB; 8 holds a
      # build and nix's own overhead within a 16 GiB host's memory. The VM
      # runs resident, so this is committed while it is up.
      default = 8;
      description = "GiB of memory the builder VM holds.";
    };
    systems = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [
        "aarch64-linux"
        "x86_64-linux"
      ];
      description = "The linux systems the builder serves; all but the VM's native one are emulated.";
    };
  };

  config =
    let
      cfg = config.belmont.builder;
      # The VM's native system is the darwin host's linux system.
      native =
        {
          aarch64-darwin = "aarch64-linux";
          x86_64-darwin = "x86_64-linux";
        }
        .${pkgs.stdenv.hostPlatform.system};
    in
    {
      nix.linux-builder = {
        enable = true;
        systems = cfg.systems;
        # Two derivations overlap one's fetch with the other's compile.
        maxJobs = 2;
        config = {
          virtualisation.cores = cfg.vcpus;
          virtualisation.darwin-builder = {
            memorySize = cfg.memory * 1024;
            # nixos closure builds overflow the upstream 20 GiB default
            # fast; the image is sparse, so the ceiling is free until used.
            diskSize = 120 * 1024;
          };
          # The VM serves every declared system, each foreign one through
          # binfmt emulation, which runs the derivations a native builder
          # runs, so store paths agree across builders.
          boot.binfmt.emulatedSystems = lib.filter (s: s != native) cfg.systems;
        };
      };
    };
}
