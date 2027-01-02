# Evaluates `example/`, also with a mistake, and builds its apps.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;

  # The outputs of `example/` with `module`, whose apps have the components of `inputs`.
  example =
    inputs: module:
    (import ../../example/flake.nix).outputs (
      inputs
      // {
        self.outPath = "${self}/example";
        locket.nixosModules = self.nixosModules;
        locket.lib.mkFlake =
          args: base:
          self.lib.mkFlake args {
            imports = [
              base
              module
            ];
          };
      }
    );
  components = lib.genAttrs [ "alerts" "comments" ] (
    name: (import ../../example/${name}/flake.nix).outputs { locket = self; }
  );

  value =
    outputs: kind: name:
    builtins.fromJSON (
      builtins.unsafeDiscardStringContext (
        builtins.toJSON outputs.legacyPackages.${platform}.${kind}.${name}
      )
    );
  fails = module: kind: name: {
    expr =
      (builtins.tryEval (builtins.deepSeq (value (example components module) kind name) true)).success;
    expected = false;
  };

  # A host does not depend on the inputs of the apps.
  hosts = example { } { };
  apps = example components { };
  mac = example { } { hosts.laptop.platform = "aarch64-darwin"; };
  laptop =
    (mac.darwinConfigurations.laptop.extendModules {
      modules = [
        {
          system.stateVersion = 6;
          services.locket = {
            addresses."photos.example.org" = 2342;
            state = [ "/Users/alice" ];
            secrets = { inherit (secrets) "mail/admin"; };
          };
        }
      ];
    }).config;

  macMirror = example { } {
    hosts.laptop.platform = "aarch64-darwin";
    log.mirrors = [ "laptop" ];
  };

  # The host `server` with another module of its owner, and what is refused of it.
  changed = module: hosts.nixosConfigurations.server.extendModules { modules = [ module ]; };
  failed = config: map (it: it.message) (lib.filter (it: !it.assertion) config.assertions);
  refused = module: failed (changed module).config;
  # The secrets of `server`.
  secrets = {
    "alice/github" = {
      owner = "alice";
      file = "${../../example/users/alice/github.secret}";
    };
    "mail/admin" = {
      owner = "root";
      generated = 1;
    };
    "mail/relay" = {
      owner = "root";
      file = "${../../example/modules/mail/relay.secret}";
    };
  };
  isRefused = secrets: {
    expr =
      (builtins.tryEval (
        builtins.toJSON (changed { services.locket = { inherit secrets; }; }).config.services.locket.secrets
      )).success;
    expected = false;
  };
  # The guest `name` of `server`, beside the hosts of the example.
  runs =
    name:
    ((example { } { hosts.vm.platform = "aarch64-linux"; }).nixosConfigurations.server.extendModules {
      modules = [
        {
          services.locket.guests.${name} = {
            memory = 4;
            disk = 40;
          };
        }
      ];
    }).config;
  # A Mac that runs `server`, with these modules.
  runsOnMac =
    modules:
    (mac.darwinConfigurations.laptop.extendModules {
      modules = modules ++ [
        {
          system.stateVersion = 6;
          services.locket.guests.server = {
            memory = 4;
            disk = 40;
          };
        }
      ];
    }).config;
  isGuest =
    name:
    (builtins.tryEval (lib.isString (runs name).systemd.services."systemd-vmspawn@${name}".preStart))
    .success;
  # Whether `locket deploy` accepts hosts with these modules and these machines of Google Cloud, and the accounts of a
  # directory.
  accepts =
    {
      hosts,
      machines ? [ ],
      directory ? "configuration",
    }:
    (builtins.tryEval (
      lib.isAttrs
        (self.lib.mkFlake
          {
            inputs = {
              self.outPath = "${self}/nix/tests/${directory}";
              locket = self;
            };
          }
          {
            log = {
              hosts = [ "server" ];
              storage = "file:///var/lib/locket/log";
            };
            hosts = lib.mapAttrs (_: modules: { inherit platform modules; }) hosts;
            providers.google-cloud.resources.machines = lib.genAttrs machines (_: { });
          }
        ).legacyPackages.${platform}.providers
    )).success;
  # The ways in which an owner enables `sshd`.
  sshd = [
    true
    (lib.mkDefault true)
    (lib.mkForce true)
  ];

  failures = lib.runTests {
    testServer = {
      expr = value hosts "hosts" "server";
      expected = {
        path = "${hosts.nixosConfigurations.server.config.system.build.toplevel}";
        inherit secrets;
        public = true;
        addresses."mail.example.org".port = 8080;
        records = [
          { name = "mail.example.org"; }
          {
            name = "example.org";
            type = "MX";
            content = "mail.example.org";
            priority = 10;
          }
        ];
        saves = [ "server" ];
        derivation = hosts.nixosConfigurations.server.config.system.build.toplevel.drvPath;
      };
    };
    testWorkstation = {
      expr = { inherit (value hosts "hosts" "workstation") secrets saves; };
      expected = {
        secrets = { inherit (secrets) "alice/github"; };
        saves = [
          "workstation"
          "workstation/mirror"
        ];
      };
    };
    testAddressWithCertificate = {
      expr =
        (changed { services.locket.addresses."mx.example.org".tls = 8443; })
        .config.services.locket.addresses;
      expected = {
        "mail.example.org".port = 8080;
        "mx.example.org".tls = 8443;
      };
    };
    # r[address.public] The first system of a host is not public.
    testPublic = {
      expr = map (config: config.LOCKET_PUBLIC or null) [
        hosts.nixosConfigurations.server.config.systemd.services.locket.environment
        hosts.nixosConfigurations.workstation.config.systemd.services.locket.environment
        (import ../image.nix { inherit self pkgs; }).config.systemd.services.locket.environment
        laptop.launchd.daemons.locket.environment
      ];
      expected = [
        "1"
        null
        null
        null
      ];
    };
    # r[address.published] The image is that of every host, also of one at home.
    testPort = {
      expr =
        map
          (config: [
            (config.systemd.services.locket.environment.LOCKET_PORT or null)
            config.networking.firewall.allowedUDPPorts
          ])
          [
            hosts.nixosConfigurations.server.config
            hosts.nixosConfigurations.workstation.config
            (import ../image.nix { inherit self pkgs; }).config
          ];
      expected = [
        [
          "3341"
          [ 3341 ]
        ]
        [
          null
          [ ]
        ]
        [
          null
          [ ]
        ]
      ];
    };
    testSecrets = {
      expr = hosts.secrets;
      expected = secrets;
    };
    # r[macos.launcher]
    testLauncher = {
      expr = self.packages.aarch64-darwin.launcher.outPath;
      expected = "/nix/store/hnnci4l8zkipqq4a1zsj6lv6xifaaf5a-locket-launcher";
    };
    testFirstSystem = {
      expr = lib.isString self.packages.aarch64-darwin.first-system.drvPath;
      expected = true;
    };
    testSecretWithoutSource = isRefused { "mail/other".owner = "alice"; };
    testSecretWithTwoSources = isRefused { "mail/relay".generated = 1; };
    testGuest = {
      expr = {
        inherit ((runs "vm").services.locket) secrets;
        failed = failed (runs "vm");
      };
      expected = {
        secrets = secrets // {
          "guests/vm" = {
            owner = "root";
            credential = "vm";
          };
        };
        failed = [ ];
      };
    };
    # A host, and one of another platform.
    testGuests = {
      expr = map isGuest [
        "vm"
        "workstation"
      ];
      expected = [
        true
        false
      ];
    };
    testMachines = {
      expr = accepts {
        hosts.server = [ "runs-vm" ];
        hosts.vm = [ ];
        machines = [ "server" ];
      };
      expected = true;
    };
    testGuestWithoutHost = {
      expr = accepts { hosts.server = [ "runs-vm" ]; };
      expected = false;
    };
    testMachineWithoutHost = {
      expr = accepts {
        hosts.server = [ ];
        machines = [ "servr" ];
      };
      expected = false;
    };
    testGuestOfTwoHosts = {
      expr = accepts {
        hosts.server = [ "runs-vm" ];
        hosts.workstation = [ "runs-vm" ];
        hosts.vm = [ ];
      };
      expected = false;
    };
    testGuestAndMachine = {
      expr = accepts {
        hosts.server = [ "runs-vm" ];
        hosts.vm = [ ];
        machines = [ "vm" ];
      };
      expected = false;
    };
    testGuestOfItself = {
      expr = accepts {
        hosts.server = [ ];
        hosts.vm = [ "runs-vm" ];
      };
      expected = false;
    };
    testProvider = {
      expr = (value hosts "providers" "github").resources;
      expected.repositories."alice/notes".description = "Notes";
    };
    # r[provider.token]
    testTokenWithoutDeclaration = {
      expr = accepts {
        hosts.server = [ ];
        directory = "configuration/token";
      };
      expected = false;
    };
    testUnknownVendor = {
      expr =
        (builtins.tryEval (
          builtins.toJSON (example { } { providers.none.resources = { }; }).locket.providers
        )).success;
      expected = false;
    };
    # A crash of the host leaves no disk whose contents were not written.
    testDiskOfGuest = {
      expr =
        lib.hasInfix "sync /var/lib/machines/vm.raw.new\nmv /var/lib/machines/vm.raw.new"
          (runs "vm").systemd.services."systemd-vmspawn@vm".preStart;
      expected = true;
    };
    testGuestOfMac = {
      expr =
        (runsOnMac [ { options.services.hypervisor.guests = lib.mkOption { }; } ])
        .services.hypervisor.guests;
      expected.server = {
        memory = "4GiB";
        disk_size = "40GiB";
      };
    };
    testGuestOfMacWithoutHypervisor = {
      expr = failed (runsOnMac [ ]);
      expected = [
        "a guest needs the app Hypervisor with its option `guests`: import `hypervisor.darwinModules.default`"
      ];
    };
    testHome = {
      expr = lib.mapAttrs (
        _: host: lib.attrNames host.config.hjem.users.alice.files
      ) hosts.nixosConfigurations;
      expected = {
        server = [ ".config/git/config" ];
        workstation = [
          ".config/foot/foot.ini"
          ".config/git/config"
        ];
      };
    };
    testState = {
      expr = lib.mapAttrs (_: host: host.config.services.locket.state) hosts.nixosConfigurations;
      expected = {
        server = [
          "/home/alice/.config/locket"
          "/var/lib/acme"
          "/var/lib/stalwart"
          "/var/lib/hjem"
        ];
        workstation = [
          "/home/alice/.config/locket"
          "/var/lib/hjem"
          "/home/alice/documents"
        ];
      };
    };
    # A module of a user is that of no other.
    testStateOfUser = {
      expr =
        (changed {
          services.locket.users = [ "bob" ];
          users.users.bob.isNormalUser = true;
          imports = [
            { services.locket.state = [ "~/all" ]; }
            {
              _file = "/users/bob/default.nix";
              services.locket.state = [ "~/his" ];
            }
          ];
        }).config.services.locket.state;
      expected = [
        "/home/alice/.config/locket"
        "/home/bob/.config/locket"
        "/home/bob/his"
        "/home/alice/all"
        "/home/bob/all"
        "/var/lib/acme"
        "/var/lib/stalwart"
        "/var/lib/hjem"
      ];
    };
    # Only a machine of Google Cloud reads its credential from the metadata, if it has none.
    testCredential = {
      expr = lib.mapAttrs (
        _: host: host.config.systemd.services.locket-credential.unitConfig.ConditionPathExists or null
      ) hosts.nixosConfigurations;
      expected = {
        server = "!/boot/loader/credentials/locket-host.cred";
        workstation = null;
      };
    };
    testTriggers = {
      expr = hosts.nixosConfigurations.server.config.systemd.services.stalwart.restartTriggers;
      expected = map builtins.toJSON [
        secrets."mail/admin"
        secrets."mail/relay"
      ];
    };
    testApp = {
      expr = value apps "apps" "alerts";
      expected = {
        hosts = [ "server" ];
        component = "${components.alerts.packages.${platform}.default}";
        derivation = components.alerts.packages.${platform}.default.drvPath;
        settings = {
          resend = "https://api.resend.com";
          to = "alice@example.org";
        };
        secrets.resend = "${../../example/apps/alerts/resend.secret}";
      };
    };
    testSwitch = {
      expr = value apps "apps" "switch";
      expected = {
        hosts = [
          "server"
          "workstation"
        ];
        component = "${self.packages.${platform}.switch}";
        derivation = self.packages.${platform}.switch.drvPath;
        settings = { };
        secrets = { };
      };
    };
    testRoot = {
      expr =
        (value (example components { apps.alerts.machine.root = "workstation"; }) "apps" "alerts")
        .settings.machine;
      expected.root = "workstation";
    };
    testNoRoot = fails { apps.alerts.machine.root = "none"; } "apps" "alerts";
    testOtherSwitch = fails { apps.switch.hosts = [ "server" ]; } "apps" "switch";
    testMac = {
      expr = mac.darwinConfigurations.laptop.config.networking.hostName;
      expected = "laptop";
    };
    testMacSystem = {
      expr = lib.isString laptop.system.build.toplevel.drvPath;
      expected = true;
    };
    # r[macos.start] The script is that of nix-darwin.
    testMacStart = {
      expr =
        let
          inherit (laptop.launchd.daemons.activate-system) command serviceConfig;
          words = lib.splitString " " (lib.last serviceConfig.ProgramArguments);
        in
        {
          inherit (serviceConfig) RunAtLoad;
          isScript = lib.last words == toString command && lib.hasSuffix "-activate-system-start" command;
          before = lib.init words;
        };
      expected = {
        RunAtLoad = true;
        isScript = true;
        before = [
          "/bin/wait4path"
          "/nix/store"
          "&&"
          "exec"
          (lib.getExe self.packages.aarch64-darwin.launcher)
        ];
      };
    };
    # The secrets are written after the users exist, and before the daemons start.
    testMacSecrets = {
      expr = lib.unique (
        lib.concatLists (
          lib.filter lib.isList (
            builtins.split "(up users|host secrets|up launchd)" laptop.system.activationScripts.script.text
          )
        )
      );
      expected = [
        "up users"
        "host secrets"
        "up launchd"
      ];
    };
    testServerIsAccepted = {
      expr = refused { };
      expected = [ ];
    };
    testOtherBootLoader = {
      expr = refused { boot.loader.systemd-boot.enable = lib.mkForce false; };
      expected = [ "host `server` does not use systemd-boot: set `boot.loader.systemd-boot.enable`" ];
    };
    testNoEfiPartition = {
      expr = refused {
        boot.loader.efi.efiSysMountPoint = "/esp";
        fileSystems."/esp" = {
          device = "/dev/disk/by-partlabel/esp";
          fsType = "vfat";
        };
      };
      expected = [
        "host `server` has no EFI partition at `/boot`, `/boot/efi` or `/efi`: set `fileSystems` and `boot.loader.efi.efiSysMountPoint`"
      ];
    };
    testXbootldr = {
      expr = refused { boot.loader.systemd-boot.xbootldrMountPoint = "/xbootldr"; };
      expected = [
        "host `server` has a partition for boot entries: remove `boot.loader.systemd-boot.xbootldrMountPoint`"
      ];
    };
    testSshd = {
      expr = map (enable: refused { services.openssh = { inherit enable; }; }) sshd;
      expected = map (_: [
        "host `server` runs `sshd` without a port: set `services.openssh.ports` to `[ 22 ]`, or to `[ ]` if `locket run` is enough"
      ]) sshd;
    };
    testSshdWithPorts = {
      expr =
        lib.concatMap
          (
            ports:
            map (
              enable:
              let
                inherit (changed { services.openssh = { inherit enable ports; }; }) config;
              in
              lib.elem 22 config.networking.firewall.allowedTCPPorts && failed config == [ ]
            ) sshd
          )
          [
            [ 22 ]
            (lib.mkForce [ 22 ])
          ];
      expected = lib.replicate 6 true;
    };
    testEsp = {
      expr =
        lib.last
          (changed { fileSystems."/boot".options = [ "fmask=0022" ]; }).config.fileSystems."/boot".options;
      expected = "dmask=0077";
    };
    testNoInput = fails { apps.blog.hosts = [ "server" ]; } "apps" "blog";
    testMacMirror = {
      expr = lib.hasAttr "mirror" macMirror.darwinConfigurations.laptop.config.launchd.daemons;
      expected = true;
    };
    testNoMirror = fails { log.mirrors = [ "none" ]; } "hosts" "server";
    testNoHost = fails { apps.alerts.hosts = [ "none" ]; } "apps" "alerts";
    testNoModule = fails { hosts.server.modules = [ "none" ]; } "hosts" "server";
  };
in
if failures == [ ] then
  pkgs.linkFarm "configuration" (
    lib.mapAttrs (_: app: app.component) apps.legacyPackages.${platform}.apps
  )
else
  throw (lib.generators.toPretty { } failures)
