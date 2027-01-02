# What the defaults of Cloudflare have in another way: `rfcs/0002-providers.md`, "The edge".
{
  zones."example.org" = {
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
}
