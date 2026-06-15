# The one interpreter: world.json → nixosConfigurations.
#
# palm enumerates every leaf and home file into the world; this file
# interprets that enumeration: import each Nix value, route its classes,
# hand the fragments to the module system.
#
# Leaf grammar (palm classifies every leaf before it reaches here):
#   { kind = "package"; name; }  installs pkgs.<name> — a bare leaf, named
#     for its file (or parent dir when it is default.nix).
#   { kind = "module"; path; }   imports the path and routes its
#     class-prefixed fragments (system. = every OS, nixos. = Linux,
#     darwin. = dropped on this fleet); a fragment may itself be a module
#     function.
#   A users/<name> feature's default.nix carries `user = {…}`, the account
#   declaration — handled by userModule, never enumerated as a leaf.
{
  lib,
  nixpkgs,
  disko,
  root,
  # system → palm's own packages for it ({ hostd, component }); the runtime
  # feature places them on every member.
  palmFor,
}:
let
  worldFile = root + "/world.json";
  hasWorld = builtins.pathExists worldFile;
  world = builtins.fromJSON (builtins.readFile worldFile);

  # Virgin hosts (no facter report yet) are declared but not buildable.
  members = lib.filterAttrs (_: h: h.system != null) world.hosts;

  # Recognized fragment classes. `darwin` is parsed and dropped on this
  # fleet; anything else in a leaf is an error, never a silent no-op.
  classes = [
    "system"
    "nixos"
    "darwin"
  ];

  leafModule =
    leaf:
    { pkgs, ... }@args:
    if leaf.kind == "package" then
      { environment.systemPackages = [ pkgs.${leaf.name} ]; }
    else
      let
        raw = import (root + "/${leaf.path}");
        v = if lib.isFunction raw then raw args else raw;
        resolve = frag: if lib.isFunction frag then frag args else frag;
        routed = lib.recursiveUpdate (resolve (v.system or { })) (resolve (v.nixos or { }));
        unclassed = lib.filter (k: !(lib.elem k classes)) (lib.attrNames v);
      in
      if unclassed != [ ] then
        throw "leaf ${leaf.path}: unclassed keys (${lib.concatStringsSep ", " unclassed}) — fragments are system./nixos."
      else
        routed;

  ancestorsOf =
    dst:
    let
      parts = lib.init (lib.splitString "/" dst);
    in
    lib.foldl' (
      acc: part: acc ++ [ (if acc == [ ] then part else lib.last acc + "/" + part) ]
    ) [ ] parts;

  # Root-owned symlinks into the store; the user's ancestor directories are
  # created first so ownership stays sane.
  homeModule =
    user: files:
    let
      homeDir = if user == "root" then "/root" else "/home/${user}";
      group = if user == "root" then "root" else "users";
      dirs = lib.unique (lib.concatMap (f: ancestorsOf f.dst) files);
    in
    {
      systemd.tmpfiles.rules =
        map (d: "d ${homeDir}/${d} 0755 ${user} ${group} -") dirs
        ++ map (f: "L+ ${homeDir}/${f.dst} - - - - ${root + "/${f.src}"}") files;
    };

  # Sealed secrets: ciphertext rides the store like any placed file; the
  # host's delivered identity opens it at activation, never at eval.
  # Ancestor directories follow the homeModule convention.
  sealedModule =
    user: files:
    { pkgs, lib, ... }:
    let
      homeDir = if user == "root" then "/root" else "/home/${user}";
      group = if user == "root" then "root" else "users";
      dirs = lib.unique (lib.concatMap (f: ancestorsOf f.dst) files);
      place = f: ''
        ${pkgs.rage}/bin/rage -d -i /var/lib/hostd/secrets.key \
          -o '${homeDir}/${f.dst}.tmp' ${root + "/${f.src}"}
        chown ${user}:${group} '${homeDir}/${f.dst}.tmp'
        chmod 600 '${homeDir}/${f.dst}.tmp'
        mv -f '${homeDir}/${f.dst}.tmp' '${homeDir}/${f.dst}'
      '';
    in
    {
      systemd.tmpfiles.rules = map (d: "d ${homeDir}/${d} 0755 ${user} ${group} -") dirs;
      systemd.services."sealed-${user}" = {
        description = "sealed secrets for ${user}";
        wantedBy = [ "multi-user.target" ];
        after = [
          "local-fs.target"
          "systemd-tmpfiles-setup.service"
        ];
        serviceConfig.Type = "oneshot";
        script = lib.concatMapStrings place files;
      };
    };

  # Sealed system secrets: the same open-at-activation flow as sealedModule,
  # but host-scoped — each blob decrypts to its absolute path, root-owned.
  # Ordered before nix-daemon so a token it `!include`s exists when it reads.
  sealedSystemModule =
    files:
    { pkgs, lib, ... }:
    let
      dirs = lib.unique (map (f: builtins.dirOf f.dst) files);
      place = f: ''
        ${pkgs.rage}/bin/rage -d -i /var/lib/hostd/secrets.key \
          -o '${f.dst}.tmp' ${root + "/${f.src}"}
        chown root:root '${f.dst}.tmp'
        chmod 600 '${f.dst}.tmp'
        mv -f '${f.dst}.tmp' '${f.dst}'
      '';
    in
    {
      systemd.tmpfiles.rules = map (d: "d ${d} 0755 root root -") dirs;
      systemd.services.sealed-system = {
        description = "sealed system secrets";
        wantedBy = [
          "multi-user.target"
          "nix-daemon.service"
        ];
        before = [ "nix-daemon.service" ];
        after = [
          "local-fs.target"
          "systemd-tmpfiles-setup.service"
        ];
        serviceConfig.Type = "oneshot";
        script = lib.concatMapStrings place files;
      };
    };

  # The boot recipe: facter observed the disk and the firmware; one rule
  # renders disko + loader from those two facts. A machine that deviates
  # declares a hardware profile instead (the manifest's optional key).
  bootModule =
    boot:
    let
      efi = boot.firmware == "efi";
    in
    {
      # The boot disk's own driver stack; builtins resolve to nothing,
      # modules ride into the initrd so root always mounts.
      boot = {
        initrd.availableKernelModules = boot.modules;
      }
      // lib.optionalAttrs efi {
        loader = {
          systemd-boot.enable = true;
          efi.canTouchEfiVariables = true;
        };
      };
      disko.devices.disk.main = {
        device = boot.device;
        type = "disk";
        content = {
          type = "gpt";
          partitions =
            (
              if efi then
                {
                  ESP = {
                    type = "EF00";
                    size = "1G";
                    content = {
                      type = "filesystem";
                      format = "vfat";
                      mountpoint = "/boot";
                      mountOptions = [ "umask=0077" ];
                    };
                  };
                }
              else
                {
                  boot = {
                    size = "1M";
                    type = "EF02";
                  };
                }
            )
            // {
              root = {
                size = "100%";
                content = {
                  type = "filesystem";
                  format = "ext4";
                  mountpoint = "/";
                };
              };
            };
        };
      };
    };

  userModule =
    account:
    { pkgs, ... }:
    let
      decl = import (root + "/${account.leaf}");
      cfg = decl.user or { };
      shell = lib.optionalAttrs (cfg ? shell) { shell = pkgs.${cfg.shell}; };
    in
    {
      users.users.${account.name} =
        builtins.removeAttrs cfg [ "shell" ]
        // shell
        // lib.optionalAttrs (account.name != "root") { isNormalUser = true; };
    }
    # declaring a shell implies enabling it — the account carries its program
    // lib.optionalAttrs (cfg ? shell) { programs.${cfg.shell}.enable = true; };

  mkHost =
    name: h:
    nixpkgs.lib.nixosSystem {
      specialArgs = {
        world012 = world;
        hostName012 = name;
        settings012 = h.settings;
        palm012 = palmFor h.system;
        # App components as the world resolved them, artifact paths made
        # absolute so interpolation imports each wasm into the store.
        components012 = map (c: {
          inherit (c) name;
          path = root + "/${c.path}";
        }) (h.components or [ ]);
      };
      modules = [
        disko.nixosModules.disko
        {
          networking.hostName = name;
          nixpkgs.hostPlatform = h.system;
          # system != null ⟺ the report exists (its only source)
          hardware.facter.reportPath = root + "/hosts/${name}/facter.json";
        }
      ]
      ++ lib.optional (h.boot or null != null) (bootModule h.boot)
      ++ map leafModule h.leaves
      ++ map userModule h.accounts
      ++ lib.mapAttrsToList homeModule h.homes
      ++ lib.mapAttrsToList sealedModule (h.sealed or { })
      ++ lib.optional ((h.sealed_system or [ ]) != [ ]) (sealedSystemModule h.sealed_system);
    };
in
{
  nixosConfigurations = if hasWorld then lib.mapAttrs mkHost members else { };
}
