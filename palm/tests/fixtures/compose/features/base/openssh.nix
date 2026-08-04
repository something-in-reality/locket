# The group's second fragment — proves the subscription imports them all,
# and exercises file persistence: the feature that runs sshd is the one
# that declares its host keys survive.
{
  nixos = {
    services.openssh.enable = true;
    belmont.persist = [
      { file = "/etc/ssh/ssh_host_ed25519_key"; }
      { file = "/etc/ssh/ssh_host_ed25519_key.pub"; }
      { file = "/etc/ssh/ssh_host_rsa_key"; }
      { file = "/etc/ssh/ssh_host_rsa_key.pub"; }
    ];
  };
}
