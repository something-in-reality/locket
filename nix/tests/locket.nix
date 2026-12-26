# `example/` on two hosts, deployed with `locket`. A third machine is the internet: the public cache and the
# service that sends emails.
#
# `example/` differs in this from what it is in the repository:
#
# - The hosts have the platform of the test, and beside their modules `test`, with the shell of the test's driver.
# - The storage of the log is a directory in place of a bucket.
# - The secrets are encrypted with the key of the test.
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
  # The versions of the configuration. In one after `example`, no host but `host` has another system.
  versions = {
    example.edit = "";
    # `server` has another file, and the app `comments` is not declared.
    changed = {
      host = "server";
      edit = ''
        echo '{ environment.etc.changed.text = ""; }' > modules/changed.nix
        sed -i 's/"mail"/"mail" "changed"/; /apps.comments = {/,/};/d' flake.nix
      '';
    };
    # The kernel of the workstation panics.
    panic = {
      host = "workstation";
      edit = ''
        echo '{ boot.kernelParams = [ "rdinit=/none" ]; }' > modules/panic.nix
        sed -i 's/"desktop"/"desktop" "panic"/' flake.nix
      '';
    };
  };
  repositories = lib.mapAttrs (_: version: repository version.edit) versions;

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
  descriptions = lib.mapAttrs (name: version: {
    inherit (outputs.${name}.legacyPackages.${platform}) apps;
    hosts =
      outputs.example.legacyPackages.${platform}.hosts
      // lib.optionalAttrs (version ? host) {
        ${version.host} = outputs.${name}.legacyPackages.${platform}.hosts.${version.host};
      };
  }) versions;

  # What `nix eval` prints for each version of the configuration, by attribute.
  evaluated = lib.mapAttrs (
    version:
    { hosts, apps }:
    let
      described =
        file: builtins.fromJSON (builtins.unsafeDiscardStringContext file.text) // { outputs = ""; };
      printed = lib.mapAttrs (name: value: pkgs.writeText name (builtins.toJSON value));
    in
    pkgs.linkFarm "evaluated" (
      printed (
        lib.mapAttrs' (name: host: lib.nameValuePair "hosts.${name}" (described host)) hosts
        // {
          inherit (outputs.${version}) locket;
          apps = lib.mapAttrs (_: described) apps;
        }
      )
    )
  ) descriptions;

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

  # The disks, of which that of the workstation has what its user has built before.
  disksFor = versions: {
    server = (image [ ]).image;
    workstation =
      (image (
        lib.concatMap ({ hosts, apps }: lib.attrValues hosts ++ lib.attrValues apps) (
          lib.attrVals versions descriptions
        )
      )).image;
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
    name: used:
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

          repositories = ${builtins.toJSON (lib.getAttrs used repositories)}
          evaluated = ${builtins.toJSON (lib.getAttrs used evaluated)}
          disks = ${builtins.toJSON (disksFor used)}
          root_key = "${rootKey}"
          qemu_img = "${nodes.server.virtualisation.qemu.package}/bin/qemu-img"
          ${builtins.readFile ./locket/common.py}
          ${builtins.readFile ./locket/${name}.py}
        '';
    };
in
lib.mapAttrs' (name: used: lib.nameValuePair "locket-${name}" (test name used)) {
  deploy = [ "example" ];
  change = [
    "example"
    "changed"
  ];
  return = [
    "example"
    "panic"
  ];
}
