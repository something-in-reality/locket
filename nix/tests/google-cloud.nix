# The image starts in Google Cloud, and stores the credential that the metadata contains.
{ self, pkgs }:
let
  inherit (pkgs) lib;
  image = import ./image.nix { inherit self pkgs; };
  # The metadata server, which answers only with the header.
  metadata = pkgs.writeText "nginx.conf" ''
    if ($http_metadata_flavor != Google) { return 403; }
    return 200 '{"name":"server"}';
  '';
in
pkgs.testers.runNixOSTest {
  name = "google-cloud";
  nodes = {
    cloud = {
      networking = {
        firewall.enable = false;
        interfaces.eth1.ipv4.addresses = [
          {
            address = "169.254.169.254";
            prefixLength = 32;
          }
        ];
        interfaces.eth1.ipv6.addresses = [
          {
            address = "fd20:ce::254";
            prefixLength = 64;
          }
        ];
      };
      services.dnsmasq = {
        enable = true;
        settings = {
          interface = "eth1";
          dhcp-range = "192.168.1.100,192.168.1.200";
        };
      };
      services.nginx = {
        enable = true;
        virtualHosts.metadata = {
          default = true;
          locations."= /computeMetadata/v1/instance/attributes/locket".extraConfig = "include ${metadata};";
        };
      };
    };
    server.virtualisation = {
      cores = 2;
      directBoot.enable = false;
      mountHostNixStore = false;
      useEFIBoot = true;
      # The only network is that of the metadata server, as in Google Cloud.
      qemu.networkingOptions = lib.mkForce [ ];
      # `systemd-detect-virt` prints `google`.
      qemu.options = [ "-smbios 'type=1,manufacturer=Google,product=Google Compute Engine'" ];
    };
  };
  testScript =
    { nodes, ... }:
    # python
    ''
      import datetime as dt
      import subprocess

      long = dt.timedelta(minutes=15)
      disk = server.state_dir / "server.qcow2"
      qemu_img = "${nodes.server.virtualisation.qemu.package}/bin/qemu-img"
      # The disk of a machine is larger than the image.
      raw = "${image.disk}"
      subprocess.run([qemu_img, "create", "-q", "-f", "qcow2", "-F", "raw", "-b", raw, disk, "20G"], check=True)

      cloud.start()
      cloud.wait_for_unit("nginx")
      server.start()
      server.wait_for_unit("multi-user.target", timeout=long)
      credential = "/boot/loader/credentials/locket-host.cred"
      url = "http://169.254.169.254/computeMetadata/v1/instance/attributes/locket"
      get = f"curl -sSf --max-time 20 -H 'Metadata-Flavor: Google' {url}"

      with subtest("the host stores its credential, which only root can read"):
          server.wait_until_succeeds(f"test -s {credential}", timeout=long)
          assert server.succeed(f"cat {credential}") == '{"name":"server"}'
          server.fail(f"setpriv --reuid=1000 --clear-groups cat {credential}")

      with subtest("only root reaches the metadata server by HTTP"):
          assert server.succeed(get) == '{"name":"server"}'
          server.fail(f"setpriv --reuid=1000 --clear-groups {get}")
          server.succeed("ip -6 address add fd20:ce::1/64 dev $(ls /sys/class/net | grep -v lo) nodad")
          by_ipv6 = get.replace("169.254.169.254", "[fd20:ce::254]")
          server.wait_until_succeeds(by_ipv6)
          server.fail(f"setpriv --reuid=1000 --clear-groups {by_ipv6}")

      with subtest("the file system has the size of the disk"):
          server.succeed("test $(df --output=size --block-size=1G /persist | tail -1) -ge 17")

      with subtest("the credential is not replaced at the next start"):
          cloud.succeed("systemctl stop nginx")
          server.shutdown()
          server.start()
          server.wait_for_unit("multi-user.target", timeout=long)
          server.succeed(f"test -s {credential}", "! systemctl is-failed locket-credential")

      with subtest("only root reaches the metadata server after a restart, too"):
          cloud.succeed("systemctl start nginx")
          cloud.wait_for_open_port(80)
          server.succeed(get)
          server.fail(f"setpriv --reuid=1000 --clear-groups {get}")
    '';
}
