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
# The check `upgrade` begins with `example/` of the last release, and deploys it with this revision.
#
# In place of an evaluation, `nix` prints what this file has evaluated, as an emulated machine takes minutes for it.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  platform = pkgs.stdenv.hostPlatform.system;

  # The last release. It is no input of the flake, which a user of Locket would have in `flake.lock`.
  release = builtins.getFlake "github:something-in-reality/locket/5d066721b7274b0d8b4dcf9d794faa508788254b"; # v0.7.0

  # They are the same for each release.
  inherit (import ./image.nix { inherit self pkgs; }) certificates;

  rootKey = lib.concatStringsSep " " (lib.replicate 23 "abandon" ++ [ "art" ]);

  # The repository of a release after `edit` in `example/`, whose hosts have the platform of the test and its module, whose
  # log is in a directory, and whose secrets are encrypted.
  repository =
    source: edit:
    pkgs.runCommand "repository" { nativeBuildInputs = [ source.packages.${platform}.default ]; } ''
      cp -r --no-preserve=mode ${source} $out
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
      if [ -e users/alice/github.secret ]; then
        printf token | locket secret seal users/alice/github.secret
      fi
      ${edit}
    '';
  # The versions of the configuration. A version has the `example/` of `source` after `edit`, with the revision `locket` as
  # its input. Its `hosts` have a module more than those of the version `base`, and its other hosts are the same.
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
    # The last release, on hosts whose disk has one file system.
    released = {
      base = "released";
      source = release;
      locket = release;
      edit = plainDisk;
    };
    # The same configuration with this revision, and with what `declared` contains since then.
    upgrade = {
      base = "upgrade";
      source = release;
      edit = plainDisk + mirrors;
    };
    upgraded = {
      base = "upgrade";
      source = release;
      hosts.server = "environment.etc.changed.text = \"\";";
      edit = plainDisk + mirrors;
    };
  };
  plainDisk = ''
    sed -i 's|by-partlabel/root|by-partlabel/persist|' modules/base.nix
  '';
  mirrors = ''
    sed -i 's|^ *storage = .*|&\n        mirrors = [ "workstation" ];|' flake.nix
  '';
  # The module that each host has, and no other.
  last = {
    server = "mail";
    workstation = "desktop";
  };
  repositories = lib.mapAttrs (
    _:
    {
      source ? self,
      edit ? "",
      hosts ? { },
      ...
    }:
    repository source (
      lib.concatLines (
        lib.mapAttrsToList (host: module: ''
          cp ${pkgs.writeText "module" "{ ${module} }"} modules/${host}.nix
          sed -i 's/"${last.${host}}"/"${last.${host}}" "${host}"/' flake.nix
        '') hosts
        ++ [ edit ]
      )
    )
  ) versions;

  outputs = lib.mapAttrs (
    name: version:
    let
      repository = repositories.${name};
      locket = version.locket or self;
      flake = directory: (import "${repository}/example/${directory}/flake.nix").outputs;
      app = name: flake name { inherit locket; };
    in
    flake "." {
      self.outPath = "${repository}/example";
      inherit locket;
      alerts = app "alerts";
      comments = app "comments";
    }
  ) versions;
  baseOf = name: versions.${name}.base or "example";
  descriptions = lib.mapAttrs (name: version: {
    inherit (outputs.${name}.legacyPackages.${platform}) apps;
    hosts =
      outputs.${baseOf name}.legacyPackages.${platform}.hosts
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
          inherit (outputs.${version}) locket;
          secrets = outputs.${version}.secrets or { };
          apps = lib.mapAttrs (_: described) apps;
        }
      )
      // lib.optionalAttrs (outputs.${version} ? packages) {
        default = lib.getExe' outputs.${version}.packages.${platform}.default "locket";
      }
    )
  ) descriptions;

  # A disk with what the user of the workstation has: the versions of the configuration, and what is built from them.
  builtOf =
    names:
    pkgs.callPackage "${pkgs.path}/nixos/lib/make-squashfs.nix" {
      fileName = "built";
      comp = "lz4";
      storeContents =
        lib.attrVals names repositories
        ++ lib.attrVals names evaluated
        ++ lib.concatMap ({ hosts, apps }: lib.attrValues hosts ++ lib.attrValues apps) (
          lib.attrVals names descriptions
        );
    };

  # The packages of the hosts, without what the configuration generates.
  packagesOf =
    { config, ... }:
    config.environment.systemPackages
    ++ config.systemd.packages
    ++ config.fonts.packages
    ++ lib.optional config.hardware.graphics.enable config.hardware.graphics.package;

  node = memorySize: {
    virtualisation = {
      inherit memorySize;
      cores = 2;
      directBoot.enable = false;
      mountHostNixStore = false;
      useEFIBoot = true;
      # The only network is that of `internet`.
      qemu.networkingOptions = lib.mkForce [ ];
    };
  };

  # A test that deploys the versions `used`, the first one to new hosts.
  test =
    name: script: used:
    let
      first = lib.head used;
      image = import ./image.nix {
        self = versions.${first}.locket or self;
        inherit pkgs;
      };
      cached = [
        image.toplevel
      ]
      ++ lib.concatMap (
        base: lib.concatMap packagesOf (lib.attrValues outputs.${base}.nixosConfigurations)
      ) (lib.unique (map baseOf used));
    in
    pkgs.testers.runNixOSTest {
      inherit name;
      globalTimeout = 90 * 60;
      nodes = {
        internet = import ./internet.nix {
          inherit certificates;
          paths = cached;
        };
        server = node 1024;
        workstation = lib.recursiveUpdate (node 1024) {
          virtualisation.qemu.drives = [
            {
              file = "${builtOf used}";
              driveExtraOpts.format = "raw";
              driveExtraOpts.readonly = "on";
              deviceExtraOpts.serial = "built";
            }
          ];
        };
      };
      testScript =
        { nodes, ... }:
        ''
          import subprocess

          repositories = ${builtins.toJSON (lib.getAttrs used repositories)}
          evaluated = ${builtins.toJSON (lib.getAttrs used evaluated)}
          disk = "${image.disk}"
          first = "${first}"
          root_key = "${rootKey}"
          qemu_img = "${nodes.server.virtualisation.qemu.package}/bin/qemu-img"
          ${builtins.readFile ./locket/common.py}
          ${builtins.readFile script}
        '';
    };
in
{
  upgrade = test "upgrade" ./locket/upgrade.py [
    "released"
    "upgrade"
    "upgraded"
  ];
}
// lib.genAttrs' [ "changed" "restart" "return" ] (
  version:
  lib.nameValuePair "locket-${version}" (
    test "locket-${version}" ./locket/${version}.py [
      "example"
      version
    ]
  )
)
