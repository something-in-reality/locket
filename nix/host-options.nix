# What the modules of a host state for `locket`, on NixOS and nix-darwin.
{ config, lib, ... }:
let
  inherit (config.services.locket) users;
  home = user: config.users.users.${user}.home;

  # The users of a definition in `file`: the one whose module this is, or all.
  usersOf =
    file:
    let
      isOf = user: lib.hasInfix "/users/${user}/" file || lib.hasSuffix "/users/${user}.nix" file;
      owners = lib.filter isOf users;
    in
    if owners == [ ] then users else owners;

  paths = lib.types.listOf (lib.types.strMatching "~?(/[^/]+)+") // {
    merge =
      _: definitions:
      lib.unique (
        lib.concatMap (
          { file, value }:
          lib.concatMap (
            path:
            if lib.hasPrefix "~" path then
              map (user: home user + lib.removePrefix "~" path) (usersOf (toString file))
            else
              [ path ]
          ) value
        ) definitions
      );
  };
in
{
  options.services.locket = {
    secrets = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            owner = lib.mkOption {
              type = lib.types.str;
              default = "root";
              description = "The user who can read the secret.";
            };
            generated = lib.mkOption {
              type = lib.types.nullOr lib.types.ints.unsigned;
              default = null;
              description = "Derives the value from the root key and this number.";
            };
            file = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              internal = true;
            };
            credential = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              internal = true;
            };
          };
        }
      );
      default = { };
      example."mail/admin".generated = 1;
      description = "The secrets of this host, by their paths below `/run/secrets`.";
      # With one source for each value, as `locket` reads it.
      apply = lib.mapAttrs (
        name: secret:
        let
          set = lib.filterAttrs (_: value: value != null) secret;
        in
        if lib.length (lib.attrNames set) != 2 then
          throw "secret `${name}`: seal its file, or set `generated`, and not both"
        else
          set
      );
    };
    addresses = lib.mkOption {
      # As `locket` reads it.
      type = lib.types.attrsOf (
        lib.types.coercedTo lib.types.port (port: { inherit port; }) (
          lib.types.attrTag {
            port = lib.mkOption {
              type = lib.types.port;
              description = "The port of a service that answers HTTP.";
            };
            tls = lib.mkOption {
              type = lib.types.port;
              description = ''
                The port of a service that has its own certificate. Its address is a public name without a path. Every
                connection begins with a header of the PROXY protocol, version 2, with the address of the visitor. The
                service must accept it at this port, and only from 127.0.0.1. For a service that can't read it, use
                `port`, and the host makes the certificate.
              '';
            };
          }
        )
      );
      default = { };
      example = {
        "photos.example.org" = 2342;
        "mail.example.org".tls = 8443;
      };
      description = ''
        The addresses of the services of this host, and their ports at the loopback address. They are reached like the
        addresses of apps. A service answers HTTP, or it has its own certificate and receives the connections with TLS
        for its name as they are, after a header of the PROXY protocol.
      '';
    };
    records = lib.mkOption {
      type = lib.types.listOf (lib.types.attrsOf lib.types.anything);
      default = [ ];
      description = "The DNS records of the services, with the fields of Cloudflare's API. One without a `type` has the addresses of the public hosts.";
    };
    state = lib.mkOption {
      type = paths;
      default = [ ];
      example = [
        "~/notes"
        "/srv/photos"
      ];
      description = ''
        The directories that the configuration and the log can't reproduce. The backup contains them, and a host with
        `nixosModules.disk` keeps nothing else. `~/<path>` is in the home of each user of the host, or of the user in
        whose module it is. The `StateDirectory` of a service is one without being named.
      '';
    };
    users = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      internal = true;
      description = "The users of the host.";
    };
  };

  # The secrets as `locket host secrets` reads them. A system with another secret is another system.
  config.environment.etc."locket/secrets.json".text = builtins.toJSON config.services.locket.secrets;
}
