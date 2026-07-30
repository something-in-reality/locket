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
  # The credential's name, from the one copy the units and the programs they
  # start both read (protocol/machine.json, pinned by protocol::machine).
  machine = builtins.fromJSON (builtins.readFile ../../protocol/machine.json);
  # What the opener reads, and how the sealed bytes reach the host: each
  # `source` is a store path, so the manifest's own references carry the
  # sealed files into the closure — placement of some other file is not what
  # brings them along.
  manifest = pkgs.writeText "belmont-secrets.json" (builtins.toJSON secrets);
  # Everything that reads a path this opener lands. Every nix invocation does:
  # nix.conf carries a required `include` of an opened path (the access tokens
  # a private data repo's fetch rides), and an include nix cannot read is an
  # error on every invocation — the daemon's first build, the daemon's own
  # builds through the nix daemon, and the optimise timer's store walk alike.
  # sshd is the fourth because a login session reads the opened files under a
  # person's home, and the session begins when sshd accepts it.
  consumers = [
    "belmont-nixos.service"
    "nix-daemon.service"
    "nix-optimise.service"
    "sshd.service"
  ];
in
{
  config = lib.mkIf (secrets != [ ]) {
    # The tmpfs root the opener rebuilds under: traversal for the consumers,
    # a listing for nobody.
    systemd.tmpfiles.rules = [ "d /run/belmont-secrets 0711 root root -" ];

    systemd.services."belmont-secrets" = {
      description = "belmont secrets: open the closure's sealed files into tmpfs";
      wantedBy = [ "multi-user.target" ];
      # Ahead of every consumer named above. Ordering against a unit a host
      # does not run is a no-op, so this names consumers rather than asking
      # which of them exist here.
      before = consumers ++ [ "multi-user.target" ];
      # And required by each of them, from this side: `RequiredBy=` lands the
      # `Requires=` in the consumer's own drop-in, so a failed opener fails
      # the units that read what it opens instead of starting them over a
      # dangling link. Paired with the ordering above, a consumer both waits
      # for the opener and dies with it — and a consumer this host does not
      # run gets a drop-in directory nothing ever loads.
      requiredBy = consumers;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-secrets ${manifest}";
        # The credential's name, from the document above — the same read the
        # daemon's unit makes, one directory away.
        LoadCredentialEncrypted = machine.credential;
      };
    };
  };
}
