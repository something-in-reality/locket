# A whole locket: every word a person writes, once. It is one of two that share a directory; the file of a
# directory's only locket is `locket.nix`, which has its `name` too. `inputs` are those of its flake.
{ inputs, ... }:
{
  # On each host, unless the host lists its own. A host vouches for what runs as each of its users, so a
  # user has no key: they log in to each host that lists them too, as themselves.
  users = [ "user" ];
  storage = "gs://home";
  relay = "relay.example.org";

  # What runs where. Each is a component, as an app is, and every component runs under the same
  # kernel. The rest of locket's own runs where it must, so the file does not list it.
  builder = "vm"; # makes what is declared: builds, records and repositories
  database = "cloud"; # keeps every event
  proxy = "cloud"; # is where the internet comes in

  # Each provider's accounts: a folder with `default.nix`, their settings, and `token.secret`.
  accounts.cloudflare = ../accounts/cloudflare;
  accounts.github = ../accounts/github;
  accounts.google-cloud = ../accounts/google-cloud;
  accounts.paper = ../accounts/paper; # one that locket has not: the flake input of its name

  # The machines, each with one of `platform`, for a machine that a person installs, and the provider that
  # makes it. A host of another platform than the builder's, as the Mac is, builds its own system. Its modules are
  # files, folders, and those of other flakes.
  hosts.laptop = {
    platform = "aarch64-darwin";
    modules = [ ../modules/base.nix ];
  };
  hosts.vm = {
    hypervisor = {
      host = "laptop";
      memory = "12GiB";
      disk = "100GiB";
    };
    modules = [
      ../modules/base.nix
      inputs.notes.nixosModules.default
    ];
  };
  hosts.cloud = {
    google-cloud = {
      project = "acme";
      zone = "us-central1-a";
      machine-type = "c4a-standard-1";
      disk = "50GiB";
    };
    modules = [ ../modules/base.nix ];
    users = [ ];
  };

  # An app is the flake input of its name. Its world says which interfaces it may call, and nothing
  # else does. `locket diff` shows an app that becomes `root`, which is where a person agrees to it.
  apps.notes = {
    hosts = [ "cloud" ];
    hostnames = [ "notes.example.org" ];
    secrets.token = ../modules/notes.secret; # a sealed file, by the name that the app has for it
  };
}
