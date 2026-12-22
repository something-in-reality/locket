# The options of a locket's file in 3.0.0. A key that no option declares fails evaluation with its
# path.
{ lib, ... }:
let
  inherit (lib) mkOption types;

  name = types.strMatching "[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?";
  # A name, or a prefix then `*`: `schema::connection::Names`.
  names = types.listOf (types.strMatching "[^*]*[*]?");

  option =
    type: default: description:
    mkOption { inherit type default description; };
  each = module: types.attrsOf (types.submodule { options = module; });
  # A choice of one vendor, whose options are its provider's.
  vendor = types.nullOr (types.attrsOf types.attrs);

  # Where imports lead. A list connects the interface to the component that exports it; a set
  # names the component, as a test does to connect a stand-in.
  connect = option (types.attrsOf (types.either names (types.attrsOf names))) { } ''
    The connections: for each interface, by its package and name such as `database/write`, the
    names it may be called with. An interface that is not listed is refused, and so is one listed
    with no names. `*` is every call, and the only way to list an interface whose calls take no
    name.
  '';
in
{
  options = {
    name = mkOption {
      type = name;
      description = "The locket's name, from which its key is derived.";
    };
    relay = option (types.nullOr types.str) null "The hostname of the locket's relay.";

    people = option (each {
      key = mkOption {
        type = types.str;
        description = "The public key that the person proves they hold, as OpenSSH writes it.";
      };
      hosts = option names [ ] "The hosts on which the person may open a shell.";
      inherit connect;
    }) { } "Who may call the locket, each with a key of their own.";

    hosts = option (each {
      platform = mkOption {
        type = types.enum [
          "aarch64-darwin"
          "aarch64-linux"
          "x86_64-linux"
        ];
        description = "The nix system the host runs.";
      };
      machine =
        option vendor null
          "What makes the host's machine, by vendor: the Mac's hypervisor or a cloud; null for a machine that a person installs.";
      modules = option (types.listOf types.str) [ ] "The parts of `modules/` the system is made of.";
      users = option (types.listOf types.str) [ ] "The host's users, each `users/<user>/`.";
    }) { } "The machines.";

    components = option (each {
      hosts = option (types.listOf name) [ ] ''
        The hosts it runs on; none where the release says, as for a component every host runs.
        The database's first host orders its events, and each other keeps a copy.
      '';
      hostnames = option (types.listOf types.str) [ ] "The hostnames it serves.";
      settings = option (types.attrsOf types.str) { } "Its `wasi:config`.";
      files = option vendor null "Where the database keeps files; null for its hosts' own disks.";
      inherit connect;
    }) { } "The components: the release's by name, and each other a flake input's.";

    accounts = option (types.attrsOf (types.attrsOf types.attrs)) { } "Each vendor's accounts.";
  };
}
