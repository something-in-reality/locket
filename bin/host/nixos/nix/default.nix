# belmont-nixos: this host's place in the cluster. One daemon owning the mesh
# endpoint and every task the log hands it: bridge the log on its host, serve
# blobs everywhere, fold the deploys and switch the system.
#
# The credential's whole path, verified against systemd v257:
#   1. Image assembly writes ESP:/loader/credentials/belmont.cred, the
#      belmont.v1.Credential bytes encrypted as
#      `systemd-creds encrypt --with-key=null --name=belmont` produces them,
#      written in-tree by build/src/image/encrypted.rs. Null-key mode is systemd's
#      own TPM2-absent encryption: the payload is plaintext, and the encryption
#      is only what lets the chain below accept it. The file is base64, as
#      every encrypted credential systemd reads is.
#   2. systemd-stub packs /loader/credentials/*.cred into a cpio placed at
#      /.extra/global_credentials/ in the initrd, measured into TPM PCR 12.
#   3. The initrd's PID 1 imports them, `.cred` stripped so the name is
#      protocol::CREDENTIAL, into /run/credentials/@encrypted. Always that
#      bucket: the ESP is untrusted, so systemd refuses to treat its files as
#      plain system credentials. Requires the systemd initrd, which boot.nix
#      enables.
#   4. LoadCredentialEncrypted= below opens the credential from the manager's
#      encrypted set, un-base64ing it, verifying the AES-256-GCM tag, and
#      checking the name the file embeds against the one asked for, and lays
#      the plaintext at $CREDENTIALS_DIRECTORY/belmont, read-only, in
#      non-swappable memory.
# A present-but-malformed credential fails the unit right here, loudly. A
# *missing* one is quiet by design in systemd, where nothing built-in shouts
# for us, so the loud, named failure on absence is the daemon's own first act
# (`protocol::Credential::from_boot`, which every unit reading this
# credential begins with).
{
  lib,
  pkgs,
  config,
  ...
}:
let
  # The names, addresses and bounds this host's units spell:
  # protocol/machine.json is what protocol::Machine renders, and a pinning test
  # holds the two together, so a unit here and the program it starts cannot
  # drift apart. It also names the document a generation carries its sealed
  # placements in, and the watchdog bound the daemon reports inside.
  machine = builtins.fromJSON (builtins.readFile ../../../../crates/protocol/machine.json);
  # The object service's one knob reaches the daemon's config exactly
  # where the composer selected the object module (crates/object/nix), and
  # the builder's declared remote and knobs exactly where the builder module
  # (bin/services/builder/nix) was: presence in the config enables the task.
  grace = config.belmont.object.grace-days or null;
  builder = config.belmont.builder or null;
  # Where the cluster's services are, from the one option composition writes
  # (`belmont.topology`, build/nix/compose.nix). The config file says where the
  # log is, from the config the closure carries, superseding the values the
  # credential bootstraps with. The topology rides lock::Input, which
  # lock::Lock::digest hashes, so relocating the log moves every host's digest
  # and reaches each of them as an ordinary deploy. Object placement is carried
  # in each Deploy instead, which is where the daemon reads it. A host with no
  # topology is the generic image's: bootstrap values alone.
  topology = config.belmont.topology;
  settings = {
    log = if topology == null then [ ] else topology.log;
  }
  // lib.optionalAttrs (grace != null) { object.grace-days = grace; }
  // lib.optionalAttrs (builder != null) {
    builder = {
      inherit (builder)
        repo
        jobs
        cores
        ;
    };
  };
  configFile = (pkgs.formats.toml { }).generate "belmont-nixos.toml" settings;

  # The sealed placements this generation carries, laid in the toplevel under
  # the name protocol::Machine declares. The daemon reads them out of the
  # running generation rather than out of its own config, so a rotation is an
  # ordinary deploy; the blobs are in the closure because the document names
  # them. Every closure carries the document, empty where a system has no
  # placements, so the read has one case.
  sealed = pkgs.writeText machine.sealed (builtins.toJSON config.belmont.sealed);
in
{
  config = {
    system.systemBuilderCommands = "ln -s ${sealed} $out/${machine.sealed}";

    # The mesh's two UDP ports: the daemon's fixed QUIC socket, and mDNS
    # discovery on the number IANA gives it. Every protocol uses these;
    # everything else stays closed.
    networking.firewall.allowedUDPPorts = [
      5353
      machine.mesh-port
    ];

    # Every host substitutes through its own daemon's loopback cache, and
    # closures cross the mesh as blobs, never HTTP. The address is where
    # `object::cache` binds; http is how nix dials a substituter. The cache's
    # own priority (30, under cache.nixos.org's 40) decides that public paths
    # cost it a 404 and cluster closures never leave the mesh.
    #
    # `trusted=true`: this substituter is the daemon beside it, serving bytes
    # iroh-blobs verified against the hash the PathInfo names: one trust
    # domain, and a signature over the same bytes would add nothing. The
    # upstream cache keeps nix's stock trust, its own key and its own checks.
    nix.settings.extra-substituters = [ "http://${machine.cache}?trusted=true" ];

    # Root, no sandbox: converging is switching the system. No ordering on
    # the broker, because the daemon waits out a log that is not up yet.
    systemd.services."belmont-nixos" = {
      description = "belmont host daemon";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      # The daemon's whole PATH, spelled: the nix this cluster declared, so
      # the daemon builds and switches with the same package the system it
      # converges to carries, and the systemd whose systemctl/journalctl a
      # switch drives, named from the same authority.
      path = [
        config.nix.package
        config.systemd.package
      ];
      # The sealed placements the running generation carries, so the daemon
      # restarts — and the plaintext is rewritten — exactly when they move.
      # This is what makes a rotation reach the disk: a generation whose only
      # change is a re-sealed blob leaves every other unit alone.
      restartTriggers = [ sealed ];
      serviceConfig = {
        # tmpfs is empty at every boot and a rotation moves the bytes, so the
        # secrets are opened before the daemon serves anything. `ExecStartPre=`
        # completes before the unit counts as started, so a unit that consumes
        # a secret needs only `After=belmont-nixos.service`.
        ExecStartPre = "${pkgs.belmont-nixos}/bin/belmont-nixos open";
        ExecStart = "${pkgs.belmont-nixos}/bin/belmont-nixos ${configFile}";
        # The builder task's out-links live here (`builder::STATE`), each a
        # gc root holding a just-built closure through the window between the
        # build and the blobs that carry it being rooted.
        StateDirectory = "belmont-builder";
        # The credential's name, from the document above: where the initrd
        # import leaves the ESP credential (step 4 above).
        LoadCredentialEncrypted = machine.credential;
        # The build task writes the nix expressions it composes through a
        # temporary directory on every pass; a private /tmp keeps a SIGKILL
        # mid-build from leaving one in the shared namespace, and systemd
        # collects the private one with the unit.
        PrivateTmp = true;
        Restart = "on-failure";
        RestartSec = 5;
        # The daemon reports itself alive on every step its converge loop
        # takes: a pass completed, and a round attempted whether or not a log
        # answered. A process that stops stepping stops reporting, and systemd
        # restarts it rather than leaving the unit green with a wedged process
        # behind it. `NotifyAccess=` is `none` for a service that is not
        # `Type=notify`, and the report is the daemon's own main process, so
        # the unit grants exactly that. The bound is the same document the
        # daemon reads it from, and `belmont-nixos`' converge holds it against
        # its own pace at compile time.
        NotifyAccess = "main";
        WatchdogSec = machine.watchdog-seconds;
      };
    };
  };
}
