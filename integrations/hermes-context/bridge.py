"""Small bounded read/prepare-only HTTP client. No redirects or automatic retries."""
import json
import time
import uuid
import urllib.error
import urllib.parse
import urllib.request

MAX_RESPONSE = 65536
MAX_REQUEST = 32768


class BridgeFailure(Exception):
    def __init__(self, code="context_bridge_unavailable"):
        self.code = code


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def sanitize(value, secret):
    if isinstance(value, str):
        return value.replace(secret, "[redacted]") if secret else value
    if isinstance(value, list):
        return [sanitize(item, secret) for item in value]
    if isinstance(value, dict):
        return {key: sanitize(item, secret) for key, item in value.items() if key.lower().replace("_", "") not in {"authorization", "token", "bridgetoken", "devicetoken", "password", "apikey", "credentials", "accesstoken", "refreshtoken"}}
    return value


class Bridge:
    def __init__(self, base_url, token, opener=None, cancelled=lambda: False):
        url = urllib.parse.urlsplit(base_url)
        try:
            valid = url.scheme == "https" or url.scheme == "http" and url.hostname in {"localhost", "127.0.0.1", "::1"}
            valid = valid and bool(url.hostname) and url.username is None and url.password is None and not url.query and not url.fragment and url.path in {"", "/"}
        except ValueError:
            valid = False
        if not valid:
            raise BridgeFailure("context_bridge_not_configured")
        self.base = base_url.rstrip("/")
        self.token = token
        self.opener = opener or urllib.request.build_opener(NoRedirect())
        self.cancelled = cancelled

    def request(self, method, route, identity, body=None):
        # Explicit fixed audience; even a programming error cannot call device confirmation routes.
        allowed = method == "GET" and (route == "/v1/context-agent/tools/context" or route.startswith("/v1/context-agent/tools/proposals/")) or method == "POST" and route == "/v1/context-agent/tools/prepare"
        if route.startswith("/v1/context-agent/tools/proposals/"):
            suffix = route.removeprefix("/v1/context-agent/tools/proposals/")
            try:
                allowed = allowed and suffix == str(uuid.UUID(suffix))
            except ValueError:
                allowed = False
        if not allowed or "?" in route or "#" in route or "\r" in route or "\n" in route:
            raise BridgeFailure("context_bridge_route_refused")
        if self.cancelled():
            raise BridgeFailure("context_cancelled")
        secret = self.token()
        if not isinstance(secret, str) or len(secret) < 16 or any(ord(c) < 32 for c in secret):
            raise BridgeFailure("context_bridge_not_configured")
        payload = None if body is None else json.dumps(body, ensure_ascii=False, allow_nan=False).encode("utf-8")
        if payload is not None and len(payload) > MAX_REQUEST:
            raise BridgeFailure("context_request_too_large")
        req = urllib.request.Request(self.base + route, data=payload, method=method, headers={"Authorization": "Bearer " + secret, "X-Hermes-Session-Id": identity.session_id, "X-Hermes-Profile": identity.profile, "Accept": "application/json", "Content-Type": "application/json", "Cache-Control": "no-store", "User-Agent": "PocketOffice/1.0"})
        try:
            with self.opener.open(req, timeout=2.0) as response:
                if not 200 <= response.status < 300:
                    raise BridgeFailure()
                if self.cancelled():
                    raise BridgeFailure("context_cancelled")
                chunks = []
                size = 0
                deadline = time.monotonic() + 2.0
                while True:
                    if self.cancelled():
                        raise BridgeFailure("context_cancelled")
                    if time.monotonic() >= deadline:
                        raise BridgeFailure("context_bridge_timeout")
                    chunk = response.read1(min(8192, MAX_RESPONSE + 1 - size))
                    if not chunk:
                        break
                    chunks.append(chunk)
                    size += len(chunk)
                    if size > MAX_RESPONSE:
                        raise BridgeFailure("context_response_too_large")
                raw = b"".join(chunks)
            if self.cancelled():
                raise BridgeFailure("context_cancelled")
            value = json.loads(raw.decode("utf-8"), parse_constant=lambda _: (_ for _ in ()).throw(ValueError()))
            if not isinstance(value, dict):
                raise ValueError()
            return sanitize(value, secret)
        except BridgeFailure:
            raise
        except urllib.error.HTTPError as error:
            # Never read/log remote error bodies or credentials.
            error.close()
            raise BridgeFailure({401: "context_bridge_auth_required", 403: "context_unavailable", 409: "context_stale_or_conflicting", 410: "context_expired"}.get(error.code, "context_bridge_unavailable")) from None
        except Exception:
            raise BridgeFailure() from None
