# The check `hypervisor`, over declaration's fixture: its Mac `laptop`, whose primary user is
# `dyl`, and its guest `dev-3`, which states nested virtualization, composed with this module and
# build's test module `edge`. The guest imports the hypervisor's module, which serves that user's
# home, and its vsock socket runs locket's sshd. The Mac holds the guest's file, with sound output
# and input and no `displays` key, and its agent, which names no store path: a change of the guest
# or of the hypervisor leaves the agent, and so the running guest, as it is, and the hypervisor
# applies the file at the guest's next start. `dev-5`, a machine that exists, has none of it; a
# guest of an undeclared Mac is refused.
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
  stated.laptop = [ { system.primaryUser = "dyl"; } ];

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
        nixos = edge.nixos ++ [ ./module.nix ];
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
  ssh = guest.systemd.services."hypervisor-ssh@".serviceConfig;
  mac = fixture.laptop.config;
  file = mac.locket.guests.dev-3;
  agent = mac.launchd.user.agents.hypervisor-dev-3.serviceConfig;
  other = fixture.dev-5;
  stray = compose (lib.recursiveUpdate (rendered "dev-3") { machine.hypervisor.host = "dev-5"; });
in
{
  hypervisor =
    assert lib.all lib.isString [
      guest.system.build.toplevel.drvPath
      mac.system.build.toplevel.drvPath
    ];
    assert guest.hypervisor.home == "dyl" && guest.services.samba.settings.dev-3.path == "/home/dyl";
    assert lib.hasSuffix "/bin/locket-daemon sshd" ssh.ExecStart && ssh.StateDirectory == "locket";
    assert refused fixture.dev-3 == [ ];
    assert file.memory == "12GiB" && file.disk_size == "64GiB" && file.home;
    assert !file ? displays && file.sound.input && file.sound.output && file.nested_virtualization;
    assert !file ? share;
    assert agent.KeepAlive.PathState ? "/var/lib/locket/guests/dev-3/disk.raw";
    assert !lib.hasInfix builtins.storeDir (builtins.toJSON agent);
    assert !other.config.services.samba.enable && other.config.hypervisor.home == null;
    assert
      refused stray == [
        "unknown Mac `dev-5` of guest `dev-3`\nhelp: name a darwin host of the locket as its `host`"
      ];
    pkgs.emptyFile;
}
