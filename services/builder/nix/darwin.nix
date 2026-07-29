# The operator's declared linux builder — a nix-darwin module for the one
# machine outside the cluster. It has no lock to read, so it takes sane
# defaults instead of required options: the defaults serve any apple-silicon
# operator machine, and `systems` defaults to every linux double the
# manifest grammar can express (palm's Architecture::ALL) — "every cluster
# system" for any cluster a lock could name.
#
# ACTIVATION IS A DELIBERATE, MANUAL STEP — landing this file changes
# nothing. The running hand-rolled linux-builder keeps working until the
# operator replaces it:
#
#   1. add belmont as an input to the darwin flake (~/.config/nix):
#        inputs.belmont.url = "git+file:///Users/dyl/code/belmont";
#   2. import the module in the darwin configuration:
#        imports = [ inputs.belmont.darwinModules.builder ];
#   3. sudo darwin-rebuild switch --flake ~/.config/nix
#
# The switch builds the new VM through the still-running builder before
# replacing it — the branch is not sawn off while stood upon. What
# activation buys: every linux system the grammar names becomes buildable
# here, natively or emulated, so `nix build .#checks.aarch64-linux.*` and
# emulated non-native derivations run. What it does not buy: nextest for a
# foreign system — tests execute the workspace's binaries, and emulation
# cannot make a foreign binary native; the x86_64-linux test column runs
# where a native x86_64-linux builder exists.
{
  lib,
  pkgs,
  config,
  ...
}:
{
  options.belmont.builder = {
    # `vcpus`, not `cores`: on a cluster builder host `belmont.builder.cores`
    # is nix's per-derivation cores; this is the VM's whole allotment — a
    # different thing deserving a different name.
    vcpus = lib.mkOption {
      type = lib.types.ints.unsigned;
      # The hand-rolled builder ran 1 vCPU and serialised every linux
      # build. Six parallelise a rustc build while the smallest current
      # operator machine (8 cores) stays interactive beside it.
      default = 6;
      description = "vCPUs the builder VM holds.";
    };
    memory = lib.mkOption {
      type = lib.types.ints.unsigned;
      # Linking the daemon under rustc peaks in the low GiB; 8 holds a
      # build plus nix's own overhead without swapping a 16 GiB host. The
      # VM runs resident, so this is committed while it is up.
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
      # The VM's native system is the darwin host's linux double.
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
        # Two derivations overlap fetch and compile without thrashing the
        # cores between them.
        maxJobs = 2;
        config = {
          virtualisation.cores = cfg.vcpus;
          virtualisation.darwin-builder = {
            memorySize = cfg.memory * 1024;
            # nixos closure builds overflow the upstream 20 GiB default
            # fast; the image is sparse, so the ceiling is free until used.
            diskSize = 120 * 1024;
          };
          # Emulation is first class: the VM serves every declared system,
          # the foreign ones through binfmt — the same derivations a native
          # builder would produce, which is what keeps one closure per
          # intent fleet-wide.
          boot.binfmt.emulatedSystems = lib.filter (s: s != native) cfg.systems;
        };
      };
    };
}
