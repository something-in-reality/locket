# A system that reaches no other machine: every packet out of an interface but loopback is
# dropped while the unit `offline` is active.
{
  nixos =
    { pkgs, ... }:
    let
      rule = action: "${pkgs.iptables}/bin/iptables -${action} OUTPUT ! -o lo -j DROP";
      rule6 = action: "${pkgs.iptables}/bin/ip6tables -${action} OUTPUT ! -o lo -j DROP";
    in
    {
      systemd.services.offline = {
        wantedBy = [ "multi-user.target" ];
        before = [ "belmont.service" ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = [
            (rule "I")
            (rule6 "I")
          ];
          ExecStop = [
            (rule "D")
            (rule6 "D")
          ];
        };
      };
    };
}
