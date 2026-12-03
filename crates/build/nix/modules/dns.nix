# The types of a `locket.dns`, a NixOS host's and the locket's own: a DNS name, and a record
# with `options` beside its own, of which a host's states `dkim`. `provision` validates each
# record as Cloudflare's API accepts it.
lib:
let
  inherit (lib) mkOption types;
in
rec {
  # A DNS name: labels joined by dots, without a trailing dot.
  domain = types.strMatching "[^.[:space:]]+(\\.[^.[:space:]]+)*";

  record =
    options:
    types.submodule {
      options = {
        type = mkOption {
          type = types.enum [
            "A"
            "AAAA"
            "CNAME"
            "MX"
            "TXT"
          ];
          description = "The record's type.";
        };
        name = mkOption {
          type = types.nullOr domain;
          default = null;
          example = "_dmarc";
          description = "The record's name, relative to the name it is listed under; null for that name itself.";
        };
        content = mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "The record's content: an address, a host name, or a TXT record's text.";
        };
        priority = mkOption {
          type = types.nullOr (types.ints.between 0 65535);
          default = null;
          description = "An MX record's priority.";
        };
        ttl = mkOption {
          type = types.nullOr types.ints.positive;
          default = null;
          example = 3600;
          description = "The record's time to live in seconds: 1, Cloudflare's automatic, or 60 to 86400 (30 to 86400 on an Enterprise zone); null for automatic, and 1 of a proxied record.";
        };
        proxied = mkOption {
          type = types.nullOr types.bool;
          default = null;
          description = "Whether Cloudflare proxies the name, of an A, AAAA or CNAME record; null for not proxied.";
        };
      }
      // options;
    };
}
