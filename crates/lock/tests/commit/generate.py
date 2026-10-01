# Produces signed.toml once, offline: stock git commits tree/ as `git add -A` stages it, signed
# with gpg.format=ssh by ssh-keygen under the known-answer root's endpoint key, and verifies it.
# The key is the root's endpoint key, derived as identity derives it (BLAKE3 derive_key under
# "belmont 2026-10-01 endpoint key" over the bytes 0 to 31) and written as an OpenSSH private key
# by `cryptography`. Run from this directory with Python, `blake3` and `cryptography`:
#   nix shell --impure --expr 'with import (builtins.getFlake "nixpkgs") {};
#     python3.withPackages (ps: [ ps.blake3 ps.cryptography ])' -c python3 generate.py
import os, shutil, subprocess, tempfile
import blake3
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives import serialization as s

DATE = "1759276800 +1000"
here = os.path.dirname(os.path.abspath(__file__))
work = tempfile.mkdtemp()
repo = os.path.join(work, "repo")
shutil.copytree(os.path.join(here, "tree"), repo, symlinks=True)
# What `git add -A` leaves out: ignored files, an ignored directory and an empty directory.
open(os.path.join(repo, "ignored.txt"), "w").write("ignored\n")
os.makedirs(os.path.join(repo, "build"))
open(os.path.join(repo, "build", "out.o"), "w").write("o\n")
os.makedirs(os.path.join(repo, "empty"))

secret = blake3.blake3(bytes(range(32)), derive_key_context="belmont 2026-10-01 endpoint key").digest()
key = Ed25519PrivateKey.from_private_bytes(secret)
keyfile = os.path.join(work, "root")
open(keyfile, "wb").write(key.private_bytes(s.Encoding.PEM, s.PrivateFormat.OpenSSH, s.NoEncryption()))
os.chmod(keyfile, 0o600)
public = key.public_key().public_bytes(s.Encoding.OpenSSH, s.PublicFormat.OpenSSH).decode()
allowed = os.path.join(work, "allowed")
open(allowed, "w").write(f"root {public}\n")

env = dict(os.environ, GIT_AUTHOR_DATE=DATE, GIT_COMMITTER_DATE=DATE, GIT_CONFIG_NOSYSTEM="1",
           GIT_CONFIG_GLOBAL="/dev/null")
config = ["-c", "user.name=operator", "-c", "user.email=operator@belmont", "-c", "gpg.format=ssh",
          "-c", f"user.signingkey={keyfile}", "-c", f"gpg.ssh.allowedSignersFile={allowed}"]
git = lambda *args: subprocess.run(["git", *config, *args], cwd=repo, env=env, check=True,
                                   capture_output=True).stdout
git("init", "-q", "-b", "main")
git("add", "-A")
git("commit", "-q", "-S", "-m", "lock")
obj = git("cat-file", "commit", "HEAD").decode()
commit = git("rev-parse", "HEAD").decode().strip()
tree = git("rev-parse", "HEAD^{tree}").decode().strip()
verified = subprocess.run(["git", *config, "verify-commit", "HEAD"], cwd=repo, env=env,
                          capture_output=True, text=True)
assert verified.returncode == 0, verified.stderr
version = subprocess.run(["git", "--version"], capture_output=True, text=True).stdout.strip()
ssh = subprocess.run(["ssh", "-V"], capture_output=True, text=True).stderr.strip()
assert "'''" not in obj
with open(os.path.join(here, "signed.toml"), "w") as out:
    out.write(f"# Produced once, offline, by generate.py with {version} and ssh-keygen ({ssh}):\n")
    out.write("# `git add -A` of tree/ with an ignored file, an ignored directory and an empty one\n")
    out.write(f"# added, then `git commit -S` with gpg.format=ssh under the known-answer root's key\n")
    out.write(f"# at {DATE} as operator <operator@belmont>. `git verify-commit` printed:\n")
    for line in verified.stderr.strip().splitlines():
        out.write(f"#   {line}\n")
    out.write(f'date = "{DATE}"\n')
    out.write(f'tree = "{tree}"\n')
    out.write(f'commit = "{commit}"\n')
    out.write("object = '''\n" + obj + "'''\n")
print(open(os.path.join(here, "signed.toml")).read())
