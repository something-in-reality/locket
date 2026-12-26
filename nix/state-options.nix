# The options of the state of a host, on NixOS and macOS.
{ lib, ... }:
let
  list =
    description:
    lib.mkOption {
      inherit description;
      type = lib.types.listOf lib.types.str;
      default = [ ];
    };
in
{
  options.locket.state = list "The directories that the configuration and the log can't reproduce. The backup contains them.";
  options.locket.exclude = list "The patterns of restic for files in these directories that the backup does not contain.";
}
