# A module that implements the locket's ingress, as a gateway does: `locket.edge.enable` makes its
# host the edge, which admits HTTPS and each public port, and requires every name each host's
# ingress offers.
{
  config,
  lib,
  systems,
  ...
}:
let
  cfg = config.locket.edge;
  ingress = map (system: system.config.locket.ingress) (lib.attrValues systems);
  tcp = lib.concatMap (offered: offered.tcp) ingress;
in
{
  options.locket.edge.enable = lib.mkEnableOption "the edge, which implements every host's ingress";

  config = lib.mkIf cfg.enable {
    locket.ingress.controller = "edge";
    networking.firewall.allowedTCPPorts = [
      80
      443
    ]
    ++ map (offered: offered.port) tcp;
    locket.requires.names = lib.unique (
      lib.concatMap (offered: lib.attrNames offered.http) ingress ++ map (offered: offered.name) tcp
    );
  };
}
