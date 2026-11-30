# What the host process's sshd needs of a NixOS system, as NixOS's own sshd module declares it.
#
# The process runs `sshd -i` from belmont's closure on each exec stream, with a configuration it
# writes itself. sshd's privilege separation user `sshd` owns its pre-authentication child, which
# runs chrooted in /var/empty. sshd authenticates through PAM's `sshd` service, which opens a
# logind session for each login, so a session has the user's XDG_RUNTIME_DIR and user manager.
{
  users.users.sshd = {
    isSystemUser = true;
    group = "sshd";
    description = "SSH privilege separation user";
  };
  users.groups.sshd = { };

  security.pam.services.sshd.startSession = true;
}
