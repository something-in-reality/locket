# One host's system: the generic system plus what the lock says this host is.
# `input` is lock::Input as nix reads it — `spec`, the modules the walk
# resolved, the packages named by leaf convention, the files placed with their
# ownership and ancestors, the homes that persist and the services this host
# runs; and `topology`, where the cluster's services are, derived from the
# identity cards. Nothing here walks a tree or reads a lock, and lock::digest
# hashes exactly these bytes. `tree` is the data repo the spec's paths are
# relative to. `belmont` is this composition's own source, held to the revision
# the lock declares; `unpinned` is that source with no revision, which is what a
# builder host is handed so the generations it builds pin their own lock's
# belmont.
{
  input,
  tree,
  belmont,
  unpinned,
}:
let
  inherit (input) spec topology;
  src = builtins.getFlake belmont;
  route = import ./route.nix;

  # The tree in the store: every module the spec names and every file it
  # places is read from here.
  source = builtins.path {
    path = tree;
    name = "source";
  };

  # The selections' fragments, each routed through its class halves.
  selected = map (module: route.classed (import (source + "/${module}"))) spec.modules;

  # The leaf convention: a features/ leaf's name is a package.
  packages =
    { pkgs, ... }:
    {
      environment.systemPackages = map (
        name:
        pkgs.${name}
          or (throw "the lock names package `${name}` — pkgs.${name} does not exist under the pinned nixpkgs")
      ) spec.packages;
    };

  # Symlink each placed file to its destination, creating the ancestors owned
  # by the file's principal. A plain file links into the pinned tree; a sealed
  # one links into the tmpfs the daemon opens it into, so consumers see one
  # path either way.
  placed =
    { lib, ... }:
    {
      systemd.tmpfiles.rules =
        lib.unique (
          lib.concatMap (
            file: map (dir: "d ${dir.path} ${dir.mode} ${file.owner} ${file.group} -") (file.dirs or [ ])
          ) spec.files
        )
        ++ map (
          file:
          "L+ ${file.path} - - - - ${
            if file.secret or false then "/run/belmont-secrets" + file.path else "${source}/${file.src}"
          }"
        ) spec.files;
    };

  # The service modules this host runs. Placement selects, so each module
  # composes unconditionally and carries no am-I-this-host guard.
  services =
    (if spec.services.log or false then [ (src + "/services/log/nix") ] else [ ])
    ++ (
      if spec.services ? object then
        [
          (src + "/services/object/nix")
          { belmont.object.grace-days = spec.services.object.grace-days; }
        ]
      else
        [ ]
    )
    ++ (
      if spec.services ? builder then
        [
          (src + "/services/builder/nix")
          {
            belmont.builder = {
              inherit (spec.services.builder)
                jobs
                cores
                repo
                systems
                ;
              flake = unpinned;
            };
          }
        ]
      else
        [ ]
    );
in
import ./generic.nix {
  inherit belmont;
  inherit (spec) system nixpkgs;
  modules = [
    {
      networking.hostName = spec.host;
      belmont.persist = spec.persist;
      belmont.topology = topology;
    }
    packages
    placed
  ]
  ++ selected
  ++ services;
}
