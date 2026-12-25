# `packages.<system>.options`: the reference of a locket's file and of the `services.locket` and
# `locket` options a host's modules set, as markdown.
{ self, config, ... }:
{
  perSystem =
    { lib, pkgs, ... }:
    let
      inherit ((lib.importTOML ../Cargo.toml).workspace.package) repository;

      # The markdown of `options`, each declaration linked to its file in the repository.
      reference =
        options:
        (pkgs.nixosOptionsDoc {
          inherit options;
          transformOptions =
            option:
            option
            // {
              declarations = map (
                declaration:
                let
                  path = lib.removePrefix "${self}/" (toString declaration);
                in
                {
                  name = path;
                  url = "${repository}/blob/main/${path}";
                }
              ) option.declarations;
            };
        }).optionsCommonMark;

      file =
        removeAttrs
          (lib.evalModules {
            specialArgs = {
              platforms = config.systems;
              inputs = { };
            };
            modules = [ ./options ];
          }).options
          [ "_module" ];

      host =
        (lib.evalModules {
          modules = [
            (import ./modules/common.nix { inherit self; })
            {
              _module.check = false;
              _module.args.pkgs = pkgs;
            }
          ];
        }).options;
    in
    {
      packages.options = pkgs.runCommand "options.md" { } ''
        {
          echo '# locket.nix'
          echo
          cat ${reference file}
          echo
          echo "# A host's modules"
          echo
          cat ${reference { inherit (host) services locket; }}
        } > $out
      '';
    };
}
