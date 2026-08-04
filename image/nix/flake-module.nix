# The credential a machine bootstraps its identity from, put through the
# implementation that reads it at boot. `image/tests/belmont.cred` is what
# assembly writes into ESP:/loader/credentials/ — the image crate's own test
# holds it equal to that, byte for byte — and `image/tests/belmont` is the
# payload systemd must lay under that name for the daemon. `--name=` is the
# check that matters alongside the tag, and it is asked here by the document
# every unit's LoadCredentialEncrypted= is rendered from: systemd validates
# the name the file embeds against it, so what assembly writes, the fixture's
# stem and every unit's read are one name. Under `fakeroot` because
# systemd-creds routes a non-root caller through io.systemd.Credentials, and a
# build has no broker to reach.
{ ... }:
{
  perSystem =
    { pkgs, lib, ... }:
    {
      checks = lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        credential-envelope =
          let
            machine = builtins.fromJSON (builtins.readFile ../../protocol/machine.json);
          in
          pkgs.runCommand "credential-envelope"
            {
              nativeBuildInputs = [
                pkgs.systemd
                pkgs.fakeroot
              ];
            }
            ''
              fakeroot systemd-creds decrypt --name=${machine.credential} \
                ${../tests/belmont.cred} payload
              cmp ${../tests/belmont} payload
              touch $out
            '';
      };
    };
}
