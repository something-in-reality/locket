# The guests a darwin host runs, as belmont.guests lists them: each a NixOS host of the cluster in
# a virtual machine of vfkit, run by the launchd daemon `belmont-guest-<name>` as the host's primary
# user, `system.primaryUser`.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.belmont;
  # virtio-fs writes each file the guest creates as the user that runs vfkit, so the guest's files
  # on the host are this user's.
  user = config.system.primaryUser;
  inherit (import ../shares.nix lib) home shares;

  # A locally administered unicast MAC: 02, then the first five bytes of the name's SHA-256.
  mac =
    name:
    let
      digest = builtins.hashString "sha256" name;
    in
    lib.concatStringsSep ":" ([ "02" ] ++ lib.genList (i: builtins.substring (2 * i) 2 digest) 5);

  # The guest's directory holds `disk.raw`, which `belmont build` and `belmont apply` write as the
  # primary user; `efi-variables`; `console.log`, the guest's console; `vfkit.sock`, vfkit's REST
  # interface; and `vfkit.log`, the daemon's standard error.
  daemon =
    guest:
    let
      directory = dirOf guest.image;
      disk = guest.image;
      socket = "${directory}/vfkit.sock";
      # The guest's shares, folders of the primary user's home, each under ../shares.nix's tag.
      offered = shares home [ user ] guest.shares;
    in
    lib.nameValuePair "belmont-guest-${guest.name}" {
      command = lib.getExe (
        pkgs.writeShellApplication {
          name = "belmont-guest-${guest.name}";
          runtimeInputs = [
            pkgs.coreutils
            pkgs.curl
            pkgs.vfkit
          ];
          # Each share missing in the user's home is created, and the disk grows to the guest's
          # declared size, which systemd-repart grows the pool into on the guest's next boot. The
          # machine has every core of the host, the firmware's variables created anew at each
          # start, since the disk alone decides what boots, and a MAC derived from the guest's name.
          text = ''
            ${lib.concatMapStrings (share: ''
              mkdir -p ${lib.escapeShellArg share.path}
            '') offered}
            truncate --size='>${toString guest.disk}' ${lib.escapeShellArg disk}
            rm -f ${lib.escapeShellArg socket}
            vfkit --cpus "$(/usr/sbin/sysctl -n hw.ncpu)" ${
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
            # launchd's SIGTERM asks the guest to power off through vfkit's REST interface; vfkit
            # exits once the guest has, or launchd kills it at ExitTimeOut. vfkit receives no
            # signal, since its own SIGTERM handler forces the machine off after 5 s.
            stop() {
              curl --silent --unix-socket ${lib.escapeShellArg socket} \
                --header "Content-Type: application/json" --data '{"state":"Stop"}' \
                http://localhost/vm/state || true
            }
            trap stop TERM
            # wait returns 143 when the trap interrupts it, and vfkit's status when it exits.
            while kill -0 "$vfkit" 2> /dev/null; do
              wait "$vfkit" || true
            done
          '';
        }
      );
      serviceConfig = {
        UserName = user;
        # launchd starts the daemon once the guest's disk exists, and again whenever vfkit exits.
        KeepAlive.PathState.${disk} = true;
        # Longer than systemd's default stop timeout, 90 s, so a guest's units stop in time.
        ExitTimeOut = 120;
        StandardErrorPath = "${directory}/vfkit.log";
      };
    };
in
{
  config = {
    assertions = [
      {
        assertion = cfg.guests == [ ] || user != null;
        message = "a darwin host runs its guests as its primary user; set `system.primaryUser`";
      }
    ]
    # The guest mounts each share at its path relative to the primary user's home on the guest.
    ++ map (guest: {
      assertion = guest.shares == [ ] || user == null || lib.elem user guest.users;
      message = "guest `${guest.name}` mounts folders of `${user}`, the primary user, which runs it; expected the guest to carry `${user}`";
    }) cfg.guests;

    launchd.daemons = lib.listToAttrs (map daemon cfg.guests);

    # The guest's directory, the primary user's, mode 0700, below two of root's, mode 0711.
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
        install -d -m 0700 -o ${lib.escapeShellArg user} -g staff ${lib.escapeShellArg directory}
      ''
    ) cfg.guests;
  };
}
