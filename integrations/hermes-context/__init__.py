"""Additive native Hermes tools; this plugin has no domain-write/confirmation client."""
import json
import threading
import time
import uuid

from .bridge import Bridge, BridgeFailure, MAX_RESPONSE
from .runtime import RuntimeAdapter, Unavailable, execution_context
from .schemas import TOOLS, validate

TOOLSET = "pocket_context"
NAMESPACE = uuid.uuid5(uuid.NAMESPACE_URL, "https://pocket.example.org/context-agent/native-call/v1")


class ContextTools:
    def __init__(self, runtime, bridge, clock=time.monotonic, sleep=time.sleep):
        self.runtime, self.bridge, self.clock, self.sleep = runtime, bridge, clock, sleep

    def handler(self, name):
        def handle(args, **injected):
            try:
                validate(TOOLS[name][2], args)
                identity = self.runtime.identity(name, injected)
                if name == "pocket_context_get":
                    result = self.bridge.request("GET", "/v1/context-agent/tools/context", identity)
                elif name == "pocket_context_proposal_status":
                    proposal = str(uuid.UUID(args["proposalId"]))
                    deadline = self.clock() + args.get("waitSeconds", 0)
                    while True:
                        self.runtime.identity(name, injected)
                        result = self.bridge.request("GET", "/v1/context-agent/tools/proposals/" + proposal, identity)
                        if result.get("status") not in {"prepared", "pending", "dispatching", "awaiting_device"} or self.clock() >= deadline:
                            break
                        self.sleep(min(0.25, max(0, deadline - self.clock())))
                else:
                    # Native IDs are trusted context, never model-selected UUIDs.
                    tool_call = str(uuid.uuid5(NAMESPACE, json.dumps([identity.profile, identity.session_id, identity.turn_id, identity.tool_call_id], separators=(",", ":"))))
                    result = self.bridge.request("POST", "/v1/context-agent/tools/prepare", identity, {"toolCallId": tool_call, "tool": TOOLS[name][0], "arguments": args})
                self.runtime.identity(name, injected)
                if name != "pocket_context_get":
                    result = {"proposal": result, "status": result.get("status", "unknown"), "notice": "Prepared/pending is not execution. Confirm exact preview on device with Ctrl+Enter. Accepted receipt is not delivery confirmation; uncertain outcomes must not be resent."}
                encoded = json.dumps(result, ensure_ascii=False, allow_nan=False)
                if len(encoded.encode("utf-8")) > MAX_RESPONSE:
                    raise BridgeFailure("context_response_too_large")
                return encoded
            except Unavailable:
                return json.dumps({"error": "context_unavailable"})
            except BridgeFailure as failure:
                return json.dumps({"error": failure.code})
            except (ValueError, TypeError, KeyError, UnicodeError):
                return json.dumps({"error": "invalid_arguments"})
            except Exception:
                return json.dumps({"error": "context_unavailable"})
        return handle


def register(ctx):
    """No config writes/import-time network. Operator enables one profile explicitly."""
    stopped = threading.Event()
    runtime = RuntimeAdapter.native(ctx.get_config("profile", ""), stopped.is_set)

    def token():
        from agent.secret_scope import get_secret
        return get_secret("POCKET_CONTEXT_TOOL_TOKEN", "")

    try:
        bridge = Bridge(ctx.get_config("bridge_url", ""), token, cancelled=runtime.cancelled)
    except BridgeFailure:
        # Tools remain truthfully unavailable; no credentials/config fallback.
        class Unconfigured:
            def request(self, *args, **kwargs):
                raise BridgeFailure("context_bridge_not_configured")
        bridge = Unconfigured()
    tools = ContextTools(runtime, bridge)
    ctx.register_middleware("tool_execution", execution_context)
    ctx.on_unload(stopped.set)
    for name, (_, description, parameters) in TOOLS.items():
        ctx.register_tool(name=name, toolset=TOOLSET, schema={"name": name, "description": description, "parameters": parameters}, handler=tools.handler(name))
