# A second locket of the directory, with an account of its own.
{
  builder = "server";
  database = "server";
  storage = "file:///srv/lab";

  accounts.cloudflare = ../accounts/lab;

  hosts.server.platform = "x86_64-linux";
}
