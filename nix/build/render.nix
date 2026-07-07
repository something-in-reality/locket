# The render floor: the presenter binary, the proof component (a wasm
# component off the workspace's own crates), and the seam check that drives
# one against the other headless.
{ ... }:
{
  perSystem =
    {
      config,
      pkgs,
      lib,
      ...
    }:
    let
      inherit (config.palmBuild) craneLib args;

      # The component build: same workspace, wasm target, componentized by
      # wasm-tools. The guest imports nothing, so no adapter is involved.
      wasmArgs = (builtins.removeAttrs args [ "cargoArtifacts" ]) // {
        pname = "render-clock";
        CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
        cargoExtraArgs = "-p render-clock";
        doCheck = false;
      };
      render-clock = craneLib.buildPackage (
        wasmArgs
        // {
          cargoArtifacts = craneLib.buildDepsOnly wasmArgs;
          nativeBuildInputs = [ pkgs.wasm-tools ];
          installPhaseCommand = ''
            mkdir -p $out/lib
            wasm-tools component new \
              target/wasm32-unknown-unknown/release/render_clock.wasm \
              -o $out/lib/render_clock.wasm
          '';
        }
      );

      render = craneLib.buildPackage (
        args
        // {
          pname = "render";
          cargoExtraArgs = "-p render";
          doCheck = false;
        }
      );

      # winit/softbuffer dlopen the display stack at run time; the wrapper
      # carries it so `nix run .#render-demo` works on a bare NixOS host.
      display-libs = with pkgs; [
        wayland
        libxkbcommon
        xorg.libX11
        xorg.libXcursor
        xorg.libXrandr
        xorg.libXi
      ];
    in
    {
      packages = {
        inherit render render-clock;
        render-demo = pkgs.writeShellApplication {
          name = "render-demo";
          text = ''
            export LD_LIBRARY_PATH=${lib.makeLibraryPath display-libs}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
            exec ${render}/bin/012-render "$@" ${render-clock}/lib/render_clock.wasm
          '';
        };
      };

      checks.render-seam = craneLib.cargoNextest (
        args
        // {
          pname = "render-seam";
          cargoNextestExtraArgs = "--no-tests=pass -p render";
          RENDER_CLOCK_WASM = "${render-clock}/lib/render_clock.wasm";
        }
      );
    };
}
