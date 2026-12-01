# A guest's homes, which its hypervisor mounts: the home of each user the guest shares with its
# hypervisor, served over SMB 3 as the share named for the user, to the hypervisor alone, every
# file operation as that user. The hypervisor is the guest's gateway on its one link, vmnet's
# bridge on the Mac, which systemd's nss-myhostname names `_gateway`. darwin/guests.nix mounts
# each share at ~/<guest> on the Mac.
{ config, lib, ... }:
let
  cfg = config.belmont;
  users = lib.optionals (cfg.hypervisor != null) cfg.hypervisor.users;
in
{
  config = lib.mkIf (users != [ ]) {
    services.samba = {
      enable = true;
      nmbd.enable = false;
      winbindd.enable = false;
      settings = {
        global = {
          "server min protocol" = "SMB3";
          "smb ports" = "445";
          "disable netbios" = "yes";
          # The hypervisor alone, by the name of the guest's gateway, which nss-myhostname
          # resolves both ways.
          "hosts allow" = "_gateway";
          "hosts deny" = "ALL";
          "hostname lookups" = "yes";
          # Every connection is a guest's: the hypervisor mounts without a password.
          "map to guest" = "Bad User";
          "load printers" = "no";
          "printing" = "bsd";
          "printcap name" = "/dev/null";
          "disable spoolss" = "yes";
          # macOS's metadata and extended attributes as the files' extended attributes, and
          # names in their own characters.
          "vfs objects" = "catia fruit streams_xattr";
          "fruit:encoding" = "native";
          # Finder's per-folder view settings stay off the guest's disk.
          "veto files" = "/.DS_Store/";
          "delete veto files" = "yes";
        };
      }
      // lib.genAttrs users (user: {
        path = config.users.users.${user}.home;
        "read only" = "no";
        "guest ok" = "yes";
        "guest only" = "yes";
        "force user" = user;
        "force group" = config.users.users.${user}.group;
        # Names as ext4 holds them, without a search for another case.
        "case sensitive" = "yes";
        browseable = "no";
      });
    };
    networking.firewall.allowedTCPPorts = [ 445 ];
  };
}
