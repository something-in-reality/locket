# `example/` on two hosts, deployed with `locket`. A third machine is the internet: the public cache, the service
# that sends emails, and the API of Cloudflare.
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
    minica --domains api.cloudflare.com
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
      sed -i '/google-cloud = {/,/};/d' flake.nix
      mkdir modules/test
      cp ${./locket/test.nix} modules/test/default.nix
      cp ${./machine.nix} modules/test/machine.nix
      cp ${certificates}/minica.pem modules/test/ca.pem
      export XDG_CONFIG_HOME=$TMPDIR
      mkdir $TMPDIR/locket
      echo ${rootKey} > $TMPDIR/locket/root.key
      printf password | locket secret seal modules/mail/relay.secret
      printf token | locket secret seal apps/alerts/resend.secret
      printf token | locket secret seal users/alice/github.secret
      ${edit}
    '';
  # The versions of the configuration. A version after `example` changes `hosts` by a module for each, and by `edit`.
  versions = {
    example = { };
    # `server` has another file, `workstation` misses a disk, and the app `comments` is not declared. `alice` has no
    # secret, which was the only one of `workstation`. No host is
    # public, so the DNS records are those with a type, and Cloudflare has them.
    changed = {
      hosts.server = "environment.etc.changed.text = \"\";";
      hosts.workstation = ''
        fileSystems."/data" = {
          device = "/dev/disk/by-partlabel/none";
          fsType = "ext4";
          options = [ "x-systemd.device-timeout=20s" ];
        };
      '';
      edit = ''
        sed -i '/apps.comments = {/,/};/d; /public = true;/d' flake.nix
        sed -i '/addresses."mail/d; /{ name = "mail.example.org"; }/d' modules/mail/default.nix
        printf token | locket secret seal cloudflare.secret
        rm users/alice/github.secret
      '';
    };
    # `server` needs a reboot, and the kernel of `workstation` panics.
    restart.hosts = {
      server = "system.switch.inhibitors.test = \"2\";";
      workstation = "boot.kernelParams = [ \"rdinit=/none\" ];";
    };
    # `server` has no network. One attempt in place of three, each of which lasts for minutes.
    return.hosts.server = ''
      systemd.network.networks.vlan-2.linkConfig.ActivationPolicy = "always-down";
      boot.loader.systemd-boot.bootCounting.tries = 1;
    '';
  };
  # The module that each host has, and no other.
  last = {
    server = "mail";
    workstation = "desktop";
  };
  repositories = lib.mapAttrs (
    _:
    {
      edit ? "",
      hosts ? { },
    }:
    repository (
      lib.concatLines (
        lib.mapAttrsToList (host: module: ''
          cp ${pkgs.writeText "module" "{ ${module} }"} modules/${host}.nix
          sed -i 's/"${last.${host}}"/"${last.${host}}" "${host}"/' flake.nix
        '') hosts
        ++ [ edit ]
      )
    )
  ) versions;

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
      // lib.intersectAttrs (version.hosts or { }) outputs.${name}.legacyPackages.${platform}.hosts;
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
          inherit (outputs.${version}) locket secrets;
          apps = lib.mapAttrs (_: described) apps;
        }
      )
    )
  ) descriptions;

  # What every host starts from, with `paths` in its store.
  image =
    paths:
    (self.inputs.nixpkgs.lib.nixosSystem {
      specialArgs.inputs.locket = self;
      modules = [
        (import ../host.nix {
          package = locket;
          public = false;
        })
        ../state.nix
        "${repositories.example}/example/modules/test"
        (import ./disk.nix paths)
        { nixpkgs.hostPlatform = platform; }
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
    version:
    let
      used = [
        "example"
        version
      ];
    in
    pkgs.testers.runNixOSTest {
      name = "locket-${version}";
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
          ${builtins.readFile ./locket/${version}.py}
        '';
    };
in
lib.genAttrs' [ "changed" "restart" "return" ] (
  version: lib.nameValuePair "locket-${version}" (test version)
)
