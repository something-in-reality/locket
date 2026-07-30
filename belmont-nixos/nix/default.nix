# belmont-nixos: the machine's membership of the cluster — one daemon owning the
# mesh endpoint and every duty the facts hand this host: bridge the log at
# its home, serve blobs everywhere, fold deploy facts and switch the system.
#
# The credential's whole path, verified against systemd v257:
#   1. Image assembly writes ESP:/loader/credentials/belmont.cred — the
#      belmont.v1.Credential bytes in the envelope
#      `systemd-creds encrypt --with-key=null --name=belmont` produces,
#      written in-tree by image/src/envelope.rs. The null-key envelope is
#      systemd's own TPM2-absent carrier: the payload is deliberately
#      plaintext (claude/050 §2.1), the wrapping only what lets the chain
#      below accept it. The file is base64, as every encrypted credential
#      systemd reads is.
#   2. systemd-stub packs /loader/credentials/*.cred into a cpio placed at
#      /.extra/global_credentials/ in the initrd, measured into TPM PCR 12.
#   3. The initrd's PID 1 imports them — `.cred` stripped, so the name is
#      protocol::CREDENTIAL — into /run/credentials/@encrypted. Always that
#      bucket: the ESP is untrusted, so systemd refuses to treat its files as
#      plain system credentials. Requires the systemd initrd
#      (boot.initrd.systemd, the substrate's to set).
#   4. LoadCredentialEncrypted= below opens the envelope from the manager's
#      encrypted set — un-base64ing it, verifying the AES-256-GCM tag, and
#      checking the name the envelope embeds against the one asked for — and
#      lays the plaintext at $CREDENTIALS_DIRECTORY/belmont, read-only, in
#      non-swappable memory.
# A present-but-mangled credential fails the unit right here, loudly. A
# *missing* one is quiet by design in systemd — nothing built-in shouts for
# us — so the loud, named failure on absence is the daemon's own first act
# (`protocol::Credential::from_boot`, which every unit reading this
# credential begins with).
{
  lib,
  pkgs,
  config,
  ...
}:
let
  # The names and addresses this host's units spell: protocol/machine.json is
  # the one copy, and protocol::machine pins the daemon's own constants to it,
  # so a unit here and the program it starts cannot drift apart.
  machine = builtins.fromJSON (builtins.readFile ../../protocol/machine.json);
  # The object service's one knob rides into the daemon's config exactly
  # where the composer selected the object module (services/object/nix),
  # and the builder's declared remote exactly where the builder module
  # (services/builder/nix) was — presence in the config is the duty's gate.
  grace = config.belmont.object.grace-days or null;
  repo = config.belmont.builder.repo or null;
  # The builder hosts' public signing halves, derived from the seed at
  # compose (palm/nix/compose.nix) and carried to the duty here: a builder
  # derives its own secret and no other host's public half, so the set every
  # closure it builds must trust travels the closure that told it to build.
  trusted = config.belmont.builder.trusted or [ ];
  # Where the cluster's services are, from the one option composition writes
  # (`belmont.topology`, palm/nix/compose.nix). The config file says where the log
  # is — the closure's word, superseding the credential's birth values, so a
  # relocated log reaches this host as an ordinary deploy. Object placement
  # rides each Deploy fact instead, which is where the daemon reads it.
  # A host with no topology is the generic image's: birth values alone.
  topology = config.belmont.topology;
  settings = {
    log = if topology == null then [ ] else topology.log;
  }
  // lib.optionalAttrs (grace != null) { object.grace-days = grace; }
  // lib.optionalAttrs (repo != null) { builder = { inherit repo trusted; }; };
  configFile = (pkgs.formats.toml { }).generate "belmont-nixos.toml" settings;
in
{
  # The opener rides beside the daemon: same crate, same credential, same
  # derivation family.
  imports = [ ./secrets.nix ];

  config = {
    # The mesh's two UDP ports: the daemon's fixed QUIC socket, and mDNS
    # discovery on the number IANA gives it. Every protocol rides these;
    # everything else stays closed.
    networking.firewall.allowedUDPPorts = [
      5353
      machine.mesh-port
    ];

    # Every member substitutes through its own daemon's loopback cache —
    # closures cross the mesh as blobs, never HTTP. The address is where
    # `object::cache` binds; http is how nix dials a substituter. The cache's
    # own priority (30, under cache.nixos.org's 40) decides that public paths
    # cost it a 404 and cluster closures never leave the mesh.
    nix.settings.extra-substituters = [ "http://${machine.cache}" ];

    # Root, no sandbox: converging is switching the system. No ordering on
    # the broker — the daemon waits out a log that is not up yet.
    systemd.services."belmont-nixos" = {
      description = "belmont member daemon";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # The daemon's whole PATH, spelled: the nix this cluster declared —
      # the daemon builds and switches with the same package the system it
      # converges to carries — and the systemd whose systemctl/journalctl a
      # switch drives, named from the same authority.
      path = [
        config.nix.package
        config.systemd.package
      ];
      serviceConfig = {
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-nixos ${configFile}";
        # The builder duty's out-links live here (`builder::store`), each a gc
        # root that holds a just-built closure through the window between the
        # build and its facts landing durable.
        StateDirectory = "belmont-builder";
        # The credential's name, from the document above — where the initrd
        # import leaves the ESP credential (step 4 above).
        LoadCredentialEncrypted = machine.credential;
        # The signing secret transits a 0600 tempfile; a private /tmp keeps a
        # SIGKILL mid-sign from leaving it in the shared namespace, and
        # systemd collects the private one with the unit.
        PrivateTmp = true;
        Restart = "on-failure";
        RestartSec = 5;
      };
    };
  };
}
