# The check `hypervisor`, over declaration's fixture: its Mac `laptop`, whose primary user is
# `dyl`, and its guest `dev-3`, which states one display, sound, two shares and nested
# virtualization, composed with this module and build's test module `edge`. Each share mounts at
# its path below the user's home, and the directory above the nested one is that user's; neither
# share is kept or bound from the guest's disk, though the core keeps `.config/locket` and a part
# `code`; a share with an empty, `.` or `..` segment is refused. The guest imports the hypervisor's module, which
# serves that user's home, and its vsock socket runs locket's sshd. The Mac holds the guest's file
# and its agent, which names no store path: a change of the guest's devices or of the hypervisor
# leaves the agent, and so the running guest, as it is, and the hypervisor applies the file at the
# guest's next start. `dev-5`, a machine that exists, has none of it and is refused each device;
# a guest of an undeclared Mac is refused.
{
  self,
  inputs,
  lib,
  pkgs,
  ...
}:
let
  rendered = name: lib.importTOML ../../../core/build/tests/configuration/${name}.toml;
  edge = self.lib.modules ../../../core/build/tests/modules;
  stated = {
    laptop = [ { system.primaryUser = "dyl"; } ];
    dev-3 = [
      {
        locket.displays = 1;
        locket.sound = true;
        locket.shares = [
          "code"
          ".config/locket"
        ];
        locket.persistence.users.dyl.directories = [ "code" ];
      }
    ];
  };

  # The system of `configuration`, with this module and what `stated` states of its host.
  compose =
    configuration:
    self.lib.compose {
      inherit configuration;
      infrastructure = ../../../core/declaration/tests/fixture;
      inputs = {
        inherit (inputs) nixpkgs nix-darwin;
        locket = self;
      };
      systems = fixture;
      modules = {
        nixos = edge.nixos ++ [ ./module.nix ] ++ stated.${configuration.name} or [ ];
        darwin = [ ./darwin.nix ] ++ stated.${configuration.name} or [ ];
      };
    };
  fixture = lib.genAttrs [ "laptop" "dev-3" "dev-5" ] (name: compose (rendered name));

  # The messages of the failed assertions of `composed`.
  refused =
    composed:
    map (assertion: assertion.message) (
      lib.filter (assertion: !assertion.assertion) composed.config.assertions
    );

  guest = fixture.dev-3.config;
  # The paths the guest binds from its disk, as impermanence's mounts state them.
  bound = map (mount: mount.where) guest.systemd.mounts;
  parents = guest.systemd.tmpfiles.settings."10-locket-shares";
  ssh = guest.systemd.services."hypervisor-ssh@".serviceConfig;
  mac = fixture.laptop.config;
  file = mac.locket.guests.dev-3;
  agent = mac.launchd.user.agents.hypervisor-dev-3.serviceConfig;
  other = fixture.dev-5;
  # Whether `paths` as the guest's shares fail its option's type.
  unshared =
    paths:
    let
      shares =
        (fixture.dev-3.extendModules { modules = [ { locket.shares = lib.mkForce paths; } ]; })
        .config.locket.shares;
    in
    !(builtins.tryEval (builtins.deepSeq shares shares)).success;
  stray = compose (lib.recursiveUpdate (rendered "dev-3") { machine.hypervisor.host = "dev-5"; });
in
{
  hypervisor =
    assert lib.all lib.isString [
      guest.system.build.toplevel.drvPath
      mac.system.build.toplevel.drvPath
    ];
    assert guest.fileSystems."/home/dyl/.config/locket".fsType == "virtiofs";
    assert
      guest.fileSystems."/home/dyl/code".device
      == builtins.substring 0 36 (builtins.hashString "sha256" "/Users/dyl/code");
    assert lib.attrNames parents == [ "/home/dyl/.config" ];
    assert lib.all (share: !lib.elem share (guest.locket.persistence.kept ++ bound)) [
      "/home/dyl/code"
      "/home/dyl/.config/locket"
    ];
    assert lib.elem "/var/lib/locket" guest.locket.persistence.kept;
    assert
      parents."/home/dyl/.config".d.user == "dyl" && parents."/home/dyl/.config".d.group == "users";
    assert guest.hypervisor.home == "dyl" && guest.services.samba.settings.dev-3.path == "/home/dyl";
    assert lib.hasSuffix "/bin/locket-daemon sshd" ssh.ExecStart && ssh.StateDirectory == "locket";
    assert refused fixture.dev-3 == [ ];
    assert file.memory == "12GiB" && file.disk_size == "64GiB" && file.home;
    assert file.displays == 1 && file.sound.input && file.sound.output && file.nested_virtualization;
    assert
      lib.all unshared [
        [ "../etc" ]
        [ "/etc" ]
        [ "code/./x" ]
        [ "code//x" ]
        [ "code/" ]
        [ "" ]
      ]
      && !unshared [ ".config/locket" ];
    assert
      map (share: share.path) file.share == [
        "/Users/dyl/code"
        "/Users/dyl/.config/locket"
      ];
    assert agent.KeepAlive.PathState ? "/var/lib/locket/guests/dev-3/disk.raw";
    assert !lib.hasInfix builtins.storeDir (builtins.toJSON agent);
    assert !other.config.services.samba.enable && other.config.hypervisor.home == null;
    assert
      refused (other.extendModules { modules = [ { locket.sound = true; } ]; }) == [
        "host `dev-5` sets `locket.sound` to true and is no guest\nhelp: remove it, only a guest of the hypervisor has sound"
      ];
    assert
      refused stray == [
        "unknown Mac `dev-5` of guest `dev-3`\nhelp: name a darwin host of the locket as its `host`"
      ];
    pkgs.emptyFile;
}
