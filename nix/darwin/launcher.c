// belmont-launcher COMMAND [ARGUMENT...]: runs COMMAND as a child, sends it each SIGTERM this
// process receives, and exits as it exits.
//
// launchd runs the launcher as the daemon `belmont`, so the launcher is the responsible process
// of everything belmont's process starts, and macOS's privacy permissions (TCC), Full Disk
// Access among them, are granted to the launcher. A permission names its program by path and by
// code requirement, which for an ad-hoc signature is the hash of the program's code: this
// program's store path and bytes change only with this file and the nixpkgs that builds it,
// which belmont's flake pins apart from the cluster's.

#include <errno.h>
#include <signal.h>
#include <spawn.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static pid_t child;

static void forward(int signal) { kill(child, signal); }

int main(int argc, char **argv) {
  if (argc < 2) {
    return 64;
  }
  sigset_t terminate, before;
  sigemptyset(&terminate);
  sigaddset(&terminate, SIGTERM);
  sigprocmask(SIG_BLOCK, &terminate, &before);
  posix_spawnattr_t attributes;
  posix_spawnattr_init(&attributes);
  posix_spawnattr_setsigmask(&attributes, &before);
  posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETSIGMASK);
  if (posix_spawn(&child, argv[1], NULL, &attributes, argv + 1, environ) != 0) {
    return 71;
  }
  signal(SIGTERM, forward);
  sigprocmask(SIG_SETMASK, &before, NULL);
  int status;
  while (waitpid(child, &status, 0) < 0) {
    if (errno != EINTR) {
      return 71;
    }
  }
  return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
