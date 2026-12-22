# The flake's checks, over the fixture locket in checks/fixture/ and the fixture chain in
# checks/chain/: `evaluation` and `modules`, rules that span modules or a module and the locket's
# files, each holding once it evaluates; what a host installs, built: `package`, `image` on
# Linux, and `app`, the app template built by `lib.app`; and `launcher`, the Mac's launcher,
# which no cargo builds, linted as the workspace is. The gate's steps run cargo's formatting,
# lints and tests; no check repeats them.
#
# `packages.deps` is what the checks reuse from one commit to the next, which the gate's step
# `flake` pins: the workspace's dependency builds (package.nix) and the app template's.
{ self, config, ... }:
let
  inherit (config) systems;
in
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

      # The locket's file `file` evaluated with the options, named `name`, or its failure.
      configured =
        file:
        builtins.tryEval (
          builtins.deepSeq
            (lib.evalModules {
              specialArgs.platforms = systems;
              modules = [
                ./options
                { name = "name"; }
                file
              ];
            }).config
            null
        );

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
                hostnames = lib.mapAttrs (_: lib.sort (a: b: a.value < b.value)) host.hostnames;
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

      # The check that holds where each of `checks` holds, and otherwise names each that does not.
      verdict =
        checks:
        let
          failed = lib.filterAttrs (_: check: !check.holds) checks;
        in
        if failed == { } then
          pkgs.emptyFile
        else
          throw (
            lib.concatStringsSep "\n" (
              lib.mapAttrsToList (rule: check: "does not hold: ${rule}: ${builtins.toJSON check.got}") failed
            )
          );

      # The state versions the locket template installs each class's first host with.
      installed = import ./templates/locket/modules/base/state-version;

      evaluation = {
        "the locket template installs each class's first host with its newest release" = {
          holds =
            installed.nixos.system.stateVersion == lib.trivial.release
            && installed.darwin.system.stateVersion == mac.system.maxStateVersion;
          got = installed;
        };
        "each host is a configuration of its platform's class, by its name" =
          let
            got = map lib.attrNames [
              fixture.nixosConfigurations
              fixture.darwinConfigurations
              chain.nixosConfigurations
            ];
          in
          {
            holds =
              got == [
                [
                  "arm"
                  "exeter"
                ]
                [ "mac" ]
                [
                  "leeds"
                  "york"
                ]
              ];
            inherit got;
          };
        "the contract's locket evaluates, and a key or a name that its options refuse does not" =
          let
            evaluates =
              file:
              (builtins.tryEval (
                builtins.deepSeq
                  (lib.evalModules {
                    modules = [
                      ../contract/options.nix
                      file
                    ];
                  }).config
                  null
              )).success;
            got = map evaluates [
              ../contract/locket.nix
              {
                name = "home";
                components.notes.grants.unsafe = true;
              }
              {
                name = "home";
                components.notes.connect."database/write" = [ "notes*.v1" ];
              }
            ];
          in
          {
            holds =
              got == [
                true
                false
                false
              ];
            inherit got;
          };
        "a key that no option declares is refused, in a vendor's options, an account's and a guest's too" =
          let
            got = map (file: (configured file).success) [
              { colour = "blue"; }
              { accounts.github.acme.repository.colour = "blue"; }
              { accounts.github.acme.repositories.site.colour = "blue"; }
              { accounts.cloudflare."example.org".bot-management.colour = "blue"; }
              {
                hosts.cloud = {
                  platform = "aarch64-linux";
                  machine.google-cloud = {
                    account = "acme";
                    zone = "australia-southeast1-b";
                    machine-type = "c4a-standard-1";
                    colour = "blue";
                  };
                };
              }
              {
                hosts.guest = {
                  platform = "aarch64-linux";
                  guest = {
                    host = "mac";
                    memory = "4GiB";
                    disk = "20GiB";
                    home = true;
                  };
                };
              }
            ];
          in
          {
            holds = got == lib.replicate 6 false;
            inherit got;
          };
        "an app is connected for names, or for those of a component it names, each a name or a prefix then `*`" =
          let
            connected =
              connect:
              (configured {
                apps.site = {
                  hosts = [ "exeter" ];
                  inherit connect;
                };
              }).success;
            got = map connected [
              { "database/write" = [ "notes.*" ]; }
              { "database/read".recorded = [ "notes.v1" ]; }
              { "kernel/host" = [ "*" ]; }
              { "database/write" = [ "notes*.v1" ]; }
              { "database/write" = [ "" ]; }
              { "database/write" = "notes.v1"; }
            ];
          in
          {
            holds =
              got == [
                true
                true
                true
                false
                false
                false
              ];
            inherit got;
          };
        "a Mac's guest is its `services.hypervisor.guests`: memory, disk, image and credential, which the flake's `locket` names below the secrets directory" =
          let
            guested = self.lib.outputs { self = ./checks/guest; };
            guest = guested.darwinConfigurations.mac.config.services.hypervisor.guests.vm;
            got = {
              inherit (guest) memory disk credentials;
              image = builtins.unsafeDiscardStringContext guest.image;
              module = guested.nixosConfigurations.vm.options ? hypervisor;
              named = guested.locket.hosts.guest.mac.credentials;
            };
            image = guested.packages.aarch64-linux.image;
          in
          {
            holds =
              got == {
                memory = "4GiB";
                disk = "20GiB";
                credentials.locket = "/run/secrets/vm.cred";
                image = builtins.unsafeDiscardStringContext "${image}/base-aarch64-linux.raw.zst";
                module = true;
                named.vm = "vm.cred";
              };
            inherit got;
          };
        "a host's name that two lockets of the directory declare is refused, of any class, in every output" =
          let
            twice = self.lib.outputs { self = ./checks/twice; };
            got = map (output: (builtins.tryEval (builtins.seq output null)).success) [
              twice.nixosConfigurations.exeter
              twice.locket
            ];
          in
          {
            holds =
              got == [
                false
                false
              ];
            inherit got;
          };
        "the relay is served by the locket's first edge that runs NixOS, by name" =
          let
            relayed = self.lib.outputs { self = ./checks/relay; };
            got = lib.mapAttrs (
              _: system: system.config.systemd.services ? iroh-relay
            ) relayed.nixosConfigurations;
          in
          {
            holds =
              got == {
                acomb = true;
                york = false;
              };
            inherit got;
          };
        "the flake's `locket` is each locket's file and each host as fixture/locket.json has them" = {
          holds = normal fixture.locket == normal (lib.importJSON ./checks/fixture/locket.json);
          got = normal fixture.locket;
        };
        "each host's system in the flake's `locket` is its toplevel's store path and derivation" = {
          holds = lib.all (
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
              york = {
                locket = "one";
                host = "york";
                relay = "relay.example.org";
              };
            };
          in
          {
            holds = got == { };
            inherit got;
          };
      };

      kept = map (directory: directory.dirPath) exeter.environment.persistence."/persist".directories;
      restart = exeter.systemd.paths.locket-secret-resend-key.pathConfig;
      restarts = exeter.systemd.services.locket-secret-resend-key.serviceConfig.ExecStart;
      renewal = exeter.systemd.paths."locket-certificate-mail.example.org".pathConfig;
      renews = exeter.systemd.services."locket-certificate-mail.example.org".serviceConfig.ExecStart;
      kickstart = mac.environment.launchDaemons."org.nixos.locket-secret-sync-key.plist".text;

      # The configuration of a NixOS system of `modules` on the checks' platform.
      nixos =
        modules:
        (self.inputs.nixpkgs.lib.nixosSystem {
          modules = modules ++ [
            {
              nixpkgs.hostPlatform = system;
              system.stateVersion = lib.trivial.release;
            }
          ];
        }).config;

      # The kernel's module alone, enabled, on a root of the system's own.
      alone = nixos [
        self.nixosModules.locket
        {
          services.locket.enable = true;
          fileSystems."/" = {
            device = "/dev/vda";
            fsType = "ext4";
          };
        }
      ];

      # The profile alone.
      profile = nixos [ self.nixosModules.host ];

      # exeter where systemd-boot does not count boots.
      uncounted =
        (fixture.nixosConfigurations.exeter.extendModules {
          modules = [ { boot.loader.systemd-boot.bootCounting.enable = lib.mkForce false; } ];
        }).config;

      # A Mac of the kernel's module alone.
      bare =
        (self.inputs.nix-darwin.lib.darwinSystem {
          modules = [
            self.darwinModules.locket
            { nixpkgs.hostPlatform = "aarch64-darwin"; }
          ];
        }).config;

      # The names in `attrs` that contain `locket`.
      named = attrs: lib.filter (lib.hasInfix "locket") (lib.attrNames attrs);

      modules = {
        "the service module alone imposes no disk" =
          let
            got = {
              kernel = alone.systemd.services ? locket;
              fileSystems = lib.attrNames alone.fileSystems;
              persistence = alone.environment ? persistence;
              systemd-boot = alone.boot.loader.systemd-boot.enable;
            };
          in
          {
            holds =
              got == {
                kernel = true;
                fileSystems = [ "/" ];
                persistence = false;
                systemd-boot = false;
              };
            inherit got;
          };
        "the profile alone runs no kernel" =
          let
            got = {
              units = named profile.systemd.services;
              udp = profile.networking.firewall.allowedUDPPorts;
              etc = named profile.environment.etc;
              kept = lib.filter (lib.hasInfix "locket") (
                map (directory: directory.dirPath) profile.environment.persistence."/persist".directories
              );
            };
          in
          {
            holds =
              got == {
                units = [ ];
                udp = [ ];
                etc = [ ];
                kept = [ ];
              };
            inherit got;
          };
        "a host without boot counting has no boot check" =
          let
            got = map (config: config.systemd.services ? locket-boot-check) [
              exeter
              uncounted
            ];
          in
          {
            holds =
              got == [
                true
                false
              ];
            inherit got;
          };
        "a Mac without `services.locket.enable` runs no daemon" =
          let
            got = {
              daemons = named bare.launchd.daemons;
              launchDaemons = named bare.environment.launchDaemons;
            };
          in
          {
            holds =
              got == {
                daemons = [ ];
                launchDaemons = [ ];
              };
            inherit got;
          };
        "a NixOS host keeps the kernel's state and cache directories and, with users, hjem's manifest" = {
          holds = lib.all (path: lib.elem path kept) [
            "/var/lib/locket"
            "/var/cache/locket"
            "/var/lib/hjem"
          ];
          got = kept;
        };
        "a NixOS host's pre-switch check reads each path it keeps" = {
          holds = lib.hasInfix "/home/alice/notes" exeter.system.preSwitchChecks.locket-persistence;
          got = exeter.system.preSwitchChecks.locket-persistence;
        };
        "a sealed file restarts each unit its `restartUnits` lists each time it is written" = {
          holds =
            restart.PathChanged == "/run/secrets/resend-key"
            && lib.hasSuffix "/bin/systemctl restart mail.service" restarts;
          got = { inherit restart restarts; };
        };
        "a certificate restarts each unit its `certificate.restartUnits` lists each time its chain is written" =
          {
            holds =
              renewal.PathChanged == "/var/lib/locket/edge/certificates/mail.example.org/chain.pem"
              && lib.hasSuffix "/bin/systemctl restart mail.service" renews;
            got = { inherit renewal renews; };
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
            holds = got.paths == [ "locket-secret-resend-key" ] && got.conditions == { };
            inherit got;
          };
        "a secret's name is sealed or derived on a host, not both" =
          let
            got = map (assertion: assertion.message) (
              lib.filter (assertion: !assertion.assertion)
                (fixture.nixosConfigurations.exeter.extendModules {
                  modules = [ { locket.derivedSecrets.resend-key = { }; } ];
                }).config.assertions
            );
          in
          {
            holds = got == [ "secret `resend-key` is in both `locket.secrets` and `locket.derivedSecrets`" ];
            inherit got;
          };
        "a Mac's daemon that a sealed file's `restartUnits` lists is restarted each time it is written" = {
          holds =
            lib.hasInfix "<string>/bin/launchctl kickstart -k system/org.nixos.sync</string>" kickstart
            && lib.hasInfix "<string>/run/secrets/sync-key</string>" kickstart;
          got = kickstart;
        };
        "a port a hostname is served on that is no port's number is refused by its type" =
          let
            got = builtins.tryEval (
              (fixture.nixosConfigurations.exeter.extendModules {
                modules = [
                  {
                    locket.serve."site.example.org".tcp.https = {
                      port = 3000;
                      tls = "terminate";
                    };
                  }
                ];
              }).config.locket.serve."site.example.org".tcp
            );
          in
          {
            holds = !got.success;
            inherit got;
          };
        "hjem is a host's only where it has a user" =
          let
            got = lib.mapAttrs (_: configuration: configuration.config ? hjem) (
              fixture.nixosConfigurations // fixture.darwinConfigurations
            );
          in
          {
            holds =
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
            holds = got == [ ];
            inherit got;
          };
      };
      # The workspace's lints, as rustc's flags in the order of their priorities.
      lints =
        let
          declared = (lib.importTOML ../Cargo.toml).workspace.lints;
          flags =
            tool: prefix:
            lib.mapAttrsToList (name: lint: {
              priority = lint.priority or 0;
              flag = "--${lint.level or lint}=${prefix}${name}";
            }) declared.${tool};
        in
        map (lint: lint.flag) (
          lib.sortOn (lint: lint.priority) (flags "rust" "" ++ flags "clippy" "clippy::")
        );

      # The launcher, a single file that `launcher-nixpkgs`'s rustc builds: clippy with the
      # workspace's lints, warnings denied, as the gate runs it on the workspace. Its one
      # `#[allow]` stays as written, since a macOS permission names the file's bytes (package.nix).
      launcher = pkgs.runCommand "launcher-clippy" { nativeBuildInputs = [ workspace.toolchain ]; } ''
        clippy-driver --edition 2024 --crate-type bin --emit metadata -o "$TMPDIR/launcher" \
          ${lib.escapeShellArgs lints} --deny=warnings \
          --allow=clippy::allow_attributes{,_without_reason} ${../bin/launcher/main.rs}
        touch $out
      '';

      # The app template as `lib.app` builds an app, with no Cargo.lock: its first build resolves
      # one among the crates the workspace's Cargo.lock names.
      app = (self.lib.app { self = self.templates.app.path; }).packages.${system}.default;
    in
    {
      checks = {
        evaluation = verdict evaluation;
        modules = verdict modules;
        package = self'.packages.default;
        inherit app launcher;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        image = fixture.packages.${system}.image;
      };

      packages.deps = pkgs.linkFarm "locket-deps" (workspace.deps // { app = app.cargoArtifacts; });
    };
}
