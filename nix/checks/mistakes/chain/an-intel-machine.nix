# A machine type that has no Arm processor, for which no image is published.
{
  hosts.server.google-cloud = {
    project = "acme";
    zone = "us-central1-a";
    machine-type = "e2-medium";
  };
}
