# The fixture locket: intel, the host of the database and the proxy, serving mail, every part of the
# module `mail`; arm, the builder, serving a site; and a Mac. intel and the Mac have the user alice.
# The zone example.org holds the records, and the project acme intel's bucket `backup`.
{
  name = "fixture";

  builder = "arm";
  database = "intel";
  proxy = "intel";

  accounts.google-cloud.acme = { };
}
