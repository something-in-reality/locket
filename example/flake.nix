{
  description = "A locket with two hosts and two apps";

  inputs = {
    locket.url = "path:..";
    alerts = {
      url = "path:./alerts";
      inputs.locket.follows = "locket";
    };
    comments = {
      url = "path:./comments";
      inputs.locket.follows = "locket";
    };
  };

  outputs =
    inputs:
    inputs.locket.lib.mkFlake { inherit inputs; } {
      log = {
        hosts = [ "server" ];
        storage = "gs://example-log";
        mirrors = [ "workstation" ];
      };

      google-cloud = {
        project = "example";
        zone = "us-central1-a";
        image = "projects/example/global/images/locket-0-7-0";
        machines.server = {
          type = "c4a-standard-1";
          disk = 20;
          snapshots = 7;
        };
      };
      cloudflare.zones."example.org".settings.min_tls_version = "1.2";
      github.repositories."alice/notes".description = "Notes";

      hosts.server = {
        platform = "aarch64-linux";
        public = true;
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
        resend = "https://api.resend.com";
        to = "alice@example.org";
      };
      apps.comments = {
        hosts = [ "server" ];
        address = "example.org";
      };
    };
}
