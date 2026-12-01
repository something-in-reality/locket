# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names: the package, and
# the `workspace` build that checks.nix and dev.nix take their crane library and arguments from.
{ inputs, self, ... }:
{
  perSystem =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      toolchain =
        pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ../rust-toolchain.toml;
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;
      inherit (pkgs.stdenv) hostPlatform;

      # The release version. Cargo's is `0.0.0`, so a release leaves the lock and the manifests, and
      # with them the dependency build, as they were.
      version = "0.68.0";

      # The workspace's Cargo sources, the fixtures its tests read, and the compiler messages its
      # compile-fail tests expect.
      src = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          (craneLib.fileset.commonCargoSources ../.)
          (lib.fileset.fileFilter (file: file.hasExt "stderr") ../crates)
          ./schema.nix
          ../crates/nix/tests
          ../crates/build/tests
          ../crates/declaration/tests
          ../tests/cluster
        ];
      };
      # The OpenSSH belmont runs, `ssh` and `sshd`: built with its configuration directory in the
      # store, where `pkgs.openssh` reads /etc/ssh. The `ssh` crate names it at compile time, so
      # it is in the closure of every build that links it.
      openssh = pkgs.opensshPackages.openssh;

      commonArgs = {
        inherit src;
        strictDeps = true;
        env.BELMONT_OPENSSH = openssh;
      };
      args = commonArgs // {
        cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      };

      # The workspace member `pname`'s binary, with `env` in its build environment and `passthru`
      # beside it, and its bash, fish and zsh completions, which the binary prints under
      # `COMPLETE=<shell>`.
      binary =
        pname: env: passthru:
        craneLib.buildPackage (
          args
          // {
            inherit pname version passthru;
            env = args.env // env // { BELMONT_VERSION = version; };
            cargoExtraArgs = "-p ${pname}";
            doCheck = false;
            nativeBuildInputs = [ pkgs.installShellFiles ];
            postInstall = lib.optionalString (pkgs.stdenv.buildPlatform.canExecute hostPlatform) ''
              installShellCompletion --cmd ${pname} \
                --bash <(COMPLETE=bash $out/bin/${pname}) \
                --fish <(COMPLETE=fish $out/bin/${pname}) \
                --zsh <(COMPLETE=zsh $out/bin/${pname})
            '';
            meta = {
              mainProgram = pname;
              description = "Run your NixOS machines, your Mac and your service accounts from one declared directory";
              homepage = "https://github.com/something-in-reality/belmont";
              license = lib.licenses.mit;
              platforms = lib.platforms.linux ++ lib.platforms.darwin;
            };
          }
        );

      # The package's NixOS tests, in `passthru.tests` as nixpkgs holds a package's: outside the
      # checks, each built by name.
      tests = lib.optionalAttrs (hostPlatform.isLinux) (
        let
          cluster =
            emulated:
            import ./tests/cluster.nix {
              inherit
                self
                inputs
                pkgs
                emulated
                ;
              belmont = binary "belmont" { } { };
            };
        in
        {
          cluster = cluster false;
          # The same test with every guest emulated, for a machine whose KVM is slower than that.
          cluster-emulated = cluster true;
        }
      );
    in
    {
      _module.args.workspace = {
        inherit
          craneLib
          commonArgs
          args
          openssh
          ;
      };

      packages = {
        default = config.packages.belmont;
        # The `belmont` command.
        belmont = binary "belmont" { } { inherit tests; };
      };
    };
}
