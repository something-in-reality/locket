# `proxy`, on every host.
{
  locket.components.proxy = {
    world = ./world.wit;
    topics."locket.certificate.v1" = "30 days";
    memory = "256 MiB";
    settings = {
      # The ACME directory at which the proxy orders each certificate.
      directory = "https://acme-v02.api.letsencrypt.org/directory";
      # The roots trusted for the internet beside webpki's, as PEM.
      roots = "";
      # The port of each host's loopback address on which the relay's access check is answered.
      relay-access = "7841";
    };
  };
}
