# A site: the name `site.example.org`, served on 8443 from the host's 3000.
{
  nixos.locket.ingress."site.example.org".ports."8443" = 3000;
}
