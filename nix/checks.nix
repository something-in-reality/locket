# The flake's checks:
#
# - `gate`: what nix/gate runs. The components and the examples are package.nix's, placed in
#   target/wasm32-wasip3/release as their release build names them, where the tests load them
#   from; then the formatting, clippy with warnings denied, and the workspace's tests.
# - `evaluation`: lib/evaluate.nix over the fixture locket in fixture/, whose module `base` admits
#   TCP port 22, and whose input `site` provides the component `site`. Each component of the
#   release is its directory of locket's source, holding its `world.wit` and `component.toml`; a
#   host of each platform evaluates to its system's derivation, a NixOS host's firewall admitting
#   its module's port and its components' listening ports; and `site` evaluates to its derivation.
#   It holds once it evaluates, and builds nothing but an empty file.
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

      # What a host whose firewall admits the TCP ports `tcp` requires of the accounts.
      requires = tcp: {
        names = [ ];
        records = [ ];
        buckets = { };
        inherit tcp;
        udp = [ ];
      };

      # Whether `path` is the derivation of a system named by `pattern`.
      system = pattern: path: builtins.match "/nix/store/[0-9a-z]{32}-${pattern}\\.drv" path != null;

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
          rule = "a NixOS host's system admits its module's port and its components' listening ports";
          held =
            system "nixos-system-exeter-.+" evaluated.hosts.exeter.system
            &&
              evaluated.hosts.exeter.requirements == requires [
                22
                443
              ];
          got = evaluated.hosts.exeter;
        }
        {
          rule = "a host of each platform evaluates to its system";
          held =
            system "nixos-system-arm-.+" evaluated.hosts.arm.system
            && evaluated.hosts.arm.requirements == requires [ 22 ]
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
      failed = lib.filter (check: !check.held) holds;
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

      checks.evaluation =
        if failed == [ ] then
          pkgs.emptyFile
        else
          throw (
            lib.concatMapStringsSep "\n" (check: "not held: ${check.rule}: ${builtins.toJSON check.got}") failed
          );
    };
}
