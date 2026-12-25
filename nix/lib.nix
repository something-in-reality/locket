# lib.outputs: a locket's directory as its flake's outputs: each host's system; the command `locket`, for
# `nix run .#locket`, and each Linux platform's image; and each locket, as the command reads it.
#
# The directory holds the file of one locket, `locket.nix`, or one of each, `chain/<name>.nix`, or both,
# evaluated with nix/options; and what they share: the modules that their hosts list and
# `users/<user>/` (module.nix), and the folders of their accounts. The system of a host of `locket.nix` is named `<host>`, and that of any other
# locket `<locket>/<host>`.
{ self, platforms }:
inputs:
let
  inherit (self.inputs.nixpkgs) lib;

  directory = "${inputs.self}";

  # Each locket, by its name.
  lockets =
    let
      chain = "${directory}/chain";
      chained = lib.filter (lib.hasSuffix ".nix") (
        lib.attrNames (lib.optionalAttrs (builtins.pathExists chain) (builtins.readDir chain))
      );
      evaluated = import ./locket.nix {
        inherit
          self
          platforms
          inputs
          directory
          ;
      };
      each = map evaluated (
        lib.optional (builtins.pathExists "${directory}/locket.nix") "locket.nix"
        ++ map (file: "chain/${file}") chained
      );
      # Refuses two lockets of one name, and an account that two of them configure, where each would undo what
      # the other does.
      one =
        what: names:
        let
          twice = lib.filterAttrs (_: files: lib.length files > 1) (lib.zipAttrs names);
          shown = name: files: "${what} `${name}` is in `${lib.concatStringsSep "` and `" files}`";
        in
        lib.throwIf (twice != { }) (lib.concatLines (lib.mapAttrsToList shown twice));
      accounts =
        locket:
        lib.concatMapAttrs (
          provider: lib.mapAttrs' (account: _: lib.nameValuePair "${provider} ${account}" locket.file)
        ) locket.accounts;
    in
    if each == [ ] then
      throw "the directory has neither `locket.nix` nor `chain/<name>.nix`"
    else
      one "locket" (map (locket: { ${locket.name} = locket.file; }) each) (
        one "account" (map accounts each) (
          lib.listToAttrs (map (locket: lib.nameValuePair locket.name locket) each)
        )
      );

  configurations =
    class:
    lib.concatMapAttrs (
      name: locket:
      lib.mapAttrs' (
        host: lib.nameValuePair (if locket.file == "locket.nix" then host else "${name}/${host}")
      ) (locket.configurations class)
    ) lockets;

  # A Linux platform's image.
  image = import ./image.nix { inherit self; };

  # Each sealed file that a locket of the directory reads.
  sealed = lib.unique (lib.concatMap (locket: locket.sealed) (lib.attrValues lockets));

  # Each locket as the command reads it on `system`: a derivation of its JSON, whose `value` that is, and whose
  # `locket` is the part that needs no host's system.
  read =
    system:
    lib.mapAttrs (
      _: locket:
      let
        value = locket.printed // {
          inherit sealed;
        };
        derivations = lib.mapAttrsToList (_: host: host.system.derivation) value.hosts;
      in
      written system value derivations
      // {
        inherit value;
        locket = written system value.locket [ ];
      }
    ) lockets;

  # A file of `value` as JSON, which the shell of `system` itself writes. It is a derivation because nix remembers
  # what one evaluates to for as long as no file of the flake changes, and of no other value. It refers to
  # `derivations`, which are in the store with it, and to nothing else that `value` names, so none of that is built.
  written =
    system: value: derivations:
    let
      json = builtins.unsafeDiscardStringContext (builtins.toJSON value);
      refer = derivation: lib.addContextFrom (builtins.unsafeDiscardOutputDependency derivation);
      file = builtins.toFile "locket.json" (lib.foldr refer json derivations);
    in
    derivation {
      name = "locket.json";
      inherit system;
      builder = "/bin/sh";
      args = [
        "-c"
        ''read -r json < ${file}; printf %s "$json" > $out''
      ];
      allowSubstitutes = false;
      preferLocalBuild = true;
    };

  # The one of `each` where the directory has one locket.
  alone =
    each:
    let
      names = lib.attrNames each;
    in
    if lib.length names == 1 then
      each.${lib.head names}
    else
      throw "the directory has the lockets `${lib.concatStringsSep "`, `" names}`: name one, as in `locket diff ${lib.head names}`";

  # What a command of an earlier release evaluates of each locket: a format that is no release's, so it says that
  # the files lock another release.
  earlier = lib.mapAttrs (_: _: { format = null; }) lockets;
in
{
  nixosConfigurations = configurations "nixos";
  darwinConfigurations = configurations "darwin";
  packages = lib.genAttrs platforms (
    system:
    {
      locket = self.packages.${system}.default;
    }
    // lib.optionalAttrs (lib.hasSuffix "-linux" system) { image = image system; }
  );
  # What the command builds: `lockets.<name>`, and `printed`, the directory's one.
  legacyPackages = lib.genAttrs platforms (system: rec {
    lockets = read system;
    printed = alone lockets;
  });
  lockets = earlier;
  locket = alone earlier;
}
