# A whole locket, as 3.0.0 reads it: every word the file has, once.
{
  name = "home";
  relay = "relay.example.org";

  # Who may ask for what. The locket's own key signs declarations, and is nobody's here.
  people.alice = {
    key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f alice";
    hosts = [ "*" ];
    connect."database/read" = [ "*" ];
    connect."database/write" = [ "*" ];
  };
  people.claude = {
    key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICAhIiMkJSYnKCkqKywtLi8wMTIzNDU2Nzg5Ojs8PT4/ claude";
    hosts = [ "vm" ];
    connect."database/read" = [ "*" ];
    connect."database/write" = [ "locket.proposal.*" ];
  };

  # The machines. One a person installs has no `machine`.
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
      type = "c4a-standard-1";
      disk = "50GiB";
    };
    modules = [ "base" ];
  };

  # What runs where. The database's first host orders the events, and each other keeps a copy.
  components.database = {
    hosts = [
      "cloud"
      "vm"
    ];
    files.google-cloud = {
      account = "acme";
      bucket = "files";
    };
  };
  components.builder = {
    hosts = [ "laptop" ];
    settings.platforms = "aarch64-darwin aarch64-linux";
  };
  components.edge.hosts = [ "cloud" ];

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
