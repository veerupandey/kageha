"""Use the installed Kageha commerce adapters without exporting their credentials."""

import json
import signal
import sys
from urllib.parse import parse_qs, urlsplit

from kageha.integrations import instagram, shopify, social
from kageha.webui import shopify_routes, social_routes

LIMIT = 256 * 1024


def route(call):
    method = call["method"]
    url = urlsplit(call["url"])
    query = parse_qs(url.query)
    payload = call.get("body") or ""
    if url.path.startswith(shopify.BASE):
        return shopify_routes.handle(method, url.path, query, payload.encode(), call["headers"])
    if url.path.startswith(("/api/integrations/meta", "/api/integrations/social")):
        return social_routes.handle(method, url.path, query, payload.encode(), call["headers"])
    action = url.path.removeprefix(instagram.BASE)
    if (method, action) == ("GET", "/callback"):
        instagram.callback(*(query.get(name, [""])[0] for name in ("state", "code", "error")))
        return 200, b'{"message":"Connected. Return to Settings."}', "application/json"
    operations = {
        ("GET", ""): instagram.status,
        ("GET", "/setup"): instagram.configuration,
        ("PUT", "/setup"): lambda: instagram.save_configuration(json.loads(payload)),
        ("POST", "/connect"): instagram.start,
        ("POST", "/cancel"): instagram.cancel,
    }
    operation = operations.get((method, action))
    if operation is None:
        return 404, b'{"error":"Integration route not found"}', "application/json"
    return 200, json.dumps(operation()).encode(), "application/json"


def tool(call):
    app, agent, args = (call[k] for k in ("app", "agent", "arguments"))
    action = call.get("action", "read")
    account = args.get("account", "")
    operation = args.get("operation", "list")
    cursor = args.get("cursor", "")
    if app == "shopify":
        if action == "prepare":
            if operation != "update_product":
                raise ValueError("Only reviewed product edits are supported.")
            return shopify.prepare(account, agent, args["object_id"], args["changes"], args["request_key"])
        if operation == "list":
            return shopify.status(agent)
        return shopify.read(account, agent, operation, cursor, args.get("search", ""))
    if action == "prepare":
        return social.call(account, "prepare", agent, operation, args["changes"], args["request_key"])
    if operation == "list":
        return social.status(agent)
    return social.call(account, "read", agent, operation, args.get("object_id", ""), cursor, args.get("metric", "reach"))


def main():
    signal.alarm(45)
    try:
        raw = sys.stdin.buffer.read(LIMIT + 1)
        if len(raw) > LIMIT:
            raise ValueError("Integration request is too large.")
        call = json.loads(raw)
        if call["kind"] == "route":
            status, body, mime = route(call)
            reply = {"status": status, "body": body.decode(), "type": mime}
        else:
            reply = {"status": 200, "value": tool(call)}
    except PermissionError:
        reply = {"status": 403, "error": "This agent or connection does not have the required access."}
    except (ValueError, TypeError, KeyError):
        # Adapter exceptions can embed provider parameters. Keep them out of logs and model input.
        reply = {"status": 400, "error": "Check the integration account, permissions and operation in Settings."}
    except Exception:
        reply = {"status": 502, "error": "The integration did not complete. Check the account connection in Settings."}
    response = json.dumps(reply)
    if len(response) > LIMIT:
        response = json.dumps({"status": 502, "error": "Integration response exceeded the size limit."})
    print(response)


if __name__ == "__main__":
    main()
