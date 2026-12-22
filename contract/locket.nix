# A whole locket, as 3.0.0 reads it: every word a person writes, once. `nix/options` checks it. Each
# host is usually a file of its own, `hosts/<host>.nix`, and each vendor's accounts
# `accounts/<vendor>.nix`; here they are inline.
{
  name = "home";
  relay = "relay.example.org";

  # What runs where. Each is a component, as an app is, and every component runs under the same
  # kernel. The rest of locket's own runs where it must, so the file does not list it.
  builder = "vm"; # makes what is declared: builds, records and repositories
  database = "cloud"; # keeps every event
  edge = "cloud"; # faces the internet, so it can be called but never calls as a user

  # An app is the flake input of its name. Its world says which interfaces it calls, and its
  # `component.toml` the names its world cannot: another app's topics, a web address. `locket diff`
  # shows both, which is where a person agrees to them.
  apps.notes = {
    host = "cloud";
    hostnames = [ "notes.example.org" ];
  };

  # The machines. A host of another platform than the builder's, as the Mac is, builds its own
  # system. A machine a person installs has no `machine`. What runs as a user of a host acts as
  # that user, and the host vouches for it, so a user has no key.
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
    users = [ "alice" ];
  };

  # The project `acme` needs no line: the machine names it.
  accounts.cloudflare."example.org" = { };
}
