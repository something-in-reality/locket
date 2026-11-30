# shpool 0.11.7: the session daemon and client exec drives. nixpkgs ships 0.11.0, which lacks the
# fixes for dropped clients, slow heartbeats and 0xFF input bytes that 0.11.1 to 0.11.7 carry.
{
  lib,
  stdenv,
  rustPlatform,
  fetchFromGitHub,
  linux-pam,
}:
rustPlatform.buildRustPackage (finalAttrs: {
  pname = "shpool";
  version = "0.11.7";

  src = fetchFromGitHub {
    owner = "shell-pool";
    repo = "shpool";
    tag = "v${finalAttrs.version}";
    hash = "sha256-8cQabN7MLBYR/lvLEr8/e3ejQs3WAHrE09aU3HZIBCU=";
  };

  cargoHash = "sha256-rWMiBjf4mBoL0uLAhE/5D+O4Qkw7NYdd8YvHZ9EwdO0=";

  buildInputs = lib.optionals stdenv.hostPlatform.isLinux [ linux-pam ];

  # libproc's build script runs bindgen on the SDK's <libproc.h> on darwin.
  nativeBuildInputs = lib.optionals stdenv.hostPlatform.isDarwin [ rustPlatform.bindgenHook ];

  # Its tests reach systemd's and ssh's sockets, outside the build sandbox.
  doCheck = false;

  meta = {
    description = "Persistent shell sessions, each held by a daemon per user";
    homepage = "https://github.com/shell-pool/shpool";
    license = lib.licenses.asl20;
    mainProgram = "shpool";
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
})
