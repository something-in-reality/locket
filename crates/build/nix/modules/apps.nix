# The apps a host runs. locket.apps holds each app the host's `apps` names, with its `domain` and
# `inputs`; locket.running is what the host's process reads of them, composed into
# locket.process as `apps` (protocol::process::App): each with its component, `component.wasm`
# of the package `packages.<system>.default` its flake input `app-<app>` builds for the host's
# platform, which the host's system builds and its closure holds.
{
  config,
  lib,
  pkgs,
  inputs,
  ...
}:
let
  inherit (lib) mkOption types;
  inherit (pkgs.stdenv.hostPlatform) system;

  # The component of app `name`, as its flake's package for the host's platform holds it.
  component =
    name:
    let
      package =
        inputs."app-${name}".packages.${system}.default
          or (throw "missing package `packages.${system}.default` of app `${name}`\nhelp: an app's flake builds its component as its default package, as `locket new app` writes it");
    in
    "${package}/component.wasm";
in
{
  options.locket.running = mkOption {
    type = types.attrsOf types.anything;
    readOnly = true;
    internal = true;
    description = "What the host's process reads of its apps: each app of `locket.apps` with its `component`.";
  };

  config.locket.running = lib.mapAttrs (
    name: app: app // { component = component name; }
  ) config.locket.apps;
}
