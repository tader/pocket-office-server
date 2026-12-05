"""Offline fixtures only: no gateway, sockets, model, provider, or real secret imports."""
import ast
import contextlib
import contextvars
import importlib.util
import io
import json
import os
import pathlib
import sys
import threading
import types
import unittest
import urllib.error
import uuid
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import patch

ROOT = pathlib.Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("pocket_context_fixture", ROOT / "__init__.py", submodule_search_locations=[str(ROOT)])
plugin = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = plugin
SPEC.loader.exec_module(plugin)
runtime_module = sys.modules[SPEC.name + ".runtime"]
bridge_module = sys.modules[SPEC.name + ".bridge"]
HOME = contextvars.ContextVar("fixture_home", default="/profiles/default")
SESSION = contextvars.ContextVar("fixture_session", default="native-session")
BOUND = contextvars.ContextVar("fixture_bound", default="native-run")
CANCELLED = contextvars.ContextVar("fixture_cancelled", default=False)


def runtime(profile="default"):
    return plugin.RuntimeAdapter("/profiles/" + profile, HOME.get, lambda key: {"HERMES_SESSION_ID": SESSION.get(), "HERMES_SESSION_PLATFORM": "api_server"}.get(key, ""), CANCELLED.get, profile=profile, bound=BOUND.get)


class FixtureBridge:
    def __init__(self):
        self.calls = []
        self.proposals = {}
        self.after = lambda: None

    def request(self, method, path, identity, body=None):
        self.calls.append((method, path, identity, body))
        if path.endswith("/context"):
            result = {"contextSessionId": "fixture-context", "capture": {"app": "Email", "context": {"excerpt": "Approved fixture"}}, "tools": []}
        elif path.endswith("/prepare"):
            key = body["toolCallId"]
            if key in self.proposals and self.proposals[key][0] != body:
                raise plugin.BridgeFailure("context_stale_or_conflicting")
            result = self.proposals.setdefault(key, (body, {"id": str(uuid.uuid4()), "status": "prepared", "receipt": None}))[1]
        else:
            result = {"id": path.rsplit("/", 1)[1], "status": "uncertain", "receipt": {"status": "uncertain"}}
        self.after()
        return result


def invoke(tools, name, args, *, session="native-session", call="native-call", turn="native-turn", **extra):
    return json.loads(runtime_module.execution_context(name, args, lambda value: tools.handler(name)(value, session_id=session, task_id=session, **extra), session_id=session, tool_call_id=call, turn_id=turn))


class ToolTests(unittest.TestCase):
    def setUp(self):
        self.tokens = [HOME.set("/profiles/default"), SESSION.set("native-session"), BOUND.set("native-run"), CANCELLED.set(False)]
        self.bridge = FixtureBridge()
        self.tools = plugin.ContextTools(runtime(), self.bridge)

    def tearDown(self):
        for var, token in zip([HOME, SESSION, BOUND, CANCELLED], self.tokens):
            var.reset(token)

    def test_prepare_pending_same_native_call_replays_exact_id_never_confirms(self):
        name = "pocket_context_prepare_email_reply"
        a = invoke(self.tools, name, {"text": "Fixture reply"})
        b = invoke(self.tools, name, {"text": "Fixture reply"})
        self.assertEqual(a["proposal"], b["proposal"])
        self.assertEqual(a["status"], "prepared")
        self.assertIn("not execution", a["notice"])
        self.assertEqual(self.bridge.calls[0][3]["toolCallId"], self.bridge.calls[1][3]["toolCallId"])
        uuid.UUID(self.bridge.calls[0][3]["toolCallId"])
        self.assertEqual(invoke(self.tools, name, {"text": "changed"})["error"], "context_stale_or_conflicting")
        self.assertTrue(all(path.endswith("/prepare") for _, path, _, _ in self.bridge.calls))

    def test_model_cannot_spoof_profile_session_target_token_or_confirmation(self):
        for key in ["profile", "session_id", "sessionId", "toolCallId", "token", "accountId", "messageId", "confirm"]:
            result = invoke(self.tools, "pocket_context_prepare_email_reply", {"text": "reply", key: "spoof"})
            self.assertEqual(result["error"], "invalid_arguments", key)
        self.assertEqual(self.bridge.calls, [])
        result = invoke(self.tools, "pocket_context_get", {}, profile="spoofed-native-kwarg")
        self.assertEqual(result["capture"]["app"], "Email")
        self.assertEqual(self.bridge.calls[-1][2].profile, "default")

    def test_reply_all_is_not_advertised_or_silently_prepared(self):
        result = invoke(self.tools, "pocket_context_prepare_email_reply", {"text": "reply", "replyAll": True})
        self.assertEqual(result["error"], "invalid_arguments")
        self.assertEqual(self.bridge.calls, [])

    def test_missing_or_mismatched_runtime_context_never_contacts_bridge(self):
        handler = self.tools.handler("pocket_context_get")
        self.assertEqual(json.loads(handler({}, session_id="native-session"))["error"], "context_unavailable")
        self.assertEqual(invoke(self.tools, "pocket_context_get", {}, session="other")["error"], "context_unavailable")
        BOUND.set("")
        self.assertEqual(invoke(self.tools, "pocket_context_get", {})["error"], "context_unavailable")
        self.assertEqual(self.bridge.calls, [])

    def test_profile_home_isolation_and_no_process_environment_authority(self):
        with patch.dict("os.environ", {"HERMES_SESSION_PROFILE": "example-company", "HERMES_SESSION_ID": "other", "API_SERVER_KEY": "fixture-not-used"}):
            invoke(self.tools, "pocket_context_get", {})
        self.assertEqual(self.bridge.calls[-1][2].profile, "default")
        HOME.set("/profiles/example-company")
        self.assertEqual(invoke(self.tools, "pocket_context_get", {})["error"], "context_unavailable")
        self.assertEqual(len(self.bridge.calls), 1)

    def test_concurrent_profiles_and_sessions_do_not_share_contextvars(self):
        barrier = threading.Barrier(2)
        def run(profile):
            HOME.set("/profiles/" + profile); SESSION.set("s-" + profile); BOUND.set("r-" + profile)
            bridge = FixtureBridge(); tools = plugin.ContextTools(runtime(profile), bridge)
            barrier.wait(timeout=2)
            invoke(tools, "pocket_context_get", {}, session="s-" + profile)
            return bridge.calls[0][2]
        with ThreadPoolExecutor(max_workers=2) as pool:
            identities = list(pool.map(run, ["default", "example-company"]))
        self.assertEqual([(x.profile, x.session_id) for x in identities], [("default", "s-default"), ("example-company", "s-example-company")])

    def test_cancellation_before_and_after_prepare_never_claims_success(self):
        CANCELLED.set(True)
        self.assertEqual(invoke(self.tools, "pocket_context_get", {})["error"], "context_unavailable")
        self.assertEqual(self.bridge.calls, [])
        CANCELLED.set(False); self.bridge.after = lambda: CANCELLED.set(True)
        result = invoke(self.tools, "pocket_context_prepare_chat_reply", {"text": "fixture"})
        self.assertEqual(result["error"], "context_unavailable")
        self.assertEqual(len(self.bridge.calls), 1)
        self.assertTrue(self.bridge.calls[0][1].endswith("/prepare"))

    def test_document_tools_prepare_only_and_validate_arguments(self):
        word = invoke(self.tools, "pocket_context_prepare_word_replace", {"before": "teh", "after": "the"}, call="word")
        sheet = invoke(self.tools, "pocket_context_prepare_sheet_update", {"changes": [{"cell": "A1", "value": "=1+2"}]}, call="sheet")
        self.assertEqual(word["status"], "prepared")
        self.assertEqual(sheet["status"], "prepared")
        self.assertEqual([call[3]["tool"] for call in self.bridge.calls], ["word.replace.prepare", "sheet.update.prepare"])
        for name, args in [("pocket_context_prepare_word_replace", {"before": "x", "after": "y", "confirm": True}), ("pocket_context_prepare_sheet_update", {"changes": "A1"})]:
            self.assertEqual(invoke(self.tools, name, args)["error"], "invalid_arguments")
        self.assertEqual(len(self.bridge.calls), 2)

    def test_calendar_strict_time_schema_and_no_attendees(self):
        event = {"title": "Fixture", "start": {"date": "2026-11-05"}, "end": {"date": "2026-11-06"}}
        self.assertEqual(invoke(self.tools, "pocket_context_prepare_calendar_create", {"sourceId": "calendar", "event": event})["status"], "prepared")
        for change in [{"attendees": ["private@example.invalid"]}, {"start": {"date": "2026-11-05", "dateTime": "2026-11-05T10:00:00", "timeZone": "Europe/Amsterdam"}}]:
            self.assertEqual(invoke(self.tools, "pocket_context_prepare_calendar_create", {"sourceId": "calendar", "event": {**event, **change}})["error"], "invalid_arguments")

    def test_status_unknown_is_not_completed_and_wait_is_bounded_cancel_aware(self):
        proposal = str(uuid.uuid4())
        result = invoke(self.tools, "pocket_context_proposal_status", {"proposalId": proposal})
        self.assertEqual(result["status"], "uncertain")
        self.assertEqual(self.bridge.calls[-1][1], "/v1/context-agent/tools/proposals/" + proposal)
        self.assertEqual(invoke(self.tools, "pocket_context_proposal_status", {"proposalId": "../confirm"})["error"], "invalid_arguments")
        self.assertEqual(invoke(self.tools, "pocket_context_proposal_status", {"proposalId": proposal, "waitSeconds": 6})["error"], "invalid_arguments")
        clock = [0.0]
        self.bridge.request = lambda *a, **k: {"id": proposal, "status": "prepared"}
        tools = plugin.ContextTools(runtime(), self.bridge, clock=lambda: clock[0], sleep=lambda seconds: clock.__setitem__(0, clock[0] + seconds))
        self.assertEqual(invoke(tools, "pocket_context_proposal_status", {"proposalId": proposal, "waitSeconds": 5})["status"], "prepared")
        self.assertEqual(clock[0], 5)


class Response:
    def __init__(self, body, status=200):
        self.body, self.status = io.BytesIO(body), status
    def read1(self, size): return self.body.read(size)
    def __enter__(self): return self
    def __exit__(self, *args): self.body.close()


class Opener:
    def __init__(self, body): self.body, self.calls = body, []
    def open(self, req, timeout):
        self.calls.append((req, timeout))
        return Response(self.body)


class TransportTests(unittest.TestCase):
    def identity(self): return runtime_module.Identity("default", "native-session", "call", "turn")
    def test_bridge_uses_distinct_secret_and_trusted_headers_without_echoing_secret(self):
        token = "fixture-bridge-token-not-real"
        opener = Opener(json.dumps({"status": "prepared", "token": token, "nested": {"authorization": token}, "text": "echo " + token}).encode())
        bridge = plugin.Bridge("https://pocket.invalid", lambda: token, opener=opener)
        result = bridge.request("GET", "/v1/context-agent/tools/context", self.identity())
        req, timeout = opener.calls[0]
        self.assertEqual(req.get_header("Authorization"), "Bearer " + token)
        self.assertEqual(req.get_header("X-hermes-profile"), "default")
        self.assertEqual(req.get_header("X-hermes-session-id"), "native-session")
        self.assertEqual(req.get_header("User-agent"), "PocketOffice/1.0")
        self.assertNotIn(token, json.dumps(result)); self.assertNotIn("token", result)
        self.assertEqual(timeout, 2.0)

    def test_response_byte_bound_and_invalid_json(self):
        for raw, code in [(b"x" * 65537, "context_response_too_large"), (b"not json", "context_bridge_unavailable"), (b'{"x":NaN}', "context_bridge_unavailable")]:
            bridge = plugin.Bridge("https://pocket.invalid", lambda: "fixture-token-123456", opener=Opener(raw))
            with self.assertRaises(plugin.BridgeFailure) as failure:
                bridge.request("GET", "/v1/context-agent/tools/context", self.identity())
            self.assertEqual(failure.exception.code, code)

    def test_no_device_routes_redirects_or_non_https_remote_destinations(self):
        for origin in ["http://remote.invalid", "https://user:pass@pocket.invalid", "https://pocket.invalid?q=x", "file:///tmp/private"]:
            with self.assertRaises(plugin.BridgeFailure): plugin.Bridge(origin, lambda: "unused")
        opener = Opener(b"{}")
        bridge = plugin.Bridge("http://127.0.0.1:1234", lambda: "fixture-token-123456", opener=opener)
        for method, route in [("POST", "/v1/context-agent/proposals/x/confirm"), ("POST", "/v1/context-agent/proposals/x/cancel"), ("GET", "/v1/context-agent/tools/proposals/../confirm")]:
            with self.assertRaises(plugin.BridgeFailure): bridge.request(method, route, self.identity())
        self.assertEqual(opener.calls, [])
        self.assertIsNone(bridge_module.NoRedirect().redirect_request(None, None, 302, "redirect", {}, "https://evil.invalid"))


class ActualDeployedAdapterTests(unittest.TestCase):
    @unittest.skipUnless(os.environ.get("POCKET_HERMES_SOURCE"), "Set POCKET_HERMES_SOURCE to test an external Hermes checkout")
    def test_execute_tool_supplies_injected_ids_through_middleware_and_registry(self):
        # Compile only the real adapter function AST. Importing model_tools would
        # discover operator tools/credentials and is intentionally prohibited here.
        path = pathlib.Path(os.environ["POCKET_HERMES_SOURCE"]) / "model_tools.py"
        self.assertTrue(path.exists(), "POCKET_HERMES_SOURCE must contain model_tools.py")
        tree = ast.parse(path.read_text())
        node = next(x for x in tree.body if isinstance(x, ast.FunctionDef) and x.name == "_execute_tool")
        from typing import Optional
        namespace = {"Any": object, "Optional": Optional, "_CallIds": object, "_approval_observability": lambda ids: contextlib.nullcontext()}
        bridge = FixtureBridge(); tools = plugin.ContextTools(runtime(), bridge)
        handler = tools.handler("pocket_context_get")
        namespace["registry"] = types.SimpleNamespace(dispatch=lambda name, args, **kwargs: handler(args, **kwargs))
        exec(compile(ast.Module(body=[node], type_ignores=[]), str(path), "exec"), namespace)
        connectors = types.ModuleType("tools.connectors"); connectors.is_connector_name = lambda _: False; connectors.dispatch_connector_call = lambda *a: self.fail("Not a connector")
        middleware = types.ModuleType("hermes_cli.middleware"); middleware.run_tool_execution_middleware = runtime_module.execution_context
        fake_modules = {"tools": types.ModuleType("tools"), "tools.connectors": connectors, "hermes_cli": types.ModuleType("hermes_cli"), "hermes_cli.middleware": middleware}
        ids = types.SimpleNamespace(task_id="native-session", session_id="native-session", tool_call_id="native-call", turn_id="native-turn", hook_kwargs=lambda: {"session_id": "native-session", "tool_call_id": "native-call", "turn_id": "native-turn"})
        with patch.dict(sys.modules, fake_modules):
            result = namespace["_execute_tool"]("pocket_context_get", {}, {}, ids, user_task="fixture", enabled_tools=None, skip_tool_execution_middleware=False)
            self.assertIn("capture", json.loads(result))
            self.assertEqual(bridge.calls[0][2].session_id, "native-session")
            # A missing middleware adapter must fail closed even though native dispatch still runs.
            result = namespace["_execute_tool"]("pocket_context_get", {}, {}, ids, user_task="fixture", enabled_tools=None, skip_tool_execution_middleware=True)
            self.assertEqual(json.loads(result)["error"], "context_unavailable")


if __name__ == "__main__": unittest.main()
