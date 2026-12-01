# A guest of the hypervisor, beside the hypervisor's own guest module: whose home its Mac mounts,
# and the sshd its vsock socket runs.
{ config, lib, ... }:
let
  inherit (config.belmont.hypervisor) users;
in
{
  # The Mac mounts the home of the first user the guest shares with it, at ~/<guest>.
  hypervisor.home = lib.mkIf (users != [ ]) (lib.head users);

  # Each connection to the vsock socket is one `belmont sshd`, which runs the sshd of belmont's
  # closure on the configuration the host's process writes in its state directory, as each stream
  # over iroh is: the host's keys derive from its seed on both, and the guest listens on no TCP
  # port. A module of the declaration that enables NixOS's own sshd overrides this.
  services.openssh.enable = lib.mkOverride 900 false;
  systemd.services."hypervisor-ssh@".serviceConfig = {
    ExecStart = lib.mkForce "-${lib.getExe config.services.belmont.package} sshd";
    StateDirectory = "belmont";
  };
}
