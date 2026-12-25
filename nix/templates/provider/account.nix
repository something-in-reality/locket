# A desk of Paper, `accounts.paper.<desk>`.
{ config, lib, ... }:
{
  options.sheets = lib.mkOption {
    type = lib.types.attrsOf lib.types.str;
    default = { };
    example.greeting = "hello";
    description = "The text of each sheet on the desk, by the sheet's name.";
  };

  # What the options mean: each resource by its name, with its settings, which the provider alone reads.
  config.resources = lib.mapAttrs' (name: lib.nameValuePair "sheet ${name}") config.sheets;
}
