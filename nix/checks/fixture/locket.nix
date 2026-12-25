# The fixture locket: `cloud`, the host of the database and the proxy, serving mail, every module in `mail`;
# `vm`, the builder, serving a site, which nobody uses; and `laptop`, a Mac. The zone example.org holds the
# records, and the project acme makes nothing.
{
  name = "fixture";
  users = [ "user" ];

  storage = "file:///srv/locket";
  builder = "vm";
  database = "cloud";
  proxy = "cloud";

  accounts.cloudflare = ./accounts/cloudflare;
  accounts.google-cloud = ./accounts/google-cloud;

  hosts.cloud = {
    platform = "x86_64-linux";
    modules = [
      ./modules/base
      ./modules/mail
    ];
  };
  hosts.vm = {
    platform = "aarch64-linux";
    modules = [
      ./modules/base
      ./modules/web/site.nix
    ];
    users = [ ];
  };
  hosts.laptop = {
    platform = "aarch64-darwin";
    modules = [ ./modules/base ];
  };
}
