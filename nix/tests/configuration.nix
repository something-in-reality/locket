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
      builtins.unsafeDiscardStringContext outputs.legacyPackages.${platform}.${kind}.${name}.text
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

  failures = lib.runTests {
    testServer = {
      expr = value hosts "hosts" "server";
      expected = {
        path = "${hosts.nixosConfigurations.server.config.system.build.toplevel}";
        secrets."mail/relay" = "${../../example/modules/mail/relay.secret}";
        public = true;
        certificates = [ "mail.example.org" ];
        records = [
          {
            name = "mail.example.org";
            ttl = 1;
          }
          {
            name = "example.org";
            type = "MX";
            content = "mail.example.org";
            priority = 10;
            ttl = 1;
          }
        ];
      };
    };
    testWorkstation = {
      expr = (value hosts "hosts" "workstation").secrets;
      expected = { };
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
    testTriggers = {
      expr = hosts.nixosConfigurations.server.config.systemd.services.stalwart.restartTriggers;
      expected = [ "${../../example/modules/mail/relay.secret}" ];
    };
    testApp = {
      expr = value apps "apps" "alerts";
      expected = {
        hosts = [ "server" ];
        component = "${components.alerts.packages.${platform}.default}";
        settings = {
          resend = "https://api.resend.com";
          to = "alice@example.org";
        };
        secrets.resend = "${../../example/apps/alerts/resend.secret}";
      };
    };
    testMac = {
      expr = mac.darwinConfigurations.laptop.config.networking.hostName;
      expected = "laptop";
    };
    testNoInput = fails { apps.blog.hosts = [ "server" ]; } "apps" "blog";
    testNoHost = fails { apps.alerts.hosts = [ "none" ]; } "apps" "alerts";
    testNotPublic = fails { hosts.server.public = lib.mkForce false; } "apps" "comments";
    testSameAddress = fails { apps.alerts.address = "example.org"; } "apps" "comments";
    testNoModule = fails { hosts.server.modules = [ "none" ]; } "hosts" "server";
  };
in
if failures == [ ] then
  pkgs.linkFarm "configuration" apps.legacyPackages.${platform}.apps
else
  throw (lib.generators.toPretty { } failures)
