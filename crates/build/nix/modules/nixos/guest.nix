# A guest of the hypervisor, beside the hypervisor's own guest module: whose home its Mac mounts,
# the shares it mounts of its Mac, and the sshd its vsock socket runs. compose imports it for a
# guest alone.
{ config, lib, ... }:
let
  inherit (config.locket.hypervisor) users shares;

  # The guest's shares, each at its path below its user's home, `users.users.<user>.home`.
  mounts = (import ../shares.nix lib).shares (user: config.users.users.${user}.home) users shares;
in
{
  # The Mac mounts the home of the first user the guest shares with it, at ~/<guest>.
  hypervisor.home = lib.mkIf (users != [ ]) (lib.head users);

  # Each connection to the vsock socket is one `locket sshd`, which runs the sshd of locket's
  # closure on the configuration the host's process writes in its state directory, as each stream
  # over iroh is: the host's keys derive from its seed on both, and the guest listens on no TCP
  # port. A module of the declaration that enables NixOS's own sshd overrides this.
  services.openssh.enable = lib.mkOverride 900 false;
  systemd.services."hypervisor-ssh@".serviceConfig = {
    ExecStart = lib.mkForce "-${lib.getExe config.services.locket.package} sshd";
    StateDirectory = "locket";
  };

  # A guest mounts each share at its path. A share the hypervisor does not offer leaves its
  # path empty and the boot unaffected.
  fileSystems = lib.listToAttrs (
    map (
      share:
      lib.nameValuePair share.path {
        device = share.tag;
        fsType = "virtiofs";
        options = [ "nofail" ];
      }
    ) mounts
  );

  # The directories between a user's home and a share belong to the user, as the rest of the
  # home does: systemd creates a mount point's missing parents as root.
  systemd.tmpfiles.settings."10-locket-shares" = lib.listToAttrs (
    lib.concatMap (
      share:
      map (
        directory:
        lib.nameValuePair directory {
          d = {
            inherit (share) user;
            inherit (config.users.users.${share.user}) group;
            mode = "0755";
          };
        }
      ) share.parents
    ) mounts
  );
}
