# One host's system: the generic system plus what the lock says this host is.
# `input` is lock::Input as nix reads it: `spec`, the modules the walk
# resolved, the packages named by leaf convention, the files placed with their
# ownership, their ancestors and, for a sealed one, the blob its ciphertext is
# committed under; the homes that persist and the services this host runs; and
# `topology`, where the cluster's services are, derived from the identity
# cards. Nothing here walks a tree or reads a lock, and lock::digest hashes
# exactly these bytes.
#
# `source` is where this builder found what the input names, and holds nothing
# a build identity may carry. `tree` is the data repo the spec's paths are
# relative to and `blobs` is the cluster's committed sealed blobs. `belmont` is
# this composition's own source, held to the revision the lock declares;
# `unpinned` is that source with no revision, which is what a builder host is
# handed so the generations it builds pin their own lock's belmont.
{
  input,
  source,
}:
let
  inherit (input) spec topology;
  inherit (source)
    tree
    blobs
    belmont
    unpinned
    ;
  src = builtins.getFlake belmont;
  route = import ./route.nix;

  # One store path per thing the input names, read below one of this builder's
  # own roots. The repository itself never enters a closure, so what nix
  # evaluates is what the digest covers: a module and a placed file through
  # their selection's content hash, a sealed blob through its address.
  #
  # The store name is a constant because a store path name refuses a leading
  # period and a placed file's own name may carry one.
  at = root: rel: builtins.path {
    path = root + "/${rel}";
    name = "source";
  };

  # Where a sealed placement's plaintext lands: tmpfs, so no plaintext ever
  # touches the pool and a reboot starts with none. The daemon writes it there
  # and every sealed placement links to it.
  opened = file: "/run/belmont-secrets${file.path}";

  # The selections' fragments, each routed through its class halves.
  selected = map (module: route.classed (import (at tree module))) spec.modules;

  # The leaf convention: a features/ leaf's name is a package.
  packages =
    { pkgs, ... }:
    {
      environment.systemPackages = map (
        name:
        pkgs.${name}
          or (throw "the lock names package `${name}`: pkgs.${name} does not exist under the pinned nixpkgs")
      ) spec.packages;
    };

  # The sealed placements this generation carries: each file's own record with
  # the store path of its ciphertext and where its plaintext lands. The
  # composition names those two keys and nothing else, so the rest of the
  # record is the lock's rendering read straight through and protocol::Sealed
  # reads it back.
  sealed = map (file: file // {
    envelope = at blobs file.blob;
    opened = opened file;
  }) (builtins.filter (file: file ? blob) spec.files);

  # Symlink each placed file to its destination, creating the ancestors owned
  # by the file's owner. A plain file links into the store; a sealed one links
  # into the tmpfs the daemon opens it into, so consumers read one path either
  # way. The plaintext's own owner and mode are the daemon's, because tmpfs is
  # empty at every boot and tmpfiles has run long before the daemon writes it.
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
          file: "L+ ${file.path} - - - - ${if file ? blob then opened file else at tree file.src}"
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
      belmont.sealed = sealed;
    }
    packages
    placed
  ]
  ++ selected
  ++ services;
}
