# The guests a darwin host runs, as locket.guests lists them: each a NixOS host in a virtual
# machine of the hypervisor, one process per guest, run in the login session of the host's primary
# user, `system.primaryUser`, by the launchd agent `hypervisor-<name>`.
#
# locket states a guest's name, directory, disk size, memory, shares, whether its home is mounted,
# whether it runs with nested virtualization, and its devices, its sound and displays, which the
# guest's own system states, in `<name>.toml` beside the guest's directory; the hypervisor derives
# the rest and reads the file again when it changes, applying a change of the devices at the
# guest's next start. Activation installs the app in the primary user's `~/Applications`, signed with that user's identity, so macOS's permissions name
# one program across releases; the agent runs that copy, never the store's.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.locket;
  # virtio-fs writes each file the guest creates as the user that runs the hypervisor, so the
  # guest's files on the host are this user's.
  user = config.system.primaryUser;
  home = config.system.primaryUserHome;
  inherit (import ../shares.nix lib) shares;
  inherit (pkgs.stdenv.hostPlatform) system;
  inherit (self.inputs) hypervisor;

  # The program that installs the app in `~/Applications`, signed with the user's identity, which
  # it creates when the user has none; and the installed copy's program, the one macOS's
  # permissions and the virtualization entitlement name.
  install = lib.getExe hypervisor.packages.${system}.hypervisor-install;
  program = "${home}/Applications/Hypervisor.app/Contents/MacOS/hypervisor";

  # The guests' directory: each guest's own, `<name>/`, which holds `disk.raw`, written by
  # `locket deploy` on the Mac as the primary user, and what the hypervisor keeps of the guest;
  # and each guest's configuration, `<name>.toml`.
  guests = dirOf (dirOf (lib.head cfg.guests).image);
  directory = guest: dirOf guest.image;
  file = guest: "${guests}/${guest.name}.toml";

  # A guest's configuration as the hypervisor reads it: its home, the first of the users both
  # hosts carry, mounted at ~/<guest>, and its shares, folders of the primary user's home.
  configuration =
    guest:
    (pkgs.formats.toml { }).generate "${guest.name}.toml" {
      inherit (guest) name;
      directory = directory guest;
      disk_size = "${toString guest.disk}B";
      memory = "${toString guest.memory}B";
      home = guest.users != [ ];
      # With it the guest has /dev/kvm, and the hypervisor shuts it down at a stop and boots it at
      # a start.
      nested_virtualization = guest.nested-virtualization;
      sound = {
        output = guest.sound;
        input = guest.sound;
      };
      # Each a window on the Mac; with one, the hypervisor powers the guest off at a stop and boots
      # it at a start.
      inherit (guest) displays;
      share = map (share: { inherit (share) path; }) (shares (_: home) [ user ] guest.shares);
    };

  agent =
    guest:
    lib.nameValuePair "hypervisor-${guest.name}" {
      serviceConfig = {
        ProgramArguments = [
          program
          "run"
          (file guest)
        ];
        RunAtLoad = true;
        # launchd starts the agent once the guest's disk exists, and again whenever it exits.
        KeepAlive.PathState.${guest.image} = true;
        # launchd's longest wait from SIGTERM to SIGKILL: it lowers larger values to 60, and
        # without the key it waits 5 s. The hypervisor ends every stop within 50 s.
        ExitTimeOut = 60;
        # Without a process type launchd applies light resource limits, throttling CPU and I/O.
        ProcessType = "Interactive";
        StandardErrorPath = "${directory guest}/hypervisor.log";
      };
    };
in
{
  config = lib.mkIf (cfg.guests != [ ]) {
    # The guest mounts each share at its path relative to the primary user's home on the guest.
    assertions = map (guest: {
      assertion = guest.shares == [ ] || lib.elem user guest.users;
      message = "user `${user}` missing from `users` of guest `${guest.name}`\nhelp: add `${user}` to the guest's `users`";
    }) cfg.guests;

    launchd.user.agents = lib.listToAttrs (map agent cfg.guests);

    system.activationScripts.extraActivation.text = ''
      # The directory above the guests' is root's, mode 0711; the guests' directory and each
      # guest's own are the primary user's, mode 0700, so `locket deploy` creates a guest as that
      # user; each configuration replaces the last in one rename.
      install -d -m 0711 -o root -g wheel ${lib.escapeShellArg (dirOf guests)}
      install -d -m 0700 -o ${lib.escapeShellArg user} -g staff ${lib.escapeShellArg guests}
      ${lib.concatMapStrings (guest: ''
        install -d -m 0700 -o ${lib.escapeShellArg user} -g staff ${lib.escapeShellArg (directory guest)}
        install -m 0644 ${configuration guest} ${lib.escapeShellArg "${file guest}.new"}
        mv -f ${lib.escapeShellArg "${file guest}.new"} ${lib.escapeShellArg (file guest)}
      '') cfg.guests}
      # The app of this system's hypervisor, installed and signed as the primary user; the
      # program does nothing when that build is installed already.
      /usr/bin/sudo --user=${lib.escapeShellArg user} --set-home -- ${install} > /dev/null
    '';
  };
}
