# __NAME__ — a 012 application: a wasm component on the palm template.
# The shape (toolchain, component build, checks, formatting) comes from
# palm's flakeModules.app; this file declares only what is __NAME__'s own.
{
  description = "__NAME__ — a 012 application";

  inputs = {
    palm.url = "git+file:///home/dyl/palm";
    nixpkgs.follows = "palm/nixpkgs";
    flake-parts.follows = "palm/flake-parts";
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "aarch64-linux"
        "x86_64-linux"
        "aarch64-darwin"
      ];

      imports = [ inputs.palm.flakeModules.app ];

      perSystem.app012.name = "__NAME__";
    };
}
