# A site: the hostname `site.example.org`, served on 8443 from the host's 3000.
{
  nixos.locket.hostnames."site.example.org".ports."8443" = 3000;
}
