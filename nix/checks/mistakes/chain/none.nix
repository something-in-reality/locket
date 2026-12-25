# No mistake: what the other files get wrong, right.
{
  accounts.cloudflare = ../accounts/cloudflare;

  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      ../modules/one
      ../modules/service.nix
    ];
    users = [ "user" ];
  };
}
