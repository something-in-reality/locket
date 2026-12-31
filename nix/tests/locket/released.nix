# The commands of Nix for the program of the last release: `nix` evaluates and builds nothing, but prints what `outputs.json`
# in the directory of the flake has, and everything is built.
{
  config,
  lib,
  pkgs,
  ...
}:
{
  # The image has the program of the last release, but the services of this one.
  systemd.services = lib.genAttrs [ "locket" "locket-connected" ] (_: {
    path = [ config.nix.package ];
  });
  environment.systemPackages = [
    (lib.hiPrio (
      pkgs.writeShellScriptBin "nix" ''
        printed() { ${lib.getExe pkgs.jq} --raw-output "$1" outputs.json; }
        case "$*" in
          "eval --json .#"*) printed ".''${3#.#}" ;;
          # The default package of the flake.
          "run . -- "*) shift 3; exec "$(printed .program.path)/bin/locket" "$@" ;;
          # Without arguments, it would build the default package.
          "build --no-link "*) ;;
          *) echo "error: nix $*" >&2; exit 1 ;;
        esac
      ''
    ))
  ];
}
