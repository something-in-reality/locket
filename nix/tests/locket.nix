# `example/` on two hosts, deployed with `locket`. A third machine is the internet: the public cache and the
# service that sends emails.
#
# `example/` differs in this from what it is in the repository:
#
# - The hosts have the platform of the test, and beside their modules `test`, with the shell of the test's driver.
# - The storage of the log is a directory in place of a bucket.
# - The secrets are encrypted with the key of the test.
# - It has no vendors, whose services the test does not have.
#
# In place of an evaluation, `nix` prints what this file has evaluated, as an emulated machine takes minutes for it.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;
  locket = self.packages.${platform}.default;

  # A certificate for each name of the internet, and the authority that has signed them.
  certificates = pkgs.runCommand "certificates" { nativeBuildInputs = [ pkgs.minica ]; } ''
    mkdir $out && cd $out
    minica --domains cache.nixos.org
    minica --domains api.resend.com
  '';

  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  # This repository after `edit` in `example/`, whose hosts have the platform of the test and its module, whose
  # log is in a directory, and whose secrets are encrypted.
  repository =
    edit:
    pkgs.runCommand "repository" { nativeBuildInputs = [ locket ]; } ''
      cp -r --no-preserve=mode ${self} $out
      cd $out/example
      sed -i 's|x86_64-linux|${platform}|; s|gs://example-log|file:///var/lib/locket/log|; s|"base"|"base" "test"|' flake.nix
      sed -i '/google-cloud = {/,/};/d; /cloudflare.zones/d' flake.nix
      mkdir modules/test
      cp ${./locket/test.nix} modules/test/default.nix
      cp ${./machine.nix} modules/test/machine.nix
      cp ${certificates}/minica.pem modules/test/ca.pem
      export XDG_CONFIG_HOME=$TMPDIR
      mkdir $TMPDIR/locket
      echo ${rootKey} > $TMPDIR/locket/root.key
      printf password | locket secret seal modules/mail/relay.secret
      printf token | locket secret seal apps/alerts/resend.secret
      ${edit}
    '';
  repositories = lib.mapAttrs (_: repository) {
    example = "";
    # The kernel of the workstation panics.
    panic = ''
      echo '{ boot.kernelParams = [ "rdinit=/none" ]; }' > modules/panic.nix
      sed -i 's/"desktop"/"desktop" "panic"/' flake.nix
    '';
    withoutComments = "sed -i '/apps.comments = {/,/};/d' flake.nix";
  };

  outputsOf =
    repository:
    let
      flake = directory: (import "${repository}/example/${directory}/flake.nix").outputs;
      app = name: flake name { locket = self; };
    in
    flake "." {
      self.outPath = "${repository}/example";
      locket = self;
      alerts = app "alerts";
      comments = app "comments";
    };
  outputs = lib.mapAttrs (_: outputsOf) repositories;

  # What `nix eval` prints for each version of the configuration, by attribute.
  evaluated = lib.mapAttrs (
    _:
    { locket, legacyPackages, ... }:
    let
      inherit (legacyPackages.${platform}) hosts apps;
      described =
        file: builtins.fromJSON (builtins.unsafeDiscardStringContext file.text) // { outputs = ""; };
      printed = lib.mapAttrs (name: value: pkgs.writeText name (builtins.toJSON value));
    in
    pkgs.linkFarm "evaluated" (
      printed (
        lib.mapAttrs' (name: host: lib.nameValuePair "hosts.${name}" (described host)) hosts
        // {
          inherit locket;
          apps = lib.mapAttrs (_: described) apps;
        }
      )
    )
  ) outputs;

  # What every host starts from, with `paths` in its store.
  image =
    paths:
    (self.inputs.nixpkgs.lib.nixosSystem {
      modules = [
        ../host.nix
        "${repositories.example}/example/modules/test"
        (import ./disk.nix paths)
        {
          nixpkgs.hostPlatform = platform;
          services.locket = {
            package = locket;
            secrets = { };
          };
        }
      ];
    }).config.system.build;

  # What the user's machine has built before.
  built =
    lib.concatMap (
      it:
      lib.concatMap lib.attrValues [
        it.legacyPackages.${platform}.hosts
        it.legacyPackages.${platform}.apps
      ]
    ) (lib.attrValues outputs)
    ++ lib.attrValues repositories
    ++ lib.attrValues evaluated;
  disks = {
    server = (image [ ]).image;
    workstation = (image built).image;
  };

  # The packages of the hosts, without what the configuration generates.
  cached = [
    (image [ ]).toplevel
  ]
  ++ lib.concatMap (
    { config, ... }:
    config.environment.systemPackages
    ++ config.systemd.packages
    ++ config.fonts.packages
    ++ lib.optional config.hardware.graphics.enable config.hardware.graphics.package
  ) (lib.attrValues outputs.example.nixosConfigurations);

  node = memorySize: {
    virtualisation = {
      inherit memorySize;
      cores = 2;
      directBoot.enable = false;
      mountHostNixStore = false;
      useEFIBoot = true;
    };
  };

  test =
    name:
    pkgs.testers.runNixOSTest {
      name = "locket-${name}";
      globalTimeout = 60 * 60;
      nodes = {
        internet = import ./locket/internet.nix {
          inherit certificates;
          paths = cached;
        };
        server = node 1024;
        workstation = node 1024;
      };
      testScript =
        { nodes, ... }:
        ''
          import subprocess

          repositories = ${builtins.toJSON repositories}
          evaluated = ${builtins.toJSON evaluated}
          disks = ${builtins.toJSON disks}
          root_key = "${rootKey}"
          qemu_img = "${nodes.server.virtualisation.qemu.package}/bin/qemu-img"
          ${builtins.readFile ./locket/common.py}
          ${builtins.readFile ./locket/${name}.py}
        '';
    };
in
lib.genAttrs' [ "change" "deploy" "return" ] (name: lib.nameValuePair "locket-${name}" (test name))
