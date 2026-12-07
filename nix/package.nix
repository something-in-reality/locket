# The Cargo workspace through crane, on the toolchain rust-toolchain.toml names: the `workspace`
# build that checks.nix and dev.nix take their crane library and arguments from, with `binary`,
# a workspace member's binary as a package; and on a Mac the launcher launchd runs as the daemon
# `locket`.
{ inputs, ... }:
{
  perSystem =
    {
      lib,
      pkgs,
      system,
      ...
    }:
    let
      toolchain =
        pkgs: (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile ../rust-toolchain.toml;
      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;
      inherit (pkgs.stdenv) hostPlatform;

      # The release version, the workspace's, which `LOCKET_VERSION` gives `identity::VERSION`.
      version = (lib.importTOML ../Cargo.toml).workspace.package.version;

      # The workspace's Cargo sources, the fixtures its tests read, and the compiler messages its
      # compile-fail tests expect.
      src = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          (craneLib.fileset.commonCargoSources ../.)
          (lib.fileset.fileFilter (file: file.hasExt "stderr") ../core)
          ../core/nix/tests
          ../core/declaration/tests
          ../core/build/tests
          ../modules/runner/wit
          ../modules/runner/template
        ];
      };

      # The component of the flake `flake`, evaluated with locket's inputs.
      component = flake: "${((import flake).outputs inputs).packages.${system}.default}/component.wasm";
      # The components the runner's tests load, read at compile time: the app template, which
      # `locket new app` writes, and the runner's test app.
      appsEnv = {
        LOCKET_RUNNER_TEMPLATE = component ../modules/runner/template/flake.nix;
        LOCKET_RUNNER_APP = component ../modules/runner/tests/app/flake.nix;
      };

      # The OpenSSH sshd locket runs: built with its configuration directory in the store, where
      # `pkgs.openssh` reads /etc/ssh. The `ssh` crate names it at compile time, so
      # it is in the closure of every build that links it.
      openssh = pkgs.opensshPackages.openssh;

      commonArgs = {
        inherit src;
        strictDeps = true;
        env = {
          LOCKET_OPENSSH = openssh;
          # aws-lc-sys, the AWS-LC of russh's ciphers, builds from its own source with the C compiler,
          # with no probe for a libcrypto on the machine.
          AWS_LC_SYS_USE_SYSTEM = "0";
        };
        # libsystemd, whose sd-journal a NixOS host's process reads the journal through, found by
        # pkg-config; a Mac has no journal.
        nativeBuildInputs = lib.optionals hostPlatform.isLinux [ pkgs.pkg-config ];
        buildInputs = lib.optionals hostPlatform.isLinux [ pkgs.systemdLibs ];
      };
      # The dependencies, built once as the package links them and once with the features the
      # tests add.
      args = commonArgs // {
        cargoArtifacts = craneLib.buildDepsOnly (
          commonArgs
          // {
            buildPhaseCargoCommand = "cargoWithProfile build --locked";
          }
        );
      };

      # The workspace member `pname`'s binary, with `env` in its build environment; for `locket`,
      # also its bash, fish and zsh completions, which it prints under `COMPLETE=<shell>`. `locket` takes
      # `LOCKET_SOURCE = "path:${inputs.self}"`, the input `locket` of every flake it derives.
      binary =
        pname: env:
        craneLib.buildPackage (
          args
          // {
            inherit pname version;
            env = args.env // env // { LOCKET_VERSION = version; };
            cargoExtraArgs = "--bin ${pname}";
            doCheck = false;
            nativeBuildInputs = args.nativeBuildInputs ++ [ pkgs.installShellFiles ];
            postInstall =
              lib.optionalString (pname == "locket" && pkgs.stdenv.buildPlatform.canExecute hostPlatform)
                ''
                  installShellCompletion --cmd ${pname} \
                    --bash <(COMPLETE=bash $out/bin/${pname}) \
                    --fish <(COMPLETE=fish $out/bin/${pname}) \
                    --zsh <(COMPLETE=zsh $out/bin/${pname})
                '';
            meta = {
              mainProgram = pname;
              description = "Run your machines and accounts";
              homepage = "https://github.com/something-in-reality/locket";
              license = lib.licenses.mit;
              platforms = lib.platforms.linux ++ lib.platforms.darwin;
            };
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
          binary
          appsEnv
          ;
      };

      packages = rec {
        # The operator's program, whose source is the input `locket` of every flake it derives.
        locket = binary "locket" { LOCKET_SOURCE = "path:${inputs.self}"; };
        default = locket;
        # A host's daemon, and the core's unit `builder`, which the core's NixOS modules run.
        locket-daemon = binary "locket-daemon" { };
        locket-builder = binary "locket-builder" { };
        locket-gateway = binary "locket-gateway" { };
        # The accounts module's signer of a bucket's tokens, which writes the file of the credential
        # its NixOS module places.
        locket-token = binary "locket-token" { };
        # The module `runner`'s unit, which its NixOS module runs.
        locket-runner = craneLib.buildPackage (
          args
          // {
            pname = "locket-runner";
            inherit version;
            cargoExtraArgs = "-p runner --bin locket-runner";
            doCheck = false;
            meta.mainProgram = "locket-runner";
          }
        );
      }
      // lib.optionalAttrs hostPlatform.isDarwin {
        # The launcher, `bin/Locket`, its one file built by `launcher-nixpkgs`'s rustc alone, so
        # neither its store path nor its bytes change with the locket's nixpkgs or with locket.
        launcher =
          let
            launcherPkgs = inputs.launcher-nixpkgs.legacyPackages.${system};
          in
          launcherPkgs.runCommandCC "locket-launcher"
            {
              nativeBuildInputs = [ launcherPkgs.rustc ];
              meta.mainProgram = "Locket";
            }
            ''
              mkdir -p $out/bin
              rustc --edition 2024 -C opt-level=2 -C strip=symbols -o $out/bin/Locket \
                ${../bin/launcher/src/main.rs}
            '';
      };
    };
}
