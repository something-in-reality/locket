# A guest of the hypervisor: a NixOS host whose `locket.machine` is
# `{ hypervisor = { host; memory; disk; }; }`, run by its Mac, the darwin host `host`, which reads
# the guest's system (darwin.nix). It imports the hypervisor's guest module, whose sshd on vsock
# runs locket's, and mounts the home of its Mac's `system.primaryUser`, who runs the hypervisor,
# where it has that user. Every guest has the same devices, which its Mac's file of it states.
{
  config,
  lib,
  inputs,
  systems,
  ...
}:
let
  cfg = config.locket;
  machine = if cfg.machine == null then { } else cfg.machine.hypervisor or { };
  guest = machine != { };

  # The guest's Mac, when it is a darwin host of the locket, and the user who runs its hypervisor.
  mac = lib.findFirst (system: lib.hasSuffix "-darwin" system.config.locket.system) null (
    lib.optional (guest && systems ? ${machine.host}) systems.${machine.host}
  );
  user = if mac == null then null else mac.config.system.primaryUser;

  # The hypervisor's guest module: its options on every host, its configuration on a guest alone.
  hypervisor = inputs.locket.inputs.hypervisor.nixosModules.guest;
  onGuest = lib.setFunctionArgs (
    args:
    let
      module = hypervisor args;
    in
    {
      inherit (module) options;
      config = lib.mkIf guest module.config;
    }
  ) (lib.functionArgs hypervisor);
in
{
  imports = [ onGuest ];

  config = lib.mkIf guest {
    assertions = [
      {
        assertion = mac != null;
        message = "unknown Mac `${machine.host}` of guest `${cfg.name}`\nhelp: name a darwin host of the locket as its `host`";
      }
    ];

    hypervisor.home = lib.mkIf (user != null && lib.elem user cfg.users) user;

    # Each connection to the vsock socket is one `locket-daemon sshd`, the sshd of locket's
    # closure with the keys the host's seed derives, as each stream over iroh is. A part that
    # enables NixOS's own sshd overrides this.
    services.openssh.enable = lib.mkOverride 900 false;
    systemd.services."hypervisor-ssh@".serviceConfig = {
      ExecStart = lib.mkForce "-${lib.getExe' config.services.locket.package "locket-daemon"} sshd";
      StateDirectory = "locket";
    };
  };
}
