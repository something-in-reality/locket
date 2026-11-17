# The operations provision reconciles, cut from Cloudflare's OpenAPI schema with the components
# they reference, transitively.
#
# Regenerate openapi.json from the crate's directory with:
#
#   curl -sSL https://raw.githubusercontent.com/cloudflare/api-schemas/main/openapi.json \
#     | jq -S -f cloudflare/openapi.jq > cloudflare/openapi.json

# An object with the string fields that identify it, and every other field the API takes or returns.
def identified($fields): {
  type: "object",
  required: $fields,
  properties: ($fields | map({(.): {type: "string"}}) | add),
  additionalProperties: {}
};

# Corrections to Cloudflare's schemas where its models differ from what the API takes or returns:
# - DNS records are unions that typify generates as flattened structs, which deserialize to empty
#   objects; each is an object with its identifying fields.
# - The catch-all ingress rule of a tunnel has no hostname.
# - A tunnel operation's 4XX body is the common failure; its schema intersects it with the success
#   envelope, which typify generates as an empty enum that reads no body.
# - Page numbers and sizes are plain integers; typify generates a number as a float, which the API
#   refuses, and a bounded type for a minimum.
def patched:
  (.paths |= with_entries(if (.key | contains("/cfd_tunnel")) then .value |= map_values(
    if type == "object" and (.responses?["4XX"]) then
      .responses["4XX"].content["application/json"].schema = {"$ref": "#/components/schemas/tunnel_api-response-common-failure"}
    else . end) else . end))
  | (.paths |= map_values(map_values(
    if type == "object" and has("parameters") then
      .parameters |= map(
        if ((.name? // "") | IN("page", "per_page")) and .schema.type? == "number"
        then .schema |= (.type = "integer" | del(.minimum, .maximum)) else . end)
    else . end)))
  | reduce ("tunnel_page_number", "tunnel_per_page", "dns-records_page", "dns-records_per_page") as $name
      (.; .components.schemas[$name] |= (.type = "integer" | del(.minimum, .maximum)))
  | .components.schemas |=
  (.["dns-records_dns-record-post"] = identified(["type", "name", "content"])
  | .["dns-records_dns-record-patch"] = {type: "object", additionalProperties: {}}
  | .["dns-records_dns-record-response"] = identified(["id", "type", "name", "content"])
  | .tunnel_ingressRule.required -= ["hostname"]);

# The operations kept, by path and method.
def operations: {
  "/accounts/{account_id}/cfd_tunnel": ["get", "post"],
  "/accounts/{account_id}/cfd_tunnel/{tunnel_id}": ["patch"],
  "/accounts/{account_id}/cfd_tunnel/{tunnel_id}/configurations": ["get", "put"],
  "/accounts/{account_id}/cfd_tunnel/{tunnel_id}/token": ["get"],
  "/zones": ["get", "post"],
  "/zones/{zone_id}/dns_records": ["get", "post"],
  "/zones/{zone_id}/dns_records/{dns_record_id}": ["patch", "delete"]
};

# The component references an object holds, as [section, name] pairs.
def references:
  [.. | objects | select(has("$ref")) | .["$ref"] | select(startswith("#/components/"))
   | ltrimstr("#/components/") | split("/") | select(length == 2)]
  | unique;

patched
| . as $spec
| (operations | to_entries) as $kept
| {
    openapi,
    info: {title: "Cloudflare API (belmont subset)", version: .info.version},
    servers,
    security: [{api_token: []}],
    paths: (
      [$kept[] | .key as $path | {
        key: $path,
        value: (
          $spec.paths[$path]
          | with_entries(select(.key as $method | $kept[] | select(.key == $path) | .value | index($method)))
          | map_values(.security = [{api_token: []}])
        )
      }] | from_entries
    ),
    components: {securitySchemes: {api_token: $spec.components.securitySchemes.api_token}}
  }
| until(
    . as $document
    | (references | map(select(.[0] != "securitySchemes"))) as $needed
    | all($needed[]; . as [$section, $name] | $document.components[$section][$name] != null);
    (references | map(select(.[0] != "securitySchemes"))) as $needed
    | reduce $needed[] as [$section, $name] (.;
        .components[$section][$name] = $spec.components[$section][$name])
  )
# typify rejects a default that no branch of the schema's anyOf admits: the TTL default 1 lies
# outside the 30 to 86400 branch, and the other branch is the enum [1] that admits it.
| del(.components.schemas["dns-records_ttl"].default)
