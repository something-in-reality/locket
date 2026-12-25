# `system`, which each host has under the name of its platform, `name`: `nixos`, or on a Mac `nix-darwin`. What is
# sealed and derived for it, and what the log has of it, is by that name.
name:
{ config, ... }:
{
  locket.components.${name} = {
    package = "${config.services.locket.package.components}/system";
    world = ./world.wit;
    topics = {
      "locket.resource.v2" = "forever";
      "locket.failure.v2" = "30 days";
      "locket.backup.v2" = "30 days";
    };
    # The confirm timeout in seconds, after which an unconfirmed switch rolls back, and an unconfirmed boot
    # (`locket-boot-check`) restarts the host.
    settings.confirm-timeout = "600";
    # The component's folder on the host, for a person who has to look at a file there.
    settings.folder = "${config.services.locket.stateDirectory}/${name}";
  };
}
