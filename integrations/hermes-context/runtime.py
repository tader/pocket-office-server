"""Adapter for deployed Hermes f0d94882; never import a whole gateway for discovery."""
from contextvars import ContextVar
from dataclasses import dataclass
from pathlib import Path
from typing import Callable


class Unavailable(Exception):
    """Safe, fixed public failure; exception details must never reach the model."""


@dataclass(frozen=True)
class Call:
    tool: str
    session_id: str
    tool_call_id: str
    turn_id: str


@dataclass(frozen=True)
class Identity:
    profile: str
    session_id: str
    tool_call_id: str
    turn_id: str


_call: ContextVar[Call | None] = ContextVar("pocket_context_native_call", default=None)


def execution_context(tool_name, args, next_call, **context):
    """Hermes middleware supplies IDs outside model args. Only our names are affected.

    Handler checks repeat the boundary: middleware failure is fail-open in Hermes,
    so registration alone is never the authorization guard.
    """
    if not tool_name.startswith("pocket_context_"):
        return next_call(args)
    call = Call(tool_name, context.get("session_id") or "", context.get("tool_call_id") or "", context.get("turn_id") or "")
    token = _call.set(call)
    try:
        return next_call(args)
    finally:
        _call.reset(token)


class RuntimeAdapter:
    def __init__(self, owner_home: str, home: Callable[[], str], session_env: Callable[[str], str], cancelled: Callable[[], bool] = lambda: False, *, profile: str = "default", bound: Callable[[], str] = lambda: "fixture-bound"):
        self.owner_home = str(Path(owner_home).resolve())
        self.home = home
        self.session_env = session_env
        self.cancelled = cancelled
        self.profile = profile
        self.bound = bound

    @classmethod
    def native(cls, profile, stopped=lambda: False):
        from hermes_constants import get_hermes_home
        from gateway import session_context

        def cancelled():
            if stopped():
                return True
            try:
                from tools.interrupt import is_interrupted
                return is_interrupted()
            except ImportError:
                return True  # Unsupported runtime fails closed, never ambient fallback.

        # bound_session_key has no process-environment fallback. The profile is an
        # explicit per-profile operator setting, guarded by the matching runtime home.
        return cls(str(get_hermes_home()), lambda: str(get_hermes_home()), session_context.get_session_env,
                   cancelled, profile=profile, bound=getattr(session_context, "bound_session_key", lambda: ""))

    def identity(self, tool: str, injected: dict) -> Identity:
        call = _call.get()
        if self.cancelled() or not self.bound() or str(Path(self.home()).resolve()) != self.owner_home:
            raise Unavailable()
        session = injected.get("session_id")
        if not isinstance(session, str) or not session or len(session) > 255 or any(ord(c) < 32 for c in session):
            raise Unavailable()
        if not call or call.tool != tool or call.session_id != session or not call.tool_call_id or not call.turn_id:
            raise Unavailable()
        if self.session_env("HERMES_SESSION_ID") != session or self.session_env("HERMES_SESSION_PLATFORM") != "api_server":
            raise Unavailable()
        profile = self.profile
        if not isinstance(profile, str) or not profile or len(profile) > 128 or any(not (c.isascii() and (c.isalnum() or c in "-_")) for c in profile):
            raise Unavailable()
        return Identity(profile, session, call.tool_call_id, call.turn_id)
