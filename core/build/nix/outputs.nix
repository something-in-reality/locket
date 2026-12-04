# lib.outputs: the outputs of a locket's flake, whose `flake.nix` `build` writes with
# `outputs = inputs: inputs.locket.lib.outputs inputs;`. The flake's tree holds `infrastructure`,
# the reference to the declaration tree, and `hosts/` and `bases/`, each file a host's
# configuration as TOML. `hosts` and `bases` hold the system of each file, which lib.compose
# composes with every module of locket's own `modules/`.
{ self }:
inputs:
let
  infrastructure = builtins.fetchTree (builtins.readFile "${inputs.self}/infrastructure");
  read = file: builtins.fromTOML (builtins.readFile file);
  flakeInputs = removeAttrs inputs [ "self" ];
  modules = self.lib.modules "${self}/modules";
  systems =
    directory:
    let
      composed = builtins.mapAttrs (
        name: _:
        self.lib.compose {
          configuration = read "${directory}/${name}";
          inherit infrastructure modules;
          inputs = flakeInputs;
          systems = composed;
        }
      ) (builtins.readDir directory);
    in
    composed;
in
{
  hosts = systems "${inputs.self}/hosts";
  bases = systems "${inputs.self}/bases";
}
