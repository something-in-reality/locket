# Produces exchange.toml once, offline: what stock `git receive-pack` writes to a client. Each
# exchange runs git receive-pack on a bare repository, records its advertisement, sends it one
# reference update with a pack from `git pack-objects`, and records its report-status. Run from
# this directory with Python and git: `python3 record.py`.
import os, subprocess, tempfile

work = tempfile.mkdtemp()
env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
           GIT_AUTHOR_DATE="1759276800 +1000", GIT_COMMITTER_DATE="1759276800 +1000",
           GIT_AUTHOR_NAME="recorder", GIT_AUTHOR_EMAIL="recorder@belmont",
           GIT_COMMITTER_NAME="recorder", GIT_COMMITTER_EMAIL="recorder@belmont")

def git(*args, cwd=work, data=None):
    return subprocess.run(["git", *args], cwd=cwd, env=env, check=True, input=data,
                          capture_output=True).stdout

def pkt(text):
    data = text.encode()
    return b"%04x" % (len(data) + 4) + data

def read_pkt(stream):
    lines = []
    while True:
        size = int(stream.read(4), 16)
        if size == 0:
            return b"".join(lines) + b"0000"
        lines.append(b"%04x" % size + stream.read(size - 4))

source = os.path.join(work, "source")
os.makedirs(source)
git("init", "-q", "-b", "main", cwd=source)
open(os.path.join(source, "file"), "w").write("content\n")
git("add", "-A", cwd=source)
git("commit", "-q", "-m", "one", cwd=source)
commit = git("rev-parse", "HEAD", cwd=source).decode().strip()
pack = git("pack-objects", "--stdout", "--revs", cwd=source, data=commit.encode() + b"\n")

def exchange(name, hook=None, existing=None):
    bare = os.path.join(work, name + ".git")
    git("init", "-q", "--bare", "-b", "main", bare)
    if existing:
        git("push", "-q", bare, f"{existing}:refs/heads/main", cwd=source)
    if hook:
        path = os.path.join(bare, "hooks", "pre-receive")
        open(path, "w").write(hook)
        os.chmod(path, 0o755)
    server = subprocess.Popen(["git", "receive-pack", bare], env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE)
    advertisement = read_pkt(server.stdout)
    old = "0" * 40
    server.stdin.write(pkt(f"{old} {commit} refs/heads/main\0report-status agent=recorder\n"))
    server.stdin.write(b"0000" + pack)
    server.stdin.close()
    report = server.stdout.read()
    server.wait()
    return advertisement, report

def toml_string(data):
    out = []
    for byte in data:
        char = chr(byte)
        if char == "\\" or char == '"':
            out.append("\\" + char)
        elif char == "\n":
            out.append("\\n")
        elif 0x20 <= byte < 0x7f:
            out.append(char)
        else:
            out.append("\\u%04x" % byte)
    return '"' + "".join(out) + '"'

accepted = exchange("accepted")
declined = exchange("declined", hook="#!/bin/sh\nexit 1\n")
behind = exchange("behind", existing=commit)
version = subprocess.run(["git", "--version"], capture_output=True, text=True).stdout.strip()
with open("exchange.toml", "w") as out:
    out.write(f"# Produced once, offline, by record.py with {version}: what `git receive-pack` writes\n")
    out.write("# to a client. `empty` advertises a repository with no references, then reports a\n")
    out.write("# created refs/heads/main; `declined` is the same with a pre-receive hook that exits 1;\n")
    out.write(f"# `ahead` advertises refs/heads/main at {commit}.\n")
    out.write(f"empty = {toml_string(accepted[0])}\n")
    out.write(f"accepted = {toml_string(accepted[1])}\n")
    out.write(f"declined = {toml_string(declined[1])}\n")
    out.write(f"ahead = {toml_string(behind[0])}\n")
print(open("exchange.toml").read())
