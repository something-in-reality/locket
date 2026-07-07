# The DigitalOcean machine story: the provider image IS the provisioning —
# its ext4 root, growpart, and metadata networking, reused from nixpkgs.
# The disk is stateful; nothing is wiped or stamped, and every path persists.
{ modulesPath, ... }:
{
  imports = [ (modulesPath + "/virtualisation/digital-ocean-config.nix") ];
  # user_data is the enroll medium, not a NixOS configuration; upstream's
  # rebuild-from-user-data must never interpret it.
  virtualisation.digitalOcean.rebuildFromUserData = false;
}
