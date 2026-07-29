# The opener: `belmont-secrets`, one shot per activation, ahead of everything
# that reads an opened path. The sealed files ride the closure; this unit
# derives the host's age identity from the credential systemd hands it and
# opens each declaration into tmpfs, where a reboot removes the plaintext and
# the next activation regenerates it.
#
# The unit is the daemon's sibling — same crate, same credential, same
# derivation family — so it rides every host, and the declarations
# (`belmont.secrets`, written by composition) are what decide whether it has
# anything to do.
{
  lib,
  pkgs,
  config,
  ...
}:
let
  inherit (config.belmont) secrets;
  # What the opener reads, and how the sealed bytes reach the host: each
  # `source` is a store path, so the manifest's own references carry the
  # sealed files into the closure — placement of some other file is not what
  # brings them along.
  manifest = pkgs.writeText "belmont-secrets.json" (builtins.toJSON secrets);
in
{
  config = lib.mkIf (secrets != [ ]) {
    # The tmpfs root the opener rebuilds under: traversal for the consumers,
    # a listing for nobody.
    systemd.tmpfiles.rules = [ "d /run/belmont-secrets 0711 root root -" ];

    systemd.services."belmont-secrets" = {
      description = "belmont secrets: open the closure's sealed files into tmpfs";
      wantedBy = [ "multi-user.target" ];
      # Ahead of every consumer of an opened path: sshd reading an authorized
      # key, the broker reading its environment file, the daemon reading a
      # nix access-tokens include. Ordering against a unit a host does not
      # run is a no-op, so this names consumers rather than asking which of
      # them exist here.
      before = [
        "sshd.service"
        "belmont-log.service"
        "belmont-nixos.service"
        # nix.conf may include an opened path — the access-tokens a private
        # data repo's fetch rides — and an include nix cannot read is an
        # error on every invocation, the daemon's first build among them.
        "nix-daemon.service"
        "multi-user.target"
      ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-secrets ${manifest}";
        # protocol::CREDENTIAL, from the manager's encrypted credential set —
        # the same read the daemon's unit makes, one directory away.
        LoadCredentialEncrypted = "belmont";
      };
    };
  };
}
