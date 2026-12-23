# No mistake: what the other files get wrong, right.
{
  accounts.cloudflare = ../accounts/cloudflare;

  hosts.server = {
    platform = "aarch64-linux";
    modules = [
      "one"
      "service"
    ];
    users = [ "user" ];
  };
}
