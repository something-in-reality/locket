# The fixture locket: exeter, the host of the database and the edge, serving mail, every part of the
# module `mail`; arm, the builder, serving a site; and a Mac. exeter and the Mac have the user alice.
# The zone example.org holds the records, and the project acme exeter's bucket `backup`.
{
  name = "fixture";

  builder = "arm";
  database = "exeter";
  edge = "exeter";

  accounts.google-cloud.acme = { };
}
