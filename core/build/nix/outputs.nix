# lib.outputs: the outputs of a locket's flake, whose `flake.nix` `build` writes with
# `outputs = inputs: inputs.locket.lib.outputs inputs;`. The flake's tree holds `infrastructure`,
# the reference to the declaration tree, and `hosts/`, each file a host's configuration as TOML.
# `hosts` holds the system of each file, which lib.compose composes with every module of locket's
# own `modules/`; `images`, locket's base image of each platform it publishes one of.
{ self }:
inputs:
let
  infrastructure = builtins.fetchTree (builtins.readFile "${inputs.self}/infrastructure");
  read = file: builtins.fromTOML (builtins.readFile file);
  flakeInputs = removeAttrs inputs [ "self" ];
  modules = self.lib.modules "${self}/modules";
  hosts =
    let
      composed = builtins.mapAttrs (
        name: _:
        self.lib.compose {
          configuration = read "${inputs.self}/hosts/${name}";
          inherit infrastructure modules;
          inputs = flakeInputs;
          systems = composed;
        }
      ) (builtins.readDir "${inputs.self}/hosts");
    in
    composed;
in
{
  inherit hosts;
  inherit (self) images;
}
