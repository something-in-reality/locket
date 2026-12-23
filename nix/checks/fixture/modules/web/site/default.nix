# A site: the hostname `site.example.org`, served on 8443 from the host's 3000, its TLS ended at
# the proxy.
{
  nixos.locket.serve."site.example.org".tcp."8443" = {
    port = 3000;
    tls = "terminate";
  };
}
