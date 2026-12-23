# The options of a host of either class, which nixos.nix and darwin.nix import: `services.locket`,
# the kernel's service, and `locket.*`, through which a module tells locket what it keeps and what it
# serves. Each option's description is its reference (`nix build .#options`).
# lib.outputs sets `services.locket.enable` and the options the locket's file configures. A system
# of a locket installs its host file at /etc/locket/host.toml.
{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkOption types;

  # `ports`, each of whose keys is a port's number, of the hostname `name`; refused otherwise.
  numbered =
    name: ports:
    let
      unnumbered = lib.filter (
        port: builtins.match "0|[1-9][0-9]*" port == null || !types.port.check (lib.toInt port)
      ) (lib.attrNames ports);
    in
    if unnumbered == [ ] then
      ports
    else
      throw "`locket.serve.\"${name}\".tcp`: expected a port's number, found `${lib.head unnumbered}`";

  forward = types.submodule {
    options = {
      port = mkOption {
        type = types.port;
        example = 1993;
        description = "The port of the host's loopback address the connection is forwarded to.";
      };
      tls = mkOption {
        type = types.enum [
          "terminate"
          "passthrough"
          "raw"
        ];
        default = "terminate";
        description = "Where TLS ends: `terminate` at the proxy, which forwards the plaintext; `passthrough` at the host's software, the proxy choosing it by the ClientHello's server name; `raw` at the host's software, which starts TLS itself (SMTP's or IMAP's `STARTTLS`), the proxy reading nothing, the port's only hostname.";
      };
      proxy = mkOption {
        type = types.bool;
        default = false;
        description = "Whether the connection begins with a PROXY protocol version 2 header, which has the client's address, and, where the proxy ends TLS, its version: only for software that reads one.";
      };
    };
  };

  # The path of the certificate's file `file` of the hostname `name`, which `description` says.
  certificate =
    name: file: description:
    mkOption {
      type = types.str;
      readOnly = true;
      default = "${config.services.locket.stateDirectory}/proxy/certificates/${name}/${file}";
      defaultText = lib.literalExpression "\"\${config.services.locket.stateDirectory}/proxy/certificates/<hostname>/${file}\"";
      inherit description;
    };
in
{
  options.services.locket = {
    enable = lib.mkEnableOption "locket's kernel, `locketd`";

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "inputs.locket.packages.\${pkgs.stdenv.hostPlatform.system}.default";
      description = "The package of `locketd`, `locket` and the release's components.";
    };

    port = mkOption {
      type = types.port;
      default = 23566;
      description = "The UDP port the host's endpoint binds.";
    };

    credential = mkOption {
      type = types.externalPath;
      defaultText = lib.literalMD "`/loader/credentials/locket.cred` on the ESP on NixOS, `/Library/Application Support/locket/locket` on a Mac";
      description = "The path of the host's credential, which `locket key credential` writes, or the provider that creates the machine.";
    };

    stateDirectory = mkOption {
      type = types.str;
      readOnly = true;
      description = "The kernel's state directory, which holds each component's own directory.";
    };
  };

  options.locket = {
    users = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "The host's users, as its `hosts.<host>.users` configures them.";
    };

    name = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The locket's name, as its file's `name` configures it.";
    };

    relay = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "The hostname the locket's relay is served at, as its file's `relay` configures it.";
    };

    state = mkOption {
      type = types.listOf (types.strMatching "(~[a-z0-9_-]*)?(/[^/]+)+");
      default = [ ];
      example = [
        "~/.mozilla"
        "/var/lib/samba"
      ];
      description = "The folders that outlive a restart of a NixOS host, whose root is empty at each start: `~/<path>` in the home of each user of the host, `~<user>/<path>` in one user's, and `/<path>` elsewhere. The `StateDirectory` of a service is kept without being named. `~/.cache` is on the disk too. A Mac keeps everything.";
    };

    kept = mkOption {
      type = types.listOf types.str;
      internal = true;
      description = "Each folder that outlives a restart, by its path: those of `locket.state` and, on NixOS, the `StateDirectory` of each service.";
    };

    serve = mkOption {
      type = types.attrsOf (
        types.submodule (
          { name, ... }:
          {
            options = {
              tcp = mkOption {
                type = types.attrsOf (types.coercedTo types.port (port: { inherit port; }) forward);
                apply = numbered name;
                default = { };
                example = {
                  "443" = 8080;
                  "25" = {
                    port = 25;
                    tls = "raw";
                  };
                };
                description = "Each public port the proxy serves the hostname on, with how it forwards it to the host; a number `<port>` alone is `{ port = <port>; }`.";
              };
              certificate = {
                chain =
                  certificate name "chain.pem"
                    "The hostname's certificate and its issuers, as PEM, root's, which `proxy` writes after the key each time the certificate is renewed.";
                key =
                  certificate name "key.pem"
                    "The certificate's private key, PKCS #8 in PEM, root's alone, derived from the locket's key.";
              };
            };
          }
        )
      );
      default = { };
      example = {
        "example.org".tcp."443" = 8080;
      };
      description = "The hostnames the host's modules serve through the proxy, by hostname: each has its address records and its certificate.";
    };

    records = mkOption {
      type = types.attrsOf (
        types.submodule {
          options =
            lib.genAttrs
              [
                "A"
                "AAAA"
                "CNAME"
                "MX"
                "TXT"
              ]
              (
                type:
                mkOption {
                  type = types.listOf types.str;
                  default = [ ];
                  description = "The hostname's `${type}` records, each its data in the type's presentation format.";
                }
              );
        }
      );
      default = { };
      example = {
        "example.org".MX = [ "10 mail.example.org" ];
      };
      description = "The DNS records of the host's modules by hostname and type, beside the address records of what it serves.";
    };

    buckets = mkOption {
      type = types.attrsOf (
        types.submodule (
          { name, ... }:
          {
            options = {
              vendor = mkOption {
                type = types.str;
                example = "google-cloud";
                description = "The provider that creates the bucket, of `accounts`.";
              };
              account = mkOption {
                type = types.str;
                example = "acme";
                description = "The account of the provider it is created in, of `accounts.<provider>`.";
              };
              directory = mkOption {
                type = types.str;
                readOnly = true;
                default = "/run/secrets/buckets/${name}";
                defaultText = lib.literalExpression ''"/run/secrets/buckets/<name>"'';
                description = "Where `nixos` or `nix-darwin` places the bucket's access: `environment`, `url`, the provider's files, and `token`; and `password`, 64 hexadecimal digits derived from the locket's key, the host's name and the bucket's, which `locket key secret <host> <name>` prints.";
              };
            };
          }
        )
      );
      default = { };
      example = {
        backup = {
          vendor = "google-cloud";
          account = "acme";
        };
      };
      description = "The buckets the host's services write, by name.";
    };

    sealed = mkOption {
      type = types.attrsOf types.str;
      default = { };
      internal = true;
      description = "Each sealed file of the host's modules, a path in the locket's directory, by the path below /run/secrets where `nixos` or `nix-darwin` opens it.";
    };
  };

  config = lib.mkIf config.services.locket.enable {
    locket.kept = lib.concatMap (
      folder:
      let
        named = builtins.match "~([^/]*)/(.+)" folder;
        user = lib.head named;
        users = if user == "" then config.locket.users else [ user ];
      in
      if named == null then
        [ folder ]
      else
        map (user: "${config.users.users.${user}.home}/${lib.last named}") users
    ) config.locket.state;

    # The command calls the host's own `locketd`, so its version is the kernel's.
    environment.systemPackages = lib.mkIf (config.locket.users != [ ]) [
      config.services.locket.package
    ];

    environment.etc = lib.mkIf (config.locket.name != null) {
      "locket/host.toml".source = (pkgs.formats.toml { }).generate "host.toml" (
        {
          locket = config.locket.name;
          host = config.networking.hostName;
        }
        // lib.optionalAttrs (config.locket.relay != null) { inherit (config.locket) relay; }
      );
    };
  };
}
