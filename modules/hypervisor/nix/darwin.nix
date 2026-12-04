# A Mac's guests: each host whose `locket.machine.hypervisor.host` names this Mac, read through
# `systems`, run by the hypervisor as the primary user's launchd agent `hypervisor-<name>`. Its
# file, `<name>.toml` in /var/lib/locket/guests (`hypervisor::Hypervisor::GUESTS`), holds its
# memory, disk and nested virtualization from its table, and from its system its sound, whether
# its home is mounted, and the folders of the primary user's home it mounts. Activation installs
# the app in `~/Applications`, signed with that user's identity, so macOS's permissions name one
# program, and `hypervisor` on the PATH runs it: `hypervisor display <guest>` opens a display.
{
  config,
  lib,
  pkgs,
  inputs,
  systems,
  ...
}:
let
  # virtio-fs writes each file a guest creates as the user who runs the hypervisor.
  user = config.system.primaryUser;
  home = config.system.primaryUserHome;
  hypervisor = inputs.locket.inputs.hypervisor;
  install = lib.getExe hypervisor.packages.${pkgs.stdenv.hostPlatform.system}.hypervisor-install;
  program = "${home}/Applications/Hypervisor.app/Contents/MacOS/hypervisor";

  # Each guest's own directory holds `disk.raw`, which `locket deploy` on the Mac writes as the
  # primary user, and what the hypervisor keeps of the guest.
  guests = "/var/lib/locket/guests";
  directory = name: "${guests}/${name}";
  file = name: "${guests}/${name}.toml";

  machine =
    system:
    let
      inherit (system.config.locket) machine;
    in
    if machine == null then { } else machine.hypervisor or { };
  hosted = lib.filterAttrs (_: system: (machine system).host or null == config.locket.name) systems;

  settings = name: system: {
    inherit name;
    directory = directory name;
    inherit (machine system) memory;
    disk_size = (machine system).disk;
    nested_virtualization = (machine system).nested-virtualization or false;
    home = system.config.hypervisor.home != null;
    sound = {
      output = system.config.locket.sound;
      input = system.config.locket.sound;
    };
    share = map (share: { path = "${home}/${share}"; }) system.config.locket.shares;
  };
  toml = name: (pkgs.formats.toml { }).generate "${name}.toml" config.locket.guests.${name};

  agent = name: {
    serviceConfig = {
      ProgramArguments = [
        program
        "run"
        (file name)
      ];
      RunAtLoad = true;
      # launchd starts the agent once the guest's disk exists, and again whenever it exits.
      KeepAlive.PathState."${directory name}/disk.raw" = true;
      # launchd's longest wait from SIGTERM to SIGKILL; the hypervisor stops within 50 s.
      ExitTimeOut = 60;
      # Without a process type launchd throttles the agent's CPU and I/O.
      ProcessType = "Interactive";
      StandardErrorPath = "${directory name}/hypervisor.log";
    };
  };
in
{
  options.locket.guests = lib.mkOption {
    type = lib.types.attrsOf (lib.types.attrsOf lib.types.anything);
    default = { };
    internal = true;
    description = "The guests the Mac runs, each by name with what the hypervisor's file of it holds.";
  };

  config = lib.mkIf (hosted != { }) {
    locket.guests = lib.mapAttrs settings hosted;
    assertions = [
      {
        assertion = user != null;
        message = "host `${config.locket.name}` runs guests and states no `system.primaryUser`\nhelp: set the user who runs the hypervisor";
      }
    ];
    environment.systemPackages = [ (pkgs.writeShellScriptBin "hypervisor" ''exec ${program} "$@"'') ];
    launchd.user.agents = lib.mapAttrs' (
      name: _: lib.nameValuePair "hypervisor-${name}" (agent name)
    ) hosted;

    # The directory above the guests' is root's, mode 0711; the guests' directory and each guest's
    # own are the primary user's, mode 0700; each file replaces the last in one rename. The
    # install program does nothing when this build of the app is installed already.
    system.activationScripts.extraActivation.text = ''
      install -d -m 0711 -o root -g wheel ${dirOf guests}
      install -d -m 0700 -o ${lib.escapeShellArg user} -g staff ${guests}
      ${lib.concatMapAttrsStringSep "\n" (name: _: ''
        install -d -m 0700 -o ${lib.escapeShellArg user} -g staff ${directory name}
        install -m 0644 ${toml name} ${file name}.new
        mv -f ${file name}.new ${file name}
      '') hosted}
      /usr/bin/sudo --user=${lib.escapeShellArg user} --set-home -- ${install} > /dev/null
    '';
  };
}
