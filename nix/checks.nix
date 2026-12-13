# The flake's checks, over the fixture locket in checks/fixture/ and the fixture chain in
# checks/chain/. Two are rules that cross two modules, or a module and the locket's files, each
# holding once it evaluates and building nothing but an empty file:
#
# - `evaluation`: each host is a configuration of its platform's class, by its name, or by its
#   locket and its name where a chain states the name twice; the flake's `locket` is each locket's
#   file as nix reads it and each host as it evaluates, as fixture/locket.json states them, with
#   each host's system its toplevel's store path and derivation; a host's system installs its
#   host file; a machine's key that its vendor does not declare is refused at evaluation.
# - `modules`: a NixOS host keeps the kernel's state and cache directories and hjem's manifest,
#   and its pre-switch check reads what the host keeps; a sealed file restarts each unit its
#   `restartUnits` lists each time it is written, on NixOS and on a Mac, and no other; a
#   hostname's port that is no port's number is refused; hjem is a host's only where it has a
#   user, and places no sealed file.
#
# The others are what a host installs, built:
#
# - `package`: the package.
# - `image`, on Linux: the fixture's base image of this platform, as lib.outputs states it.
# - `app`: the app `locket new app` writes, built by `lib.app`, its crate `locket` this tree's and
#   its Cargo.lock as its first build writes it, of the crates the tree's Cargo.lock names.
{ self, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      self',
      system,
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
        "a machine's key that its vendor does not declare is refused at evaluation" =
          let
            got = builtins.tryEval (
              builtins.deepSeq (import ./machine.nix { inherit lib; } "locket.toml" "guest" {
                hypervisor = {
                  host = "mac";
                  memory = "4GiB";
                  disk = "20GiB";
                  home = true;
                };
              }) null
            );
          in
          {
            held = !got.success;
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
      };

      kept = map (directory: directory.dirPath) exeter.environment.persistence."/persist".directories;
      restart = exeter.systemd.paths.locket-secret-resend-key.pathConfig;
      restarts = exeter.systemd.services.locket-secret-resend-key.serviceConfig.ExecStart;
      kickstart = mac.environment.launchDaemons."org.nixos.locket-secret-sync-key.plist".text;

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
        "a sealed file restarts each unit its `restartUnits` lists each time it is written" = {
          held =
            restart.PathChanged == "/run/secrets/resend-key"
            && lib.hasSuffix "/bin/systemctl restart mail.service" restarts;
          got = { inherit restart restarts; };
        };
        "a sealed file whose `restartUnits` lists nothing restarts nothing" =
          let
            got = {
              paths = lib.attrNames (
                lib.filterAttrs (name: _: lib.hasPrefix "locket-secret-" name) exeter.systemd.paths
              );
              conditions = exeter.systemd.services.backup.unitConfig;
            };
          in
          {
            held = got.paths == [ "locket-secret-resend-key" ] && got.conditions == { };
            inherit got;
          };
        "a Mac's daemon that a sealed file's `restartUnits` lists is restarted each time it is written" = {
          held =
            lib.hasInfix "<string>/bin/launchctl kickstart -k system/org.nixos.sync</string>" kickstart
            && lib.hasInfix "<string>/run/secrets/sync-key</string>" kickstart;
          got = kickstart;
        };
        "a port a hostname is served on that is no port's number is refused by its type" =
          let
            got = builtins.tryEval (
              (fixture.nixosConfigurations.exeter.extendModules {
                modules = [ { locket.hostnames."site.example.org".ports.https = 3000; } ];
              }).config.locket.hostnames."site.example.org".ports
            );
          in
          {
            held = !got.success;
            inherit got;
          };
        "hjem is a host's only where it has a user" =
          let
            got = lib.mapAttrs (_: configuration: configuration.config ? hjem) (
              fixture.nixosConfigurations // fixture.darwinConfigurations
            );
          in
          {
            held =
              got == {
                arm = false;
                exeter = true;
                mac = true;
              };
            inherit got;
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
      inherit ((lib.importTOML ../Cargo.toml).workspace.package) repository;

      # The app `app` as `locket new app` writes it, with the workspace's sources in `locket/`, its
      # dependency on the crate `locket` of locket's repository that crate of them, and the
      # Cargo.lock its first build writes, resolved offline among the crates the workspace's
      # Cargo.lock names.
      written = pkgs.runCommand "app-source" { nativeBuildInputs = [ workspace.toolchain ]; } ''
        ${lib.getExe self'.packages.default} new app app
        cp -rL --no-preserve=mode ${workspace.src} app/locket
        substituteInPlace app/Cargo.toml \
          --replace-fail 'git = "${repository}"' 'path = "locket/crates/locket"'
        CARGO_HOME=$TMPDIR/cargo cargo generate-lockfile --offline \
          --manifest-path app/Cargo.toml --config ${workspace.vendor}/config.toml
        mv app $out
      '';
    in
    {
      checks = {
        evaluation = verdict evaluation;
        modules = verdict modules;
        package = self'.packages.default;
        app = (self.lib.app { self = written; }).packages.${system}.default;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        image = fixture.packages.${system}.image;
      };
    };
}
