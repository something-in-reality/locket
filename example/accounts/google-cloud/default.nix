{
  project = "example";
  zone = "us-central1-a";
  image = "projects/example/global/images/locket-0-7-0";
  machines.server = {
    type = "c4a-standard-1";
    disk = 20;
    snapshots = 7;
  };
}
