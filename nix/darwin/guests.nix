# The guests a darwin host runs, as belmont.guests lists them: each a NixOS host in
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

  # A MAC as macOS's DHCP server writes it in /var/db/dhcpd_leases: each byte without its leading
  # zero.
  leased = address: lib.concatMapStringsSep ":" (lib.removePrefix "0") (lib.splitString ":" address);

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
      # The primary user's home on the guest, which the guest serves as the SMB share named for
      # the user (nixos/homes.nix) when the guest carries the user, mounted at ~/<guest>.
      mounted = lib.elem user guest.users;
      point = lib.escapeShellArg "${home user}/${guest.name}";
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
          # machine has every core of the host and nested virtualization, the firmware's variables created anew at each
          # start, since the disk alone decides what boots, and a MAC derived from the guest's name.
          text = ''
            ${lib.concatMapStrings (share: ''
              mkdir -p ${lib.escapeShellArg share.path}
            '') offered}
            ${lib.optionalString mounted ''
              # The guest's address: the lease vmnet's DHCP server holds for its MAC.
              address() {
                /usr/bin/awk -v hw=${lib.escapeShellArg "hw_address=1,${leased (mac guest.name)}"} \
                  '/ip_address=/ { sub(/.*=/, ""); ip = $0 } $1 == hw { print ip; exit }' \
                  /var/db/dhcpd_leases
              }
              # Whether the guest's home is mounted at ~/<guest>.
              attached() {
                /sbin/mount | /usr/bin/grep -F ${lib.escapeShellArg " on ${home user}/${guest.name} ("} > /dev/null
              }
              # Unmounts the guest's home, by force when a file is open, and removes its empty
              # mount point.
              detach() {
                if attached; then
                  /sbin/umount ${point} || /sbin/umount -f ${point} || true
                fi
                rmdir ${point} 2> /dev/null || true
              }
              # Mounts the guest's home once the guest's SMB server answers, while vfkit runs. A
              # mount point that holds files of the Mac's own stays as it is.
              attach() {
                while kill -0 "$vfkit" 2> /dev/null; do
                  ip=$(address)
                  if [ -n "$ip" ] && /usr/bin/nc -z -G 1 "$ip" 445 2> /dev/null; then
                    if [ -n "$(/usr/bin/find ${point} -mindepth 1 -maxdepth 1 2> /dev/null)" ]; then
                      echo "${home user}/${guest.name} holds files; the guest's home stays unmounted" >&2
                      return
                    fi
                    mkdir -p ${point}
                    if /sbin/mount -t smbfs -o nobrowse,soft "//guest:@$ip/${user}" ${point}; then
                      return
                    fi
                  fi
                  sleep 2
                done
              }
              # A mount the last run left, as when launchd killed it.
              detach
            ''}
            truncate --size='>${toString guest.disk}' ${lib.escapeShellArg disk}
            rm -f ${lib.escapeShellArg socket}
            # Every core but two, which stay with the Mac's own programs.
            cores=$(/usr/sbin/sysctl -n hw.ncpu)
            vfkit --cpus "$((cores > 4 ? cores - 2 : cores))" ${
              lib.escapeShellArgs (
                [
                  "--nested"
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
            ${lib.optionalString mounted ''
              attach &
              attaching=$!
            ''}
            # launchd's SIGTERM unmounts the guest's home, then asks the guest to power off through
            # vfkit's REST interface; vfkit exits once the guest has, or launchd kills it at
            # ExitTimeOut. vfkit receives no signal, since its own SIGTERM handler forces the
            # machine off after 5 s.
            stop() {
              ${lib.optionalString mounted "detach"}
              curl --silent --unix-socket ${lib.escapeShellArg socket} \
                --header "Content-Type: application/json" --data '{"state":"Stop"}' \
                http://localhost/vm/state || true
            }
            trap stop TERM
            # wait returns 143 when the trap interrupts it, and vfkit's status when it exits.
            while kill -0 "$vfkit" 2> /dev/null; do
              wait "$vfkit" || true
            done
            ${lib.optionalString mounted ''
              kill "$attaching" 2> /dev/null || true
              detach
            ''}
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
    # The guest mounts each share at its path relative to the primary user's home on the guest.
    assertions = map (guest: {
      assertion = guest.shares == [ ] || user == null || lib.elem user guest.users;
      message = "user `${user}` missing from `users` of guest `${guest.name}`; add it to share folders";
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
