# The gateway: what the host the locket's `gateway` role names turns on, from its process's
# `gateway` (protocol::process::Gateway): TCP ports 80 and 443 in its firewall, which no other
# module opens, and an address record of each app `domain` it serves, as `locket.names`.
{
  config,
  lib,
  options,
  ...
}:
let
  gateway = config.locket.process.gateway or null;

  # The definitions of a module other than this one that open `port`.
  others =
    port:
    lib.filter (
      definition: definition.file != toString ./gateway.nix && lib.elem port definition.value
    ) options.networking.firewall.allowedTCPPorts.definitionsWithLocations;
in
{
  config = lib.mkIf (gateway != null) {
    networking.firewall.allowedTCPPorts = [
      80
      443
    ];
    locket.names = lib.attrNames gateway.routes;
    assertions = map (port: {
      assertion = others port == [ ];
      message = "duplicate port ${toString port} on gateway host `${config.locket.name}`, opened by `${(lib.head (others port)).file}`: the gateway serves TCP 80 and 443, which no other module opens";
    }) [
      80
      443
    ];
  };
}
