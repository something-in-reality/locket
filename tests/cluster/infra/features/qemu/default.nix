# A QEMU guest: virtio devices, user-mode networking for the internet on the first interface, and
# the second, `mesh`, on the guests' shared multicast socket network with IPv4 link-local
# addressing, open to the other guests so iroh's mDNS finds them and connects directly.
{
  nixos =
    { modulesPath, ... }:
    {
      imports = [ "${modulesPath}/profiles/qemu-guest.nix" ];

      networking.useNetworkd = true;
      systemd.network.links."10-mesh" = {
        matchConfig.MACAddress = "52:54:00:be:00:0a 52:54:00:be:00:0b";
        linkConfig.Name = "mesh";
      };
      systemd.network.networks."10-mesh" = {
        matchConfig.Name = "mesh";
        networkConfig.LinkLocalAddressing = "ipv4";
        linkConfig.RequiredForOnline = "no";
      };
      networking.firewall.trustedInterfaces = [ "mesh" ];
    };
}
