# The flake's checks:
#
# - `gate`: what nix/gate runs. The components and the examples are package.nix's, placed in
#   target/wasm32-wasip3/release as their release build names them, where the tests load them
#   from; then the formatting, clippy with warnings denied, and the workspace's tests.
# - `evaluation`: lib/evaluate.nix over the fixture locket in fixture/, whose module `base` admits
#   TCP port 22 and reads secrets, and whose input `site` provides the component `site`. Each
#   component of the release is its directory of locket's source, holding its `world.wit` and
#   `component.toml`; a host of each platform evaluates to its system's derivation, a NixOS host's
#   firewall admitting its module's port and its components' listening ports, with the secrets its
#   module states; and `site` evaluates to its derivation.
# - `modules`: locket's modules of a NixOS host and a Mac with the user `alice`. Each host's users
#   are its accounts; a NixOS host keeps each path its modules state from the pool, a unit's state
#   directory among them, its own state and the kernel's as cache; a user reads their secrets, each
#   linked below their home each time it is written; a unit that reads a secret starts once it is
#   written and restarts each time it changes; and what the host reads is each name its services
#   read once, and each user's names.
#
# Each holds once it evaluates, and builds nothing but an empty file.
{ self, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      workspace,
      ...
    }:
    let
      inherit (workspace) components;

      # A derivation of x86_64-linux that is never built.
      site = derivation {
        name = "site";
        system = "x86_64-linux";
        builder = "/bin/sh";
      };

      locket = import ./lib/evaluate.nix {
        inherit self;
        inputs = {
          self = ./fixture;
          site = {
            components.site = ./fixture;
            packages.x86_64-linux.site = site;
          };
        };
      };

      release = [
        "nix"
        "nix-cache"
      ];
      directories = locket.components (
        lib.genAttrs release (_: {
          source = null;
        })
      );

      evaluated = locket.derivations {
        hosts = {
          exeter = {
            platform = "x86_64-linux";
            modules = [ "base" ];
            listen = [ 443 ];
          };
          arm = {
            platform = "aarch64-linux";
            modules = [ "base" ];
            listen = [ ];
          };
          mac = {
            platform = "aarch64-darwin";
            modules = [ "base" ];
            listen = [ ];
          };
        };
        components.site = {
          source = "site";
          platform = "x86_64-linux";
        };
      };

      # What a host whose firewall admits the TCP ports `tcp` requires: of a NixOS host of the
      # fixture's module `base`, also the secrets it reads.
      requires = tcp: {
        names = [ ];
        records = [ ];
        buckets = { };
        inherit tcp;
        udp = [ ];
        secrets = {
          services = [ ];
          users = { };
        };
      };
      based =
        tcp:
        requires tcp
        // {
          secrets = {
            services = [ "resend-key" ];
            users.alice = [ "token" ];
          };
        };

      # Whether `path` is the derivation of a system named by `pattern`.
      system = pattern: path: builtins.match "/nix/store/[0-9a-z]{32}-${pattern}\\.drv" path != null;

      # locket's modules of each class, with the user `alice`; on NixOS, what she keeps, a secret
      # she reads, and a unit with a state directory.
      nixos =
        (self.inputs.nixpkgs.lib.nixosSystem {
          modules = [
            self.nixosModules.default
            {
              nixpkgs.hostPlatform = "x86_64-linux";
              system.stateVersion = lib.trivial.release;
              locket.users = [ "alice" ];
              locket.persistence.users.alice = {
                directories = [
                  "notes"
                  "notes/drafts"
                ];
                cache = [ "notes/drafts" ];
              };
              locket.secrets.token.path = ".config/token";
              systemd.services.site = {
                serviceConfig.StateDirectory = "site";
                secrets = {
                  token = true;
                  dkim = true;
                };
              };
              systemd.services.mail.secrets.dkim = true;
            }
          ];
        }).config;
      darwin =
        (self.inputs.nix-darwin.lib.darwinSystem {
          modules = [
            self.darwinModules.default
            {
              nixpkgs.hostPlatform = "aarch64-darwin";
              system.stateVersion = 6;
              locket.users = [ "alice" ];
            }
          ];
        }).config;
      copy = nixos.systemd.services.locket-secret-alice-token;
      reader = nixos.systemd.services.site;
      restart = nixos.systemd.paths.locket-secrets-site.pathConfig;

      # The check that holds where each of `holds` does, and otherwise names each that does not.
      verdict =
        holds:
        let
          failed = lib.filter (check: !check.held) holds;
        in
        if failed == [ ] then
          pkgs.emptyFile
        else
          throw (
            lib.concatMapStringsSep "\n" (check: "not held: ${check.rule}: ${builtins.toJSON check.got}") failed
          );

      modules = [
        {
          rule = "a host's users are its accounts, a Mac's with their homes below /Users";
          held = nixos.users.users.alice.isNormalUser && darwin.users.users.alice.home == "/Users/alice";
          got = {
            nixos = nixos.users.users.alice.isNormalUser;
            darwin = darwin.users.users.alice.home;
          };
        }
        {
          rule = "a NixOS host keeps each path stated, a unit's state directory among them, once";
          held =
            lib.all (path: lib.elem path nixos.locket.persistence.kept) [
              "/var/lib/site"
              "/var/lib/locket"
              "/var/log"
              "/home/alice/notes"
            ]
            && !lib.elem "/home/alice/notes/drafts" nixos.locket.persistence.kept;
          got = nixos.locket.persistence.kept;
        }
        {
          rule = "the host's own state and the kernel's are cache";
          held = lib.all (path: lib.elem path nixos.locket.persistence.cache) [
            "/var/lib/nixos"
            "/var/lib/systemd"
            "/var/log"
            "/var/lib/locket"
          ];
          got = nixos.locket.persistence.cache;
        }
        {
          rule = "a user reads each file of their directory of secrets, and their secret is linked below their home each time it is written";
          held =
            nixos.systemd.tmpfiles.settings.locket-secrets."/run/secrets/alice"."a+".argument
            == "u:alice:rx,d:u:alice:r"
            && copy.unitConfig.ConditionPathExists == "/run/secrets/alice/token"
            && nixos.systemd.paths.locket-secret-alice-token.pathConfig.PathChanged == "/run/secrets/alice/token"
            && lib.hasInfix "ln -sfn /run/secrets/alice/token /home/alice/.config/token" copy.script;
          got = {
            inherit (copy) script;
            tmpfiles = nixos.systemd.tmpfiles.settings.locket-secrets;
          };
        }
        {
          rule = "a unit that reads a secret loads it as a credential, starts once it is written and restarts each time it changes";
          held =
            reader.serviceConfig.LoadCredential == [
              "dkim:/run/secrets/dkim"
              "token:/run/secrets/token"
            ]
            && reader.unitConfig.ConditionPathExists == [
              "/run/secrets/dkim"
              "/run/secrets/token"
            ]
            && restart.PathChanged == [
              "/run/secrets/dkim"
              "/run/secrets/token"
            ]
            && restart.Unit == "locket-restart@site.service"
            &&
              lib.hasSuffix "systemctl restart %i.service"
                nixos.systemd.services."locket-restart@".serviceConfig.ExecStart;
          got = {
            inherit (reader) serviceConfig unitConfig;
            inherit restart;
          };
        }
        {
          rule = "what the host reads is each name its services read once, and the names each user reads";
          held = nixos.locket.opened == {
            services = [
              "dkim"
              "token"
            ];
            users.alice = [ "token" ];
          };
          got = nixos.locket.opened;
        }
      ];

      holds = [
        {
          rule = "each component of the release is its directory of locket's source";
          held =
            directories == lib.genAttrs release (name: "${self}/components/${name}")
            && lib.all (
              directory:
              builtins.pathExists "${directory}/world.wit" && builtins.pathExists "${directory}/component.toml"
            ) (lib.attrValues directories);
          got = directories;
        }
        {
          rule = "a NixOS host's system admits its module's port and its components' listening ports, and states the records it publishes and the secrets it reads";
          held =
            system "nixos-system-exeter-.+" evaluated.hosts.exeter.system
            &&
              evaluated.hosts.exeter.requirements == based [
                22
                443
              ];
          got = evaluated.hosts.exeter;
        }
        {
          rule = "a host of each platform evaluates to its system";
          held =
            system "nixos-system-arm-.+" evaluated.hosts.arm.system
            && evaluated.hosts.arm.requirements == based [ 22 ]
            && system "darwin-system-.+" evaluated.hosts.mac.system
            && evaluated.hosts.mac.requirements == requires [ ];
          got = {
            inherit (evaluated.hosts) arm mac;
          };
        }
        {
          rule = "a component an input provides evaluates to its derivation";
          held = evaluated.components == { site = site.drvPath; };
          got = evaluated.components;
        }
      ];
    in
    {
      checks.gate = workspace.craneLib.mkCargoDerivation (
        workspace.native
        // {
          pname = "locket-gate";
          cargoArtifacts = workspace.nativeDeps;
          nativeBuildInputs = [ pkgs.cargo-nextest ];
          env = workspace.nativeEnv // {
            LOCKET_COMPONENTS = "${components}";
            LOCKET_IMAGES = "${pkgs.emptyDirectory}";
          };
          buildPhaseCargoCommand = ''
            mkdir -p target/wasm32-wasip3/release
            ${lib.concatMapStrings (name: ''
              install -m 0444 ${components}/${name}/component.wasm ${workspace.built name}
            '') workspace.componentNames}
            find ${workspace.examples} -name '*.wasm' -exec install -m 0444 -t target/wasm32-wasip3/release {} +
            cargo fmt --check
            cargo clippy --workspace --all-targets --locked -- --deny warnings
            cargo nextest run --workspace --locked --no-fail-fast
          '';
          doInstallCargoArtifacts = false;
        }
      );

      checks.evaluation = verdict holds;
      checks.modules = verdict modules;
    };
}
