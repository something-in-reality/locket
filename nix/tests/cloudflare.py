"""The API of Cloudflare with one zone. It writes each request that changes something to a line of `/tmp/cloudflare`."""
import json
from http.server import BaseHTTPRequestHandler, HTTPServer

# Nobody has declared this record.
records = {"old": {"id": "old", "type": "A", "name": "example.org", "content": "203.0.113.9", "proxied": True, "ttl": 1}}
rulesets = {}
settings = {
    "always_use_https": "off",
    "automatic_https_rewrites": "on",
    "min_tls_version": "1.0",
    "ssl": "full",
    "tls_1_3": "on",
}


class Cloudflare(BaseHTTPRequestHandler):
    def answer(self, result, status=200):
        body = json.dumps({"success": status == 200, "errors": [], "result": result}).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def handle_request(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if self.headers["Authorization"] != "Bearer token":
            return self.answer(None, 403)
        path = self.path.partition("?")[0].removeprefix("/client/v4/")
        if self.command != "GET":
            with open("/tmp/cloudflare", "a") as file:
                print(self.command, path, body.decode(), file=file)
        match self.command, *path.split("/"):
            case "GET", "zones":
                self.answer([{"id": "1", "name": "example.org"}])
            case "GET", "zones", "1", "dns_records":
                self.answer(list(records.values()))
            case "POST", "zones", "1", "dns_records":
                record = json.loads(body) | {"id": f"new{len(records)}"}
                records[record["id"]] = record
                self.answer(record)
            case "DELETE", "zones", "1", "dns_records", id:
                self.answer(records.pop(id))
            case "GET", "zones", "1", "settings", setting:
                self.answer({"value": settings[setting]})
            case "PATCH", "zones", "1", "settings", setting:
                settings[setting] = json.loads(body)["value"]
                self.answer({"value": settings[setting]})
            case "GET", "zones", "1", "bot_management":
                self.answer({"fight_mode": False})
            case "GET", "zones", "1", "rulesets":
                self.answer([{"id": it["id"], "kind": "zone", "phase": it["phase"]} for it in rulesets.values()])
            case "GET", "zones", "1", "rulesets", phase:
                self.answer(rulesets[phase])
            case "PUT", "zones", "1", "rulesets", "phases", phase, "entrypoint":
                rulesets[phase] = json.loads(body) | {"id": phase, "phase": phase}
                self.answer(rulesets[phase])
            case _:
                self.answer(None, 400)

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = handle_request


HTTPServer(("127.0.0.1", 8081), Cloudflare).serve_forever()
