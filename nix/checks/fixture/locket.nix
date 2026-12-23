# The fixture locket: `cloud`, the host of the database and the proxy, serving mail, every part of the
# module `mail`; `vm`, the builder, serving a site; and `laptop`, a Mac. `user` is on `cloud` and
# `laptop`. The zone example.org holds the records, and the project acme cloud's bucket `backup`.
{
  name = "fixture";

  builder = "vm";
  database = "cloud";
  proxy = "cloud";

  accounts.google-cloud.acme = { };
}
