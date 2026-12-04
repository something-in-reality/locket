# A guest of the hypervisor: a NixOS host whose `locket.machine` is
# `{ hypervisor = { host; memory; disk; }; }`, run by the darwin host `host`, its Mac. It imports
# the hypervisor's guest module, whose sshd on vsock runs locket's; states the devices its Mac
# gives it, `locket.displays` and `locket.sound`; and mounts `locket.shares`, folders of the home
# of the user who runs the hypervisor, its Mac's `system.primaryUser`, read through `systems`.
# Its Mac reads each of these of its system (darwin.nix). Any other host is refused each option.
{
  config,
  lib,
  inputs,
  systems,
  ...
}:
let
  inherit (lib) mkOption types;
  cfg = config.locket;
  machine = if cfg.machine == null then { } else cfg.machine.hypervisor or { };
  guest = machine != { };

  # The guest's Mac, when it is a darwin host of the locket, and the user who runs its hypervisor;
  # the guest's home of that user is mounted, and its shares too, when the guest has that user.
  mac = lib.findFirst (system: lib.hasSuffix "-darwin" system.config.locket.system) null (
    lib.optional (guest && systems ? ${machine.host}) systems.${machine.host}
  );
  user = if mac == null then null else mac.config.system.primaryUser;
  mounted = user != null && lib.elem user cfg.users;
  home = config.users.users.${user}.home;

  # Each share at its path below the guest's home, the directories between, and its virtio-fs
  # tag: the SHA-256 of its path on the Mac, cut to the 36 bytes a tag holds.
  shares = lib.optionals mounted (
    map (
      share:
      let
        names = lib.splitString "/" share;
      in
      {
        path = "${home}/${share}";
        parents = lib.genList (n: "${home}/${lib.concatStringsSep "/" (lib.take (n + 1) names)}") (
          lib.length names - 1
        );
        tag = builtins.substring 0 36 (
          builtins.hashString "sha256" "${mac.config.users.users.${user}.home}/${share}"
        );
      }
    ) cfg.shares
  );

  # The hypervisor's guest module: its options on every host, its configuration on a guest alone.
  hypervisor = inputs.locket.inputs.hypervisor.nixosModules.guest;
  onGuest = lib.setFunctionArgs (
    args:
    let
      module = hypervisor args;
    in
    {
      inherit (module) options;
      config = lib.mkIf guest module.config;
    }
  ) (lib.functionArgs hypervisor);

  # Each option's value on a host that is no guest.
  devices = {
    displays = 0;
    sound = false;
    shares = [ ];
  };
in
{
  imports = [ onGuest ];

  options.locket = {
    displays = mkOption {
      type = types.ints.u32;
      default = 0;
      description = "The guest's displays, each a window on its Mac; 0, headless. A guest with a display is powered off at stop instead of saved.";
    };
    sound = mkOption {
      type = types.bool;
      default = false;
      description = "Whether the guest has its Mac's speakers and microphone.";
    };
    shares = mkOption {
      type = types.listOf (
        types.addCheck types.str (
          path:
          lib.all (
            segment:
            !lib.elem segment [
              ""
              "."
              ".."
            ]
          ) (lib.splitString "/" path)
        )
        // {
          description = "relative path without empty, `.` or `..` segments";
        }
      );
      default = [ ];
      example = [ "code" ];
      description = "Folders below the home of the user who runs the hypervisor on the guest's Mac, which the guest mounts at the same path below that user's home.";
    };
  };

  config = lib.mkMerge [
    {
      assertions =
        lib.mapAttrsToList (option: default: {
          assertion = guest || cfg.${option} == default;
          message = "host `${toString cfg.name}` sets `locket.${option}` to ${builtins.toJSON cfg.${option}} and is no guest\nhelp: remove it, only a guest of the hypervisor has ${option}";
        }) devices
        ++ lib.optionals guest [
          {
            assertion = mac != null;
            message = "unknown Mac `${machine.host}` of guest `${cfg.name}`\nhelp: name a darwin host of the locket as its `host`";
          }
          {
            assertion = mac == null || cfg.shares == [ ] || mounted;
            message = "user `${toString user}` missing from `users` of guest `${cfg.name}`, whose shares are that user's\nhelp: add `${toString user}` to the guest's `users`";
          }
        ];
    }

    (lib.mkIf guest {
      hypervisor.home = lib.mkIf mounted user;

      # Each connection to the vsock socket is one `locket-daemon sshd`, the sshd of locket's
      # closure with the keys the host's seed derives, as each stream over iroh is. A part that
      # enables NixOS's own sshd overrides this.
      services.openssh.enable = lib.mkOverride 900 false;
      systemd.services."hypervisor-ssh@".serviceConfig = {
        ExecStart = lib.mkForce "-${lib.getExe' config.services.locket.package "locket-daemon"} sshd";
        StateDirectory = "locket";
      };

      # A share is the Mac's, never kept on the guest's own disk.
      locket.persistence.mounted = map (share: share.path) shares;

      # A share the Mac does not offer leaves its path empty and the boot unaffected. The
      # directories between the home and a share are the user's, as the home is.
      fileSystems = lib.listToAttrs (
        map (
          share:
          lib.nameValuePair share.path {
            device = share.tag;
            fsType = "virtiofs";
            options = [ "nofail" ];
          }
        ) shares
      );
      systemd.tmpfiles.settings."10-locket-shares" =
        lib.genAttrs (lib.concatMap (share: share.parents) shares)
          (_: {
            d = {
              inherit user;
              inherit (config.users.users.${user}) group;
              mode = "0755";
            };
          });
    })
  ];
}
