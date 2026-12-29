# Tests the widgets of `example/` in the browsers of Playwright.
{ self, pkgs }:
let
  platform = pkgs.stdenv.hostPlatform.system;
  widget = name: (import ../../example/${name}/flake.nix).outputs { locket = self; };
  files = pkgs.symlinkJoin {
    name = "widgets";
    paths = map (it: it.packages.${platform}.browser) [
      (widget "forecast")
      (widget "simulation")
      (self.lib.mkApp { src = ./browser/faults; })
    ];
  };
in
pkgs.runCommand "browser"
  {
    nativeBuildInputs = [ (pkgs.python3.withPackages (packages: [ packages.playwright ])) ];
    env = {
      FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
      # WebKit draws by OpenGL.
      __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
      PLAYWRIGHT_BROWSERS_PATH = pkgs.playwright-driver.browsers;
      PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
    };
  }
  ''
    export HOME=$TMPDIR
    mkdir $out
    python3 ${./browser/test.py} ${files} $out chromium firefox webkit
  ''
