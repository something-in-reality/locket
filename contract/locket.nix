# A whole locket, as 3.0.0 reads it: every word the file has, once.
{
  name = "home";
  relay = "relay.example.org";

  # The machines. One a person installs has no `machine`. A host vouches for what runs as each of its
  # users, so a user has no key: they log in to each host that lists them too, as themselves.
  hosts.laptop = {
    platform = "aarch64-darwin";
    modules = [ "base" ];
    users = [ "alice" ];
  };
  hosts.vm = {
    platform = "aarch64-linux";
    machine.hypervisor = {
      host = "laptop";
      memory = "12GiB";
      disk = "100GiB";
    };
    modules = [ "base" ];
    users = [ "alice" ];
  };
  hosts.cloud = {
    platform = "aarch64-linux";
    machine.google-cloud = {
      account = "acme";
      zone = "australia-southeast1-b";
      machine-type = "c4a-standard-1";
      disk = "50GiB";
    };
    modules = [ "base" ];
  };

  # What runs where. The components that every host runs are not listed: the one that switches its
  # system, and `login`.
  components.database.hosts = [ "cloud" ];
  components.edge.hosts = [ "cloud" ];
  components.builder.hosts = [ "laptop" ];
  components.cloudflare.hosts = [ "laptop" ];
  components.google-cloud.hosts = [ "laptop" ];

  # An app is a component from a flake input of its name.
  components.notes = {
    hosts = [ "cloud" ];
    hostnames = [ "notes.example.org" ];
    connect."database/read" = [ "notes.*" ];
    connect."database/write" = [ "notes.*" ];
    connect."http/client" = [ "api.example.org" ];
  };

  accounts.cloudflare."example.org" = { };
  accounts.google-cloud.acme.buckets.location = "australia-southeast1";
}
