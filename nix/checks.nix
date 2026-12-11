# The flake's checks, each a rule that crosses two modules, or a module and the locket's files,
# over the fixture locket in checks/fixture/ and the fixture chain in checks/chain/:
#
# - `evaluation`: each host is a configuration of its platform's class, by its name, or by its
#   locket and its name where a chain states the name twice; the flake's `locket` is each locket's
#   file as nix reads it and each host as it evaluates, as fixture/locket.json states them, with
#   each host's system its toplevel's store path and derivation; a host's system installs its
#   host file; on Linux, the base image evaluates.
# - `modules`: a NixOS host keeps the kernel's state and cache directories and hjem's manifest,
#   and its pre-switch check reads what the host keeps; a unit that loads a sealed file starts once
#   it is written, and is restarted each time it changes where multi-user.target wants it and only
#   while it runs otherwise; a Mac's daemon that watches a sealed file is restarted each time it
#   is written; hjem places no sealed file.
#
# Each holds once it evaluates, and builds nothing but an empty file. Besides them:
#
# - `app`: the app `locket new app` writes builds for wasm32-wasip3, its crate `locket` this
#   tree's and its other crates the versions the tree's Cargo.lock names.
{ inputs, self, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      self',
      workspace,
      ...
    }:
    let
      fixture = self.lib.outputs { self = ./checks/fixture; };
      chain = self.lib.outputs { self = ./checks/chain; };

      exeter = fixture.nixosConfigurations.exeter.config;
      mac = fixture.darwinConfigurations.mac.config;

      # A store path of `name` whose hash is the first 32 characters of its name's SHA-256 in
      # nix's base 32.
      stored =
        name:
        let
          hash = builtins.convertHash {
            hash = builtins.hashString "sha256" name;
            hashAlgo = "sha256";
            toHashFormat = "nix32";
          };
        in
        "${builtins.storeDir}/${builtins.substring 0 32 hash}-${name}";

      # The flake's `locket` with each host's system, which nix's version decides, as the stand-in
      # `system-<host>` and its derivation, and each hostname's records in order of their values,
      # as modules merge them in any order.
      normal =
        evaluated:
        evaluated
        // {
          hosts = lib.mapAttrs (
            _:
            lib.mapAttrs (
              name: host:
              host
              // {
                system = {
                  path = stored "system-${name}";
                  derivation = stored "system-${name}.drv";
                };
                hostnames = lib.mapAttrs (
                  _: hostname: hostname // { records = lib.sort (a: b: a.value < b.value) hostname.records; }
                ) host.hostnames;
              }
            )
          ) evaluated.hosts;
        };

      toplevel =
        host:
        (fixture.nixosConfigurations // fixture.darwinConfigurations).${host}.config.system.build.toplevel;

      # The configuration `name` of the fixture or the chain.
      configuration =
        name:
        (fixture.nixosConfigurations // fixture.darwinConfigurations // chain.nixosConfigurations).${name};

      # Whether `system` installs `file` as its host file.
      installs =
        system: file:
        "${system.config.environment.etc."locket/host.toml".source}"
        == "${(system.pkgs.formats.toml { }).generate "host.toml" file}";

      # The check that holds where each of `holds` does, and otherwise names each that does not.
      verdict =
        holds:
        let
          failed = lib.filterAttrs (_: check: !check.held) holds;
        in
        if failed == { } then
          pkgs.emptyFile
        else
          throw (
            lib.concatStringsSep "\n" (
              lib.mapAttrsToList (rule: check: "not held: ${rule}: ${builtins.toJSON check.got}") failed
            )
          );

      evaluation = {
        "each host is a configuration of its platform's class, by its name, or by its locket and its name where a chain states the name twice" =
          let
            got = map lib.attrNames [
              fixture.nixosConfigurations
              fixture.darwinConfigurations
              chain.nixosConfigurations
            ];
          in
          {
            held =
              got == [
                [
                  "arm"
                  "exeter"
                ]
                [ "mac" ]
                [
                  "one/exeter"
                  "two/exeter"
                  "york"
                ]
              ];
            inherit got;
          };
        "the flake's `locket` is each locket's file and each host as fixture/locket.json states them" = {
          held = normal fixture.locket == normal (lib.importJSON ./checks/fixture/locket.json);
          got = normal fixture.locket;
        };
        "each host's system in the flake's `locket` is its toplevel's store path and derivation" = {
          held = lib.all (
            host:
            fixture.locket.hosts.fixture.${host}.system == {
              path = (toplevel host).outPath;
              derivation = (toplevel host).drvPath;
            }
          ) (lib.attrNames fixture.locket.hosts.fixture);
          got = lib.mapAttrs (_: host: host.system) fixture.locket.hosts.fixture;
        };
        "a host's system installs its host file: its locket's name, its own, and its locket's relay" =
          let
            got = lib.filterAttrs (name: file: !installs (configuration name) file) {
              exeter = {
                locket = "fixture";
                host = "exeter";
              };
              mac = {
                locket = "fixture";
                host = "mac";
              };
              "one/exeter" = {
                locket = "one";
                host = "exeter";
                relay = "relay.example.org";
              };
            };
          in
          {
            held = got == { };
            inherit got;
          };
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        "the base image evaluates to a system" = {
          held = lib.hasSuffix ".drv" self'.packages.image.passthru.base.config.system.build.toplevel.drvPath;
          got = null;
        };
      };

      kept = map (directory: directory.dirPath) exeter.environment.persistence."/persist".directories;
      mail = exeter.systemd.services.mail;
      restart = exeter.systemd.paths.locket-secrets-mail.pathConfig;
      tried = exeter.systemd.paths.locket-secrets-backup.pathConfig;
      kickstart = mac.environment.launchDaemons."org.nixos.locket-secrets-sync.plist".text;

      modules = {
        "a NixOS host keeps the kernel's state and cache directories and, with users, hjem's manifest" = {
          held = lib.all (path: lib.elem path kept) [
            "/var/lib/locket"
            "/var/cache/locket"
            "/var/lib/hjem"
          ];
          got = kept;
        };
        "a NixOS host's pre-switch check reads each path it keeps" = {
          held = lib.hasInfix "/home/alice/notes" exeter.system.preSwitchChecks.locket-persistence;
          got = exeter.system.preSwitchChecks.locket-persistence;
        };
        "a unit that loads a sealed file starts once it is written, and is restarted each time it changes" =
          {
            held =
              mail.unitConfig.ConditionPathExists == [ "/run/secrets/resend-key" ]
              && restart.PathChanged == [ "/run/secrets/resend-key" ]
              && restart.Unit == "locket-restart@mail.service";
            got = {
              inherit (mail) unitConfig;
              inherit restart;
            };
          };
        "a unit nothing starts at boot that loads a sealed file is restarted only while it runs" = {
          held = tried.Unit == "locket-try-restart@backup.service";
          got = tried;
        };
        "a Mac's daemon that watches a sealed file is restarted each time it is written" = {
          held =
            lib.hasInfix "<string>system/org.nixos.sync</string>" kickstart
            && lib.hasInfix "<string>/run/secrets/sync-key</string>" kickstart;
          got = kickstart;
        };
        "hjem places no sealed file" =
          let
            got =
              lib.concatMap
                (
                  config:
                  lib.filter (lib.hasPrefix "/run/secrets") (
                    map (file: toString (file.source or "")) (lib.attrValues config.hjem.users.alice.files)
                  )
                )
                [
                  exeter
                  mac
                ];
          in
          {
            held = got == [ ];
            inherit got;
          };
      };
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain workspace.toolchain;
      inherit ((lib.importTOML ../Cargo.toml).workspace.package) repository;

      # The app `app` as `locket new app` writes it, its dependency on the crate `locket` of
      # locket's repository the crate of this tree, and its Cargo.lock the tree's.
      written = pkgs.runCommand "app-source" { } ''
        ${lib.getExe self'.packages.default} new app app
        substituteInPlace app/Cargo.toml \
          --replace-fail 'git = "${repository}"' 'path = "${self}/locket"'
        cp ${../Cargo.lock} app/Cargo.lock
        mv app $out
      '';

      app = craneLib.mkCargoDerivation {
        pname = "app";
        version = "0.1.0";
        src = written;
        strictDeps = true;
        cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ../Cargo.lock; };
        cargoArtifacts = null;
        doCheck = false;
        buildPhaseCargoCommand = "cargo build --offline --target wasm32-wasip3";
        doInstallCargoArtifacts = false;
        installPhaseCommand = ''
          install -D -m 0444 target/wasm32-wasip3/debug/app.wasm $out/component.wasm
        '';
      };
    in
    {
      checks.evaluation = verdict evaluation;
      checks.modules = verdict modules;
      checks.app = app;
    };
}
