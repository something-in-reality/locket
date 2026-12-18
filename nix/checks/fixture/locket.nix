# The fixture locket: exeter, the host of the database and the edge and the builder of
# x86_64-linux, serving mail, every part of the module `mail`; arm, the builder of aarch64-linux,
# serving a site; and a Mac, the builder of aarch64-darwin. exeter and the Mac have the user
# alice. The zone example.org holds the records, and the project acme exeter's bucket `backup`.
{
  name = "fixture";

  hosts.exeter = {
    platform = "x86_64-linux";
    roles = [
      "database"
      "edge"
      "builder"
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
    roles = [ "builder" ];
    modules = [ "base/host" ];
    users = [ "alice" ];
  };

  accounts.cloudflare."example.org" = { };
  accounts.google-cloud.acme = { };
}
