# lib.outputs: the outputs of a locket's flake, whose `flake.nix` `build` writes with
# `outputs = inputs: inputs.locket.lib.outputs inputs;`. The flake's tree holds `infrastructure`,
# the reference to the declaration tree, `locket`, the locket's configuration, and `hosts/` and
# `bases/`, each file a configuration as TOML. `hosts` and `bases` hold the system of each file,
# which lib.compose composes over the declaration tree, the flake's inputs and the systems of its
# directory, of which a darwin host reads its guests'; `locket` holds what lib.locket evaluates
# of the locket's configuration. Evaluating an attribute of a tree pinned by its NAR hash is
# answered by nix's evaluation cache once nix has evaluated it.
{ self }:
inputs:
let
  infrastructure = builtins.fetchTree (builtins.readFile "${inputs.self}/infrastructure");
  read = file: builtins.fromTOML (builtins.readFile file);
  systems =
    directory:
    let
      composed = builtins.mapAttrs (
        name: _:
        self.lib.compose {
          configuration = read "${directory}/${name}";
          inherit infrastructure;
          inputs = removeAttrs inputs [ "self" ];
          systems = composed;
        }
      ) (builtins.readDir directory);
    in
    composed;
in
{
  hosts = systems "${inputs.self}/hosts";
  bases = systems "${inputs.self}/bases";
  locket = self.lib.locket {
    configuration = read "${inputs.self}/locket";
    inherit infrastructure;
    inputs = removeAttrs inputs [ "self" ];
  };
}
