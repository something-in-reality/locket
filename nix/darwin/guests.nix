# The guests a darwin host runs, each a NixOS host of the cluster in a virtual machine of vfkit,
# which compose lists in services.belmont.guests.
#
# Each guest gets the root launchd daemon `belmont-guest-<name>`, which launchd starts once the
# guest's disk exists and starts again whenever vfkit exits. The guest's directory holds
# `disk.raw`, the disk the option `image` names, which `belmont build <guest>` and `belmont apply`
# write; activation creates the directory, root's and the group `admin`'s, mode 0770, and the two
# above it, mode 0711, so an administrator's belmont writes the disk without root;
# `efi-variables`, the firmware's variables, created anew at each start, since the disk alone
# decides what boots; `console.log`, the guest's console, which vfkit truncates at each start;
# and `vfkit.sock`, vfkit's REST interface. Before vfkit starts, each shared folder missing on the
# host is created for its user, and the disk grows to the guest's declared size, which
# systemd-repart grows the pool into on the guest's next boot. The machine has every core of the
# host, the guest's memory, the disk over virtio-blk, Apple's NAT with a MAC derived from the
# guest's name, a virtio-rng entropy source, and each of the guest's shares of the home of each
# of its users, the host's, over virtio-fs, under ../shares.nix's tag. On SIGTERM, which launchd
# sends when it unloads the daemon, the script asks vfkit for the guest's ACPI power-off and waits
# for vfkit to exit; vfkit receives no signal, since its own SIGTERM handler forces the machine
# off after 5 s.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.belmont;
  shares = import ../shares.nix lib;

  # A locally administered unicast MAC: 02, then the first five bytes of the name's SHA-256.
  mac =
    name:
    let
      digest = builtins.hashString "sha256" name;
    in
    lib.concatStringsSep ":" (
      [ "02" ] ++ map (octet: builtins.substring (2 * octet) 2 digest) (lib.range 0 4)
    );

  daemon =
    guest:
    let
      directory = dirOf guest.image;
      disk = guest.image;
      socket = "${directory}/vfkit.sock";
      offered = shares guest.users guest.shares;
    in
    lib.nameValuePair "belmont-guest-${guest.name}" {
      script = ''
        ${lib.concatMapStrings (share: ''
          [ -d ${lib.escapeShellArg share.path} ] || /usr/bin/install -d -o ${share.user} -g staff ${lib.escapeShellArg share.path}
        '') offered}
        ${lib.getExe' pkgs.coreutils "truncate"} --size='>${toString guest.disk}' ${disk}
        rm -f ${socket}
        ${lib.getExe' pkgs.vfkit "vfkit"} --cpus "$(/usr/sbin/sysctl -n hw.ncpu)" ${
          lib.escapeShellArgs (
            [
              "--memory"
              (toString (guest.memory / 1048576))
              "--bootloader"
              "efi,variable-store=${directory}/efi-variables,create"
              "--device"
              "virtio-blk,path=${disk}"
              "--device"
              "virtio-net,nat,mac=${mac guest.name}"
              "--device"
              "virtio-serial,logFilePath=${directory}/console.log"
              "--device"
              "virtio-rng"
              "--restful-uri"
              "unix://${socket}"
            ]
            ++ lib.concatMap (share: [
              "--device"
              "virtio-fs,sharedDir=${share.path},mountTag=${share.tag}"
            ]) offered
          )
        } &
        vfkit=$!
        # launchd's SIGTERM asks the guest to power off through vfkit's REST interface; vfkit exits
        # once the guest has, or launchd kills it at ExitTimeOut.
        trap '/usr/bin/curl --silent --unix-socket ${socket} --header "Content-Type: application/json" --data "{\"state\":\"Stop\"}" http://localhost/vm/state' TERM
        while kill -0 "$vfkit" 2> /dev/null; do
          wait "$vfkit"
        done
      '';
      serviceConfig = {
        KeepAlive.PathState.${disk} = true;
        # Longer than systemd's default stop timeout, 90 s, so a guest's units stop in time.
        ExitTimeOut = 120;
        StandardErrorPath = "/var/log/belmont-guest-${guest.name}.log";
      };
    };
in
{
  options.services.belmont.guests = lib.mkOption {
    type = lib.types.listOf (
      lib.types.submodule {
        options = {
          name = lib.mkOption {
            type = lib.types.str;
            description = "The guest's host name.";
          };
          memory = lib.mkOption {
            type = lib.types.ints.positive;
            description = "The guest's memory in bytes.";
          };
          disk = lib.mkOption {
            type = lib.types.ints.positive;
            description = "The size of the guest's disk in bytes.";
          };
          image = lib.mkOption {
            type = lib.types.str;
            description = "The path of the disk the guest boots from, which `belmont build` writes.";
          };
          users = lib.mkOption {
            type = lib.types.listOf lib.types.str;
            description = "The host's users, whose homes' folders the guest shares.";
          };
          shares = lib.mkOption {
            type = lib.types.listOf lib.types.str;
            description = "The folders below each user's home the guest mounts.";
          };
        };
      }
    );
    readOnly = true;
    description = "The guests the host runs as their hypervisor.";
  };

  config = {
    launchd.daemons = lib.listToAttrs (map daemon cfg.guests);

    system.activationScripts.extraActivation.text = lib.concatMapStrings (
      guest:
      let
        directory = dirOf guest.image;
      in
      ''
        install -d -m 0711 -o root -g wheel ${
          lib.escapeShellArgs [
            (dirOf (dirOf directory))
            (dirOf directory)
          ]
        }
        install -d -m 0770 -o root -g admin ${lib.escapeShellArg directory}
      ''
    ) cfg.guests;
  };
}
