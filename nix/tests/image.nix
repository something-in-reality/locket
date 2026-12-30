# The disk from which the hosts of a test start: the image with what `machine.nix` adds. It contains no system of a test, and
# is the same for all tests of a release. It trusts `certificates`, which `internet.nix` uses.
{
  self,
  pkgs,
  modules ? [ ],
}:
let
  certificates = pkgs.runCommand "certificates" { nativeBuildInputs = [ pkgs.minica ]; } ''
    mkdir $out && cd $out
    minica --domains cache.nixos.org
    minica --domains api.cloudflare.com
    minica --domains api.resend.com
  '';
  inherit
    ((import ../image.nix { inherit self pkgs; }).extendModules {
      modules = [
        ./machine.nix
        {
          security.pki.certificateFiles = [ "${certificates}/minica.pem" ];
          image.repart.compression.enable = pkgs.lib.mkForce false;
        }
      ]
      ++ modules;
    })
    config
    ;
in
{
  inherit certificates;
  inherit (config.system.build) toplevel;
  # The backing file of the disk of each machine.
  disk = "${config.system.build.image}/locket.raw";
}
