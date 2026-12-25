# The flake's checks, over the fixture locket in checks/fixture/, the two of checks/chain/, and the locket
# with a relay in checks/relay/: `evaluation` and `modules`, rules that span modules or a module and the
# locket's files, each holding once it evaluates; what a host installs, built: `package`, `image` on Linux,
# and `app` and `provider`, the templates, once they load as `lib.app` and `lib.provider` build them; `boots`
# on Linux, what that image's system boots against what is said of it before; and `launcher`, the Mac's
# launcher, which no cargo builds, linted as the workspace is. The gate's steps run cargo's formatting, lints
# and tests; no check repeats them.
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
      relayed = self.lib.outputs { self = ./checks/relay; };

      chain = self.lib.outputs {
        self = ./checks/chain;
        inherit notes paper;
      };

      # The flake of the template of a provider.
      paper = (import ./templates/provider/flake.nix).outputs {
        self = self.templates.provider.path;
        locket = self;
      };

      # The flake of the app `notes`, which also has a module of a host.
      notes =
        self.lib.app { self = self.templates.app.path; } {
          settings.greeting = "hello";
          topics."notes.note.v1" = "30 days";
        }
        // {
          nixosModules.default.systemd.services.notes.script = "true";
        };

      # What the command reads of each locket of the flake `outputs`, and of the one of `fixture`.
      lockets = outputs: lib.mapAttrs (_: locket: locket.value) outputs.legacyPackages.${system}.lockets;
      printed = fixture.legacyPackages.${system}.printed.value;

      # Whether `value` evaluates.
      evaluates = value: (builtins.tryEval (builtins.deepSeq value null)).success;

      cloud = fixture.nixosConfigurations.cloud.config;
      laptop = fixture.darwinConfigurations.laptop.config;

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

      # The flake's `locket` with the format 0, and each host's system, which nix's version decides, as the
      # stand-in `system-<host>` and its derivation.
      normal =
        evaluated:
        evaluated
        // {
          format = 0;
          hosts = lib.mapAttrs (
            name: host:
            host
            // {
              system = {
                path = stored "system-${name}";
                derivation = stored "system-${name}.drv";
              };
              components = lib.mapAttrs (component: _: stored "${component}.json") host.components;
              boots =
                if host.boots == null then
                  null
                else
                  host.boots
                  // {
                    kernel = stored "linux";
                    initrd = stored "initrd";
                  };
            }
          ) evaluated.hosts;
        };

      toplevel =
        host:
        (fixture.nixosConfigurations // fixture.darwinConfigurations).${host}.config.system.build.toplevel;

      # The configuration `name` of the fixture or of the locket with a relay.
      configuration =
        name:
        (fixture.nixosConfigurations // fixture.darwinConfigurations // relayed.nixosConfigurations)
        .${name};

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
      installed = lib.genAttrs [
        "nixos"
        "darwin"
      ] (class: import ./templates/locket/modules/base/${class}.nix);

      evaluation = {
        "the locket template installs each class's first host with its newest release" = {
          holds =
            installed.nixos.system.stateVersion == lib.trivial.release
            && installed.darwin.system.stateVersion == laptop.system.maxStateVersion;
          got = installed;
        };
        "each host is a configuration of its platform's class, by its name" =
          let
            got = map lib.attrNames [
              fixture.nixosConfigurations
              fixture.darwinConfigurations
              relayed.nixosConfigurations
              (chain.nixosConfigurations // chain.darwinConfigurations)
            ];
          in
          {
            holds =
              got == [
                [
                  "cloud"
                  "vm"
                ]
                [ "laptop" ]
                [
                  "other"
                  "proxy"
                ]
                [
                  "home/cloud"
                  "home/laptop"
                  "home/vm"
                  "lab/server"
                ]
              ];
            inherit got;
          };
        "a locket with every word a person writes evaluates" = {
          holds = evaluates (lockets chain).home.locket;
          got = (lockets chain).home.locket;
        };
        "the mistakes that a person makes are refused, each of checks/mistakes/chain/" =
          let
            mistaken = import ./locket.nix {
              inherit self;
              platforms = systems;
              inputs.github = notes;
              directory = "${./checks/mistakes}";
            };
            got = lib.filterAttrs (
              file: _:
              let
                inherit (mistaken "chain/${file}") printed;
              in
              evaluates [
                printed.locket
                printed.hosts
                printed.components
              ]
            ) (builtins.readDir ./checks/mistakes/chain);
          in
          {
            holds = lib.attrNames got == [ "none.nix" ];
            inherit got;
          };
        "a world has what its statements import and export, and any that names no interface is refused" =
          let
            world =
              body: import ./world.nix lib (builtins.toFile "world.wit" "package a:b@1.0.0;\nworld c {${body}}");
            read = world ''
              /* import a:comment/of@1.0.0;
              import a:several/lines@1.0.0; **/
              // import a:comment/line@1.0.0;
              import x:y/z@1.0.0; import own; // import a:comment/after@1.0.0;
              @since(version = 1.0.0)
              export
                x:y/w@1.0.0;
            '';
            refused = [
              "import wasi:x/{a, b};"
              "import x: interface { f: func(); }"
              "import f:func();"
              "export run: async func();"
              "include wasi:http/service@0.3.2 with { handler as other }"
            ];
            got = {
              inherit read;
              taken = lib.filter (body: evaluates (world body)) refused;
            };
          in
          {
            holds =
              got == {
                read = {
                  imports = [
                    "x:y/z@1.0.0"
                    "a:b/own@1.0.0"
                  ];
                  exports = [ "x:y/w@1.0.0" ];
                };
                taken = [ ];
              };
            inherit got;
          };
        "a new locket with a host of each class evaluates, and warns of nothing" =
          let
            directory = "${./templates/locket}";
            file = builtins.toFile "locket.nix" ''
              {
                name = "example";
                users = [ "user" "other-user" ];
                hosts = builtins.mapAttrs (_: platform: { inherit platform; modules = [ "${directory}/modules/base" ]; }) {
                  laptop = "aarch64-darwin";
                  server = "x86_64-linux";
                };
              }
            '';
            new = import ./locket.nix {
              inherit self;
              platforms = systems;
              inputs = { };
              inherit directory;
            } "../${baseNameOf file}";
            got = {
              evaluates = evaluates new.printed.hosts;
              warnings = lib.mapAttrs (_: system: system.config.warnings) new.systems;
              primary = new.systems.laptop.config.system.primaryUser;
            };
          in
          {
            holds =
              got == {
                evaluates = true;
                warnings = {
                  laptop = [ ];
                  server = [ ];
                };
                primary = "user";
              };
            inherit got;
          };
        "a chain's locket has the name of its file, and the tokens of its own accounts on its builder" =
          let
            got = lib.mapAttrs (_: printed: {
              inherit (printed.locket) name;
              secrets = lib.mapAttrs (
                _: host:
                lib.removeAttrs host.secrets [
                  "nixos"
                  "nix-darwin"
                ]
              ) printed.hosts;
            }) (lockets chain);
          in
          {
            holds =
              got == {
                home = {
                  name = "home";
                  secrets = {
                    cloud.notes.token = "modules/notes.secret";
                    laptop = { };
                    vm = {
                      cloudflare.token = "accounts/cloudflare/token.secret";
                      github.token = "accounts/github/token.secret";
                      google-cloud.token = "accounts/google-cloud/token.secret";
                      paper.token = "accounts/paper/token.secret";
                    };
                  };
                };
                lab = {
                  name = "lab";
                  secrets.server.cloudflare.token = "accounts/lab/token.secret";
                };
              };
            inherit got;
          };
        "a directory of several lockets has no `locket`, and none of them an account of another" =
          let
            got = map evaluates [
              printed.locket
              chain.legacyPackages.${system}.printed.value.locket
              (lockets (self.lib.outputs { self = ./checks/twice; }))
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
        "a command of an earlier release finds a format that is no release's" =
          let
            got = [ fixture.locket ] ++ lib.attrValues chain.lockets;
          in
          {
            holds = lib.all (read: read == { format = null; }) got;
            inherit got;
          };
        "an account's options are the resources of its provider" =
          let
            got = (lockets chain).home.locket.accounts;
          in
          {
            holds =
              got == {
                cloudflare."example.org" = {
                  "setting ssl" = "strict";
                  bot-management.fight_mode = false;
                };
                github.acme = {
                  organization.blog = "example.org";
                  members.user = "admin";
                  "repository site" = {
                    archived = false;
                    visibility = "private";
                    description = "The site";
                  };
                };
                google-cloud.acme = { };
                paper.desk."sheet greeting" = "hello";
              };
            inherit got;
          };
        "a provider of a flake input is the component of its name, on the builder's host alone, and says no more than one of locket's own" =
          let
            vm = chain.nixosConfigurations."home/vm".config.locket.components;
            got = (lockets chain).home.components.paper // {
              inherit (vm.paper) memory package settings;
            };
          in
          {
            holds =
              got == {
                hosts = [ "vm" ];
                hostnames = [ ];
                memory = 67108864;
                settings = { };
                inherit ((lockets chain).home.components.github) topics world;
                zones = false;
                input = true;
                package = paper.packages.aarch64-linux.default;
              };
            inherit got;
          };
        "a provider with a topic of its own has those of every provider too" =
          let
            topics =
              zones:
              (self.lib.provider { self = self.templates.provider.path; } {
                account = { };
                topics."paper.note.v1" = "30 days";
                inherit zones;
              }).component.topics;
            got = lib.genAttrs' [ true false ] (
              zones: lib.nameValuePair (lib.boolToString zones) (topics zones)
            );
            both = {
              "locket.resource.v2" = "forever";
              "paper.note.v1" = "30 days";
            };
          in
          {
            holds =
              got == {
                false = both;
                true = both // {
                  "locket.status.v2" = "0s";
                };
              };
            inherit got;
          };
        "the account that says where buckets are made makes the storage" =
          let
            got = (lockets chain).home.locket.storage;
          in
          {
            holds =
              got == {
                address = "gs://home";
                bucket = {
                  provider = "google-cloud";
                  place = "acme";
                  key = "accounts/google-cloud/storage.secret";
                  settings.location = "us-central1";
                };
              };
            inherit got;
          };
        "each host with a backup in a bucket opens the bucket's key, and no host of a folder has one" =
          let
            key = "accounts/google-cloud/storage.secret";
            of = lib.mapAttrs (
              _: printed: {
                hosts = lib.mapAttrs (
                  _: host: (host.secrets.nixos or { } // host.secrets.nix-darwin or { })."storage/key.json" or null
                ) printed.hosts;
                sealed = lib.elem key printed.sealed;
              }
            );
            got = {
              inherit (of (lockets chain)) home;
              folder = of { inherit printed; };
            };
          in
          {
            holds =
              lib.all (host: host == key) (lib.attrValues got.home.hosts)
              && got.home.sealed
              && lib.all (host: host == null) (lib.attrValues got.folder.printed.hosts)
              && !got.folder.printed.sealed;
            inherit got;
          };
        "a machine's provider says its platform" =
          let
            got = lib.mapAttrs (_: host: host.platform) (
              (lockets chain).home.locket.hosts // (lockets chain).lab.locket.hosts
            );
          in
          {
            holds =
              got == {
                cloud = "aarch64-linux";
                laptop = "aarch64-darwin";
                server = "x86_64-linux";
                vm = "aarch64-linux";
              };
            inherit got;
          };
        "a Mac that a host is a guest of has the app Hypervisor, no other has it, and `locketd` finds its program on both" =
          let
            guested = self.lib.outputs { self = ./checks/guest; };
            mac =
              { config, ... }:
              {
                app = config.services.hypervisor.enable;
                component = config.locket.components ? hypervisor;
                found = lib.elem (dirOf config.services.hypervisor.command) (
                  lib.splitString ":" config.launchd.daemons.locket.path
                );
              };
            got = lib.mapAttrs (_: mac) guested.darwinConfigurations // {
              module = guested.nixosConfigurations.vm.config.systemd.sockets ? hypervisor-agent;
            };
          in
          {
            holds =
              got == {
                laptop = {
                  app = true;
                  component = true;
                  found = true;
                };
                other = {
                  app = false;
                  component = true;
                  found = true;
                };
                module = true;
              };
            inherit got;
          };
        "a module of another flake is in the system of the host that lists it" =
          let
            got = lib.mapAttrs (_: { config, ... }: config.systemd.services ? notes) (
              lib.getAttrs [ "home/cloud" "home/vm" ] chain.nixosConfigurations
            );
          in
          {
            holds =
              got == {
                "home/cloud" = false;
                "home/vm" = true;
              };
            inherit got;
          };
        "an app is the component of its name that its flake says, on the hosts and at the hostnames that the file has, and nothing else of a host" =
          let
            cloud = chain.nixosConfigurations."home/cloud";
            component = cloud.config.locket.components.notes;
            got = (lockets chain).home.components.notes // {
              inherit (component) memory package settings;
              inherit (builtins.fromJSON (builtins.unsafeDiscardStringContext component.file.text)) world;
              etc = cloud.config.environment.etc ? "locket/components/notes.json";
              service = cloud.config.systemd.services ? notes;
            };
          in
          {
            holds =
              got == {
                hosts = [ "cloud" ];
                hostnames = [ "notes.example.org" ];
                memory = 67108864;
                settings.greeting = "hello";
                topics."notes.note.v1" = "30 days";
                world = {
                  imports = [ ];
                  exports = [ "wasi:http/handler@0.3.2" ];
                };
                zones = false;
                input = true;
                package = notes.packages.aarch64-linux.default;
                etc = true;
                service = false;
              };
            inherit got;
          };
        "an app's flake says values of its component alone, and those that a host's modules may replace" =
          let
            # The component of the app, whose flake says `component` too, on a host that has `module` too.
            on =
              component: module:
              (
                (import ./locket.nix {
                  inherit self;
                  platforms = systems;
                  inputs.notes = notes // {
                    component = notes.component // component;
                  };
                  directory = "${./checks/chain}";
                } "chain/home.nix").systems.cloud.extendModules
                  { modules = [ module ]; }
              ).config.locket.components.notes;
            says =
              component:
              evaluates (
                builtins.toJSON (
                  removeAttrs (on component { }) [
                    "file"
                    "secrets"
                  ]
                )
              );
            got = {
              replaced =
                (on {
                  settings = {
                    greeting = "hello";
                    name = "world";
                  };
                } { locket.components.notes.settings.greeting = "good day"; }).settings;
              taken = lib.filterAttrs (_: says) {
                itself = { };
                zones.zones = true;
                secrets.secrets.token = ./checks/chain/modules/notes.secret;
                module.imports = [ { hostnames = [ "other.example.org" ]; } ];
                # As the flake has it whose own locket has another version of WASI.
                earlier-world.world = {
                  imports = [ ];
                  exports = [ "wasi:http/handler@0.3.1" ];
                };
                world.world = "/etc/hosts";
                more-of-a-world.world = notes.component.world // {
                  root = [ ];
                };
                forced-world.world = lib.mkForce notes.component.world;
                forced-memory.memory = lib.mkForce "1 GiB";
                forced-settings.settings = lib.mkForce { };
                forced-setting.settings.greeting = lib.mkForce "hello";
                conditional.topics = lib.mkIf true { };
              };
            };
          in
          {
            holds =
              got.replaced == {
                greeting = "good day";
                name = "world";
              }
              &&
                lib.attrNames got.taken == [
                  "earlier-world"
                  "itself"
                ];
            inherit got;
          };
        "the relay is served by the proxy alone" =
          let
            got = lib.mapAttrs (
              _: system: system.config.systemd.services ? iroh-relay
            ) relayed.nixosConfigurations;
          in
          {
            holds =
              got == {
                other = false;
                proxy = true;
              };
            inherit got;
          };
        "the flake's `locket` is the locket's files and each host as fixture/locket.json has them" = {
          holds = normal printed == normal (lib.importJSON ./checks/fixture/locket.json);
          got = normal printed;
        };
        "each host's system in the flake's `locket` is its toplevel's store path and derivation" = {
          holds = lib.all (
            host:
            printed.hosts.${host}.system == {
              path = (toplevel host).outPath;
              derivation = (toplevel host).drvPath;
            }
          ) (lib.attrNames printed.hosts);
          got = lib.mapAttrs (_: host: host.system) printed.hosts;
        };
        "a host's system installs its host file: its locket's name, its own, and its locket's relay" =
          let
            got = lib.filterAttrs (name: file: !installs (configuration name) file) {
              cloud = {
                locket = "fixture";
                host = "cloud";
              };
              laptop = {
                locket = "fixture";
                host = "laptop";
              };
              proxy = {
                locket = "relay";
                host = "proxy";
                relay = "relay.example.org";
              };
            };
          in
          {
            holds = got == { };
            inherit got;
          };
      };

      persisted = cloud.environment.persistence."/persist";
      kept = map (directory: directory.dirPath) (
        persisted.directories ++ persisted.users.user.directories
      );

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

      # The cloud where systemd-boot does not count boots.
      uncounted =
        (fixture.nixosConfigurations.cloud.extendModules {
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
              cloud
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
        "a NixOS host keeps the kernel's state, each service's and `locket.state`, and with users hjem's manifest and ~/.cache" =
          {
            holds = lib.all (path: lib.elem path kept) [
              "/var/lib/locket"
              "/var/cache/locket"
              "/var/lib/mail"
              "/var/lib/private"
              "/var/lib/hjem"
              "/home/user/notes"
              "/home/user/.cache"
            ];
            got = kept;
          };
        "`!` keeps a folder that the backup leaves out, and leaves a part out of one that is kept" =
          let
            system = nixos [
              self.nixosModules.host
              {
                locket = {
                  users = [ "user" ];
                  state = [
                    "~/.mozilla"
                    "!~/.mozilla/firefox/*/storage"
                    "!~/downloads"
                    "/var/lib/mail/box"
                    "/var/lib/mail"
                  ];
                };
                users.users.user.isNormalUser = true;
              }
            ];
            got = system.locket.kept;
          in
          {
            holds =
              lib.all (path: lib.elem path got.mounted) [
                "/home/user/.mozilla"
                "/home/user/downloads"
                "/var/lib/mail"
              ]
              && lib.mutuallyExclusive got.mounted [
                "/home/user/.mozilla/firefox/*/storage"
                "/var/lib/mail/box"
              ]
              && lib.all (path: lib.elem path got.excluded) [
                "/home/user/.mozilla/firefox/*/storage"
                "/home/user/downloads"
              ]
              && lib.mutuallyExclusive got.excluded [
                "/home/user/.mozilla"
                "/var/lib/mail"
              ]
              && lib.all (lib.elem "/var/lib/dhcpcd") [
                got.mounted
                got.excluded
              ];
            inherit got;
          };
        "no backup has the folder of the locket's key, also where a folder above it is kept" =
          let
            of =
              state:
              (nixos [
                self.nixosModules.host
                {
                  locket = {
                    users = [ "user" ];
                    inherit state;
                  };
                  users.users = lib.genAttrs [ "user" "other-user" ] (_: {
                    isNormalUser = true;
                  });
                }
              ]).locket.kept;
            key = home: "${home}/.config/locket";
            # The folders of a key that are in one of those kept and that the backup does not leave out.
            saved =
              kept:
              lib.filter
                (
                  key:
                  lib.any (folder: folder == key || lib.hasPrefix "${folder}/" key) kept.mounted
                  && !lib.elem key kept.excluded
                )
                (
                  map key [
                    "/home/user"
                    "/home/other-user"
                    "/root"
                  ]
                );
            got = map (state: saved (of state)) [
              [ ]
              [ "~/.config" ]
              [ "~other-user/.config" ]
              [ "/home/user" ]
              [ "/home" ]
              [ "/root" ]
              [ "!~/.config" ]
            ];
          in
          {
            holds = lib.all (keys: keys == [ ]) got && lib.elem (key "/home/user") (of [ ]).mounted;
            inherit got;
          };
        "a kept folder on a disk of its own is no folder of /persist" =
          let
            disks = [
              "/mnt/backup"
              "/var/lib/photos"
              "/home/user/films"
              "/srv/library/films"
              "/tmp/shared"
            ];
            system = nixos [
              self.nixosModules.host
              {
                services.locket.enable = true;
                locket = {
                  users = [ "user" ];
                  storage = "file:///mnt/backup/locket";
                  state = [
                    "/var/lib/photos"
                    "/var/lib/photos-of-others"
                    "/srv/library"
                    "~/films"
                    "~/notes"
                  ];
                };
                users.users.user.isNormalUser = true;
                fileSystems = lib.genAttrs disks (disk: {
                  device = "/dev/disk/by-label/${baseNameOf disk}";
                  fsType = "ext4";
                });
              }
            ];
            persisted = system.environment.persistence."/persist";
            under = lib.filter (path: lib.any (disk: lib.hasPrefix disk path) disks);
            got = {
              bound = under (
                map (directory: directory.dirPath) (persisted.directories ++ persisted.users.user.directories)
              );
              inherit (system.locket.kept) apart;
              stay = lib.splitString "\n" (lib.trim system.environment.etc."locket/backup.apart".text);
              refused = map (failed: failed.message) (lib.filter (it: !it.assertion) system.assertions);
            };
          in
          {
            holds =
              got.bound == [ "/var/lib/photos-of-others" ]
              &&
                lib.naturalSort got.apart == [
                  "/home/user/films"
                  "/mnt/backup/locket"
                  "/srv/library/films"
                  "/tmp/shared"
                  "/var/lib/photos"
                ]
              &&
                lib.naturalSort got.stay == [
                  "/home/user/films"
                  "/srv/library/films"
                  "/var/lib/photos"
                ]
              && !lib.any (lib.hasInfix "persistence") got.refused;
            inherit got;
          };
        "a NixOS host's pre-switch check reads each path it keeps" = {
          holds = lib.hasInfix "/home/user/notes" cloud.system.preSwitchChecks.locket-persistence;
          got = cloud.system.preSwitchChecks.locket-persistence;
        };
        "a service restarts for each sealed file that it names, wherever it does, and one that none names is warned of" =
          let
            files = [
              "a"
              "a-b"
              "folder/of/one"
              "env"
              "etc/key"
              "script"
              "trigger"
              "unread"
            ];
            system = nixos [
              self.nixosModules.host
              {
                services.locket.enable = true;
                locket.sealed = lib.genAttrs files (
                  path: "modules/m/root/${if path == "etc/key" then path else "run/secrets/${path}"}.secret"
                );
                systemd.services = lib.mapAttrs (_: service: { script = "true"; } // service) {
                  argument.serviceConfig.ExecStartPre = "/bin/test --key=/run/secrets/a-b,x";
                  credential.serviceConfig.LoadCredential = "folder:/run/secrets/folder/";
                  environment.environment.KEY_FILE = "/etc/key";
                  file.serviceConfig.EnvironmentFile = [ "-/run/secrets/env" ];
                  pattern.serviceConfig.LoadCredential = "key:/run/secrets/%i";
                  runtime.serviceConfig.ReadWritePaths = [ "/run" ];
                  secrets.script = "ls /run/secrets /run/secrets/$name";
                  script.script = ''
                    key=$(cat "/run/secrets/script")
                  '';
                  trigger.restartTriggers = [ "/run/secrets/trigger" ];
                };
              }
            ];
            got = {
              restarts = lib.mapAttrs' (_: path: {
                name = path.pathConfig.Unit;
                value = path.pathConfig.PathChanged;
              }) (lib.filterAttrs (name: _: lib.hasPrefix "locket-restart-" name) system.systemd.paths);
              unread = lib.filter (path: lib.any (lib.hasInfix "`/run/secrets/${path}`") system.warnings) files;
              refused = map (failed: failed.message) (lib.filter (it: !it.assertion) system.assertions);
            };
          in
          {
            holds =
              got.restarts == {
                "locket-restart@argument:1.service" = "/run/secrets/a-b";
                "locket-restart@credential:1.service" = "/run/secrets/folder";
                "locket-restart@environment:1.service" = "/run/secrets/etc/key";
                "locket-restart@file:1.service" = "/run/secrets/env";
                "locket-restart@script:1.service" = "/run/secrets/script";
                "locket-restart@trigger:1.service" = "/run/secrets/trigger";
              }
              &&
                got.unread == [
                  "a"
                  "unread"
                ]
              && !lib.any (lib.hasInfix "/run/secrets") got.refused;
            inherit got;
          };
        "a service restarts when a sealed file or a certificate that its `LoadCredential` names is written, and no other does" =
          let
            restarts = lib.filterAttrs (name: _: lib.hasPrefix "locket-" name) cloud.systemd.paths;
            got = lib.mapAttrs (_: path: [
              path.pathConfig.PathChanged
              path.pathConfig.Unit
            ]) restarts;
          in
          {
            holds =
              got == {
                locket-restart-backup-1 = [
                  "/run/secrets/backup-key"
                  "locket-restart@backup:1.service"
                ];
                locket-restart-mail-1 = [
                  "/run/secrets/resend-key"
                  "locket-restart@mail:1.service"
                ];
                locket-restart-mail-2 = [
                  "/run/secrets/etc/mail/admin-key"
                  "locket-restart@mail:2.service"
                ];
                locket-restart-mail-3 = [
                  "/var/lib/locket/proxy/certificates/mail.example.org/chain.pem"
                  "locket-restart@mail:3.service"
                ];
              };
            inherit got;
          };
        "a port alone is one whose TLS ends at the proxy, without a PROXY header" =
          let
            got = printed.hosts.vm.serve."site.example.org"."8443";
          in
          {
            holds =
              got == {
                port = 3000;
                tls = "terminate";
                proxy = false;
              };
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
                vm = false;
                cloud = true;
                laptop = true;
              };
            inherit got;
          };
        "a file lies where its module has it, and a link to a sealed one, which is in memory" =
          let
            places =
              config:
              let
                files = config.hjem.users.user.files;
              in
              {
                plain = map lib.isStorePath [
                  files.".config/base".source
                  config.environment.etc.base.source
                ];
                sealed = [
                  files.".config/base-key".source
                  files.".config/token".source
                  config.environment.etc.base-key.source
                ];
              };
            got = map places [
              cloud
              laptop
            ];
          in
          {
            holds =
              got == lib.replicate 2 {
                plain = [
                  true
                  true
                ];
                sealed = [
                  "/run/secrets/users/user/.config/base-key"
                  "/run/secrets/users/user/.config/token"
                  "/run/secrets/etc/base-key"
                ];
              };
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

      # What the system of `image` boots is the same as evaluated (boots.nix), from which a diff says that a host
      # restarts, and as built, from which the host does.
      boots =
        let
          config = nixos [
            self.nixosModules.host
            ./modules/image.nix
            { services.locket.enable = true; }
          ];
        in
        pkgs.runCommand "boots"
          {
            nativeBuildInputs = [ pkgs.jq ];
            evaluated = builtins.toJSON (import ./boots.nix { inherit config lib; });
            inherit (config.system.build) toplevel;
          }
          ''
            jq --sort-keys --rawfile fstab $toplevel/etc/fstab \
              '."org.nixos.bootspec.v1" | { kernel, initrd, kernelParams, $fstab }' $toplevel/boot.json > built
            jq --sort-keys <<< "$evaluated" | diff - built
            touch $out
          '';

      # The app template as `lib.app` builds an app, with no Cargo.lock: its first build resolves
      # one among the crates the workspace's Cargo.lock names.
      template = self.lib.app { self = self.templates.app.path; } { };

      # The component of the flake `outputs`, once it loads, as a host's system has it.
      loads = name: outputs: loaded name outputs.packages.${system}.default outputs.component.world;

      # The component `package`, whose world is `world`, once it loads.
      loaded =
        name: package: world:
        pkgs.runCommand name { } ''
          ${lib.getExe' self'.packages.default "locketd"} check ${
            pkgs.writeText "${name}.json" (
              builtins.toJSON {
                memory = 67108864;
                settings = { };
                package = "${package}";
                inherit world;
              }
            )
          }
          touch $out
        '';
    in
    {
      checks = {
        evaluation = verdict evaluation;
        modules = verdict modules;
        package = self'.packages.default;
        inherit launcher;
        app = loads "app" template;
        provider = loads "provider" paper;
        # The provider as its own flake has it, which locks a locket of an earlier version of
        # `locket:controller`.
        provider-before =
          loaded "provider-before" (workspace.before self.templates.provider.path).component
            (
              lib.mapAttrs (
                _:
                map (
                  interface: if lib.hasPrefix "locket:controller/" interface then "${interface}-before" else interface
                )
              ) paper.component.world
            );
        provider-tests = paper.checks.${system}.tests;
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        inherit boots;
        image = fixture.packages.${system}.image;
      };

      packages.deps = pkgs.linkFarm "locket-deps" (
        workspace.deps // { app = template.packages.${system}.default.cargoArtifacts; }
      );
    };
}
