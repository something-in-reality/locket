{
  description = "A locket with two hosts and two apps";

  inputs = {
    locket.url = "path:..";
    alerts.url = "path:./alerts";
    comments.url = "path:./comments";
  };

  outputs =
    inputs:
    inputs.locket.lib.mkFlake { inherit inputs; } {
      log = {
        hosts = [ "server" ];
        storage = "gs://example-log";
      };

      hosts.server = {
        platform = "aarch64-linux";
        users = [ "alice" ];
        modules = [
          "base"
          "mail"
        ];
      };
      hosts.workstation = {
        platform = "x86_64-linux";
        users = [ "alice" ];
        modules = [
          "base"
          "desktop"
        ];
      };

      apps.alerts = {
        hosts = [ "server" ];
        to = "alice@example.org";
      };
      apps.comments = {
        hosts = [ "server" ];
        address = "example.org";
      };
    };
}
