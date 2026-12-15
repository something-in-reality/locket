# A bucket of Google Cloud, `bucket.google-cloud`: a bucket in a project of
# `accounts/google-cloud/`.
{ lib, ... }:
let
  inherit (lib) mkOption types;
in
{
  options = {
    account = mkOption {
      type = types.str;
      example = "acme";
      description = "The project the bucket is created in, `accounts/google-cloud/<account>.toml`.";
    };

    bucket = mkOption {
      type = types.str;
      example = "bodies";
      description = "The bucket's name in the locket.";
    };
  };
}
