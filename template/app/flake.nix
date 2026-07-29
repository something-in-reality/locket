{
  description = "A 012 app: a function from log events to effects, compiled to a wasm component.";

  # belmont supplies buildApp and pins the toolchain; nixpkgs follows it so the app and the plane never
  # drift. The scaffolder repoints `belmont` at the pinned rev the cluster deploys.
  inputs = {
    belmont.url = "github:012-dev/belmont";
    nixpkgs.follows = "belmont/nixpkgs";
  };

  outputs =
    {
      self,
      belmont,
      nixpkgs,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      app =
        system:
        belmont.lib.buildApp {
          inherit system;
          src = ./.;
        };
    in
    {
      packages = forAllSystems (system: {
        default = (app system).component;
        component = (app system).component;
      });

      # `nix flake check`: fmt, clippy, the component build, `wasm-tools validate` of the world, and
      # fixture-replay (belmont's belmont-replay over tests/fixtures, ephemeral postgres included).
      checks = forAllSystems (system: (app system).checks);
    };
}
