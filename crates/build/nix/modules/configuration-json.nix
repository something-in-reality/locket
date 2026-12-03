# The configuration the system was composed from, system.build.configuration, linked from its
# toplevel as `configuration.json`: `configuration` less what its process reads, with each secret its
# services read by its kind, `sealed`, `derived` or `ed25519`, and on NixOS each Resend domain it
# sends from with its key rekeyed for the host, by which a later `deploy` removes a domain no host
# states; each input of the locket's flake by its short revision, locket by the version of the
# package the host carries, and the hypervisor, which locket locks, for a guest and for a host
# that runs one; and `source`'s store path of each module and managed file `configuration` names,
# by its path in infrastructure; and on NixOS each filesystem of its fstab by its mount point,
# which the host's switch compares to decide whether it reboots, and the persistent root with each
# path the system keeps (persistence.nix), which the switch checks the root against.
# build::SystemConfiguration reads it, and the switch reads its layout
# (protocol::persistence::Layout).
{
  self,
  configuration,
  source,
}:
{
  config,
  lib,
  inputs,
  ...
}:
let
  revision = _: input: input.shortRev or input.narHash or "";
  paths = configuration.modules ++ map (file: file.source) configuration.files;
  virtual = configuration ? hypervisor || (configuration.guests or [ ]) != [ ];
in
{
  system.build.configuration = builtins.toFile "configuration.json" (
    builtins.toJSON (
      {
        configuration =
          removeAttrs configuration [
            "process"
            "readable"
          ]
          // {
            secrets = lib.mapAttrs (
              _: secret: if secret ? sealed then "sealed" else secret
            ) config.locket.process.secrets.services;
          }
          // lib.optionalAttrs (configuration.class == "nixos") {
            resend = lib.mapAttrs (_: sender: {
              key = configuration.readable.services.${sender.key};
            }) config.locket.requirements.accounts.resend;
          };
        inputs =
          lib.mapAttrs revision inputs
          // {
            locket = config.services.locket.package.version;
          }
          // lib.optionalAttrs virtual {
            hypervisor = revision "hypervisor" self.inputs.hypervisor;
          };
        sources = lib.genAttrs paths (path: "${source path}");
      }
      // lib.optionalAttrs (configuration.class == "nixos") {
        mounts =
          lib.mapAttrs' (
            _: fs:
            lib.nameValuePair fs.mountPoint {
              what = toString fs.device;
              type = fs.fsType;
              options = lib.concatStringsSep "," fs.options;
            }
          ) config.fileSystems;
        persistence = {
          inherit (config.locket.persistence) root kept;
        };
      }
    )
  );
  system.systemBuilderCommands = "ln -s ${config.system.build.configuration} $out/configuration.json";
}
