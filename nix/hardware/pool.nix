# The pool layout: the disk recipe's mounts, /nix and /persist bound from the
# pool, and the persist set — the readable list of what survives a reboot.
# Everything else is reborn at boot.
{ disko, impermanence }:
{ config, lib, ... }:
let
  # The host's persist facts from the lock: declared directories plus every
  # delivered secret's destination, ownership derived by palm.
  facts = config.cluster.hosts.${config.networking.hostName}.persist or [ ];
  of = kind: lib.filter (p: p.kind == kind) facts;
in
{
  imports = [
    disko.nixosModules.disko
    impermanence.nixosModules.impermanence
    (import ./disk.nix "/dev/012-enroll-target")
  ];

  fileSystems."/nix" = {
    device = "/pool/nix";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };
  fileSystems."/persist" = {
    device = "/pool/persist";
    fsType = "none";
    options = [ "bind" ];
    neededForBoot = true;
  };

  environment.persistence."/persist" = {
    hideMounts = true;
    directories = [
      "/var/lib/nixos"
      "/var/lib/irohd"
      "/var/lib/systemd"
      "/var/log"
      # The log's stream directory. Central until `flat` dies — a feature can
      # only declare persistence once every host carries the option.
      "/var/lib/iggy"
    ]
    ++ map (p: {
      directory = p.path;
      inherit (p) user group mode;
    }) (of "dir");
    files = [
      "/etc/machine-id"
      "/etc/ssh/ssh_host_ed25519_key"
      "/etc/ssh/ssh_host_ed25519_key.pub"
      "/etc/ssh/ssh_host_rsa_key"
      "/etc/ssh/ssh_host_rsa_key.pub"
    ]
    ++ map (p: {
      file = p.path;
      parentDirectory = { inherit (p) user group; };
    }) (of "file");
  };
}
