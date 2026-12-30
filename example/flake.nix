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
      # What the defaults of Cloudflare have in another way: `rfcs/0002-providers.md`, "The edge".
      cloudflare.zones."example.org" = {
        settings.ssl = "strict";
        rules.http_config_settings = [
          {
            expression = "true";
            action = "set_config";
            action_parameters = {
              disable_rum = true;
              email_obfuscation = false;
            };
          }
        ];
        rules.http_request_cache_settings = [
          {
            expression = "true";
            action = "set_cache_settings";
            action_parameters = {
              cache = true;
              edge_ttl.mode = "bypass_by_default";
              browser_ttl.mode = "respect_origin";
            };
          }
        ];
      };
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
