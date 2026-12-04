# locket's packages: the Cargo workspace through crane, on the toolchain rust-toolchain.toml
# names, and the `workspace` build that checks.nix and dev.nix take their crane library and
# arguments from; and on a Mac the launcher launchd runs as the daemon `locket`.
{ inputs, ... }:
{
  perSystem =
    {
      config,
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

      # The release version. Cargo's is `0.0.0`, so a release leaves the lock and the manifests, and
      # with them the dependency build, as they were.
      version = "1.0.0";

      # The workspace's Cargo sources, the fixtures its tests read, the compiler messages its
      # compile-fail tests expect, and the app template `locket new app` writes, whose WIT apps
      # are bound by.
      src = lib.fileset.toSource {
        root = ../.;
        fileset = lib.fileset.unions [
          (craneLib.fileset.commonCargoSources ../.)
          (lib.fileset.fileFilter (file: file.hasExt "stderr") ../crates)
          ../crates/nix/tests
          ../crates/build/tests
          ../crates/declaration/tests
          ../crates/app/template
        ];
      };

      # The app template's component, built for `wasm32-wasip3` from its own lock on the toolchain
      # its `rust-toolchain.toml` names, once its logic's tests pass on this system's own target:
      # the component `app`'s and `daemon`'s tests load.
      template =
        let
          templateCrane = (inputs.crane.mkLib pkgs).overrideToolchain (
            pkgs:
            (inputs.rust-overlay.lib.mkRustBin { } pkgs).fromRustupToolchainFile
              ../crates/app/template/rust-toolchain.toml
          );
          templateArgs = {
            src = lib.fileset.toSource {
              root = ../crates/app/template;
              fileset = lib.fileset.unions [
                (templateCrane.fileset.commonCargoSources ../crates/app/template)
                ../crates/app/template/src/index.html
                ../crates/app/template/wit
              ];
            };
            strictDeps = true;
            CARGO_BUILD_TARGET = "wasm32-wasip3";
          };
          native = "--target ${hostPlatform.rust.rustcTarget}";
        in
        templateCrane.buildPackage (
          templateArgs
          // {
            cargoArtifacts = templateCrane.buildDepsOnly templateArgs;
            checkPhaseCargoCommand = "cargoWithProfile test --locked ${native}";
            installPhaseCommand = ''
              install -D target/wasm32-wasip3/release/component.wasm $out/component.wasm
            '';
          }
        );
      # The template's component's path, as `app`'s and `daemon`'s tests read it at compile time.
      componentEnv.LOCKET_TEMPLATE_COMPONENT = "${template}/component.wasm";
      # The OpenSSH sshd locket runs: built with its configuration directory in the store, where
      # `pkgs.openssh` reads /etc/ssh. The `ssh` crate names it at compile time, so
      # it is in the closure of every build that links it.
      openssh = pkgs.opensshPackages.openssh;

      commonArgs = {
        inherit src;
        strictDeps = true;
        env = {
          LOCKET_OPENSSH = openssh;
          # aws-lc-sys, the TLS provider's AWS-LC, builds from its own source with the C compiler,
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

      # The workspace member `pname`'s binary, with `env` in its build environment, and its bash,
      # fish and zsh completions, which the binary prints under `COMPLETE=<shell>`.
      binary =
        pname: env:
        craneLib.buildPackage (
          args
          // {
            inherit pname version;
            env = args.env // env // { LOCKET_VERSION = version; };
            cargoExtraArgs = "-p ${pname}";
            doCheck = false;
            nativeBuildInputs = args.nativeBuildInputs ++ [ pkgs.installShellFiles ];
            postInstall = lib.optionalString (pkgs.stdenv.buildPlatform.canExecute hostPlatform) ''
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
          componentEnv
          ;
      };

      packages = {
        default = config.packages.locket;
        # The `locket` command. `LOCKET_SOURCE` is this flake's source in the store, the input
        # `locket` of every locket's flake the binary derives: a reference in the binary, so its
        # closure holds it.
        locket = binary "locket" { LOCKET_SOURCE = "path:${inputs.self}"; };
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
