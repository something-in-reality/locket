# The fixture locket: exeter, the host of the database and the edge, serving mail, every part of the
# module `mail`; arm, the builder, serving a site; and a Mac. exeter and the Mac have the user alice. The
# zone example.org holds the records, and the project acme exeter's bucket `backup`.
{
  name = "fixture";

  hosts.exeter = {
    platform = "x86_64-linux";
    roles = [
      "database"
      "edge"
    ];
    modules = [
      "base/host"
      "mail"
    ];
    users = [ "alice" ];
  };

  hosts.arm = {
    platform = "aarch64-linux";
    roles = [ "builder" ];
    modules = [
      "base/host"
      "web/site"
    ];
    users = [ ];
  };

  hosts.mac = {
    platform = "aarch64-darwin";
    modules = [ "base/host" ];
    users = [ "alice" ];
  };

  accounts.cloudflare."example.org" = { };
  accounts.google-cloud.acme = { };
}
