# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
"""oaos-governance: Hermes plugin that puts every tool call under OAOS Company governance.

ADR 0001 §3 (R2). A thin client, Python standard library only: it never decides anything
itself. Each tool call goes to the Company governance API (``oaos-company serve``) over its
0600 unix socket:

* ``pre_tool_call``  -> ``POST /company/api/v1/authorize`` with ``tool.<toolset>.<tool>`` or
  ``mcp.<server>.<tool>`` and a SHA-256 digest of the normalised arguments (argument values
  never leave the process). ``allow`` runs the tool; ``pending`` and ``deny`` return
  ``{"action": "block"}`` — never Hermes' own ``approve`` gate, whose approver may be the
  requester (ADR 0001 §3.4).
* ``post_tool_call`` and the session hooks -> ``POST /company/api/v1/audit`` (summaries only).
* ``llm_request`` middleware -> ``POST /company/api/v1/route``; ``model`` is replaced and the
  envelope headers of the Company LLM gateway (``X-OAOS-Profile``, ``X-OAOS-Actor``,
  ``X-OAOS-Task-Class``, ``X-OAOS-Request-Id``, optional ``X-OAOS-Sensitivity``) are added to
  ``extra_headers``. The gateway (ADR 0001 R4, the profile's provider) decides again and
  refuses any request without them, so a failed middleware cannot reach a provider.

Fail closed: a timeout, connection error, bad token or unexpected answer blocks the tool
call. The single exception is a 60-second cache of plain policy allows (the read-only tools
of the bundle) so a short API restart does not stop reading. A route failure sets the model
to ``oaos-route-denied``, which no provider serves.

Configuration (the profile's environment, e.g. ``<HERMES_HOME>/.env``). Under the multiplexing
gateway that ``gateway.profile_routes`` needs, one process serves every member profile and
``os.environ`` is the launch profile's: settings are read through Hermes' profile secret scope
(``agent.secret_scope.get_secret_str``) and the token file through the context-local home
(``hermes_constants.get_hermes_home``), so each routed turn uses its own profile's token
(ADR 0001 R3). Outside Hermes (tests, the owner's CLI) the process environment is used.
``OAOS_GOVERNANCE_TOKEN_FILE`` (default ``<HERMES_HOME>/oaos-governance.token``) or
``OAOS_GOVERNANCE_TOKEN``; ``OAOS_GOVERNANCE_SOCKET`` (default
``~/.config/oaos-company/governance.sock``); ``OAOS_GOVERNANCE_PROFILE`` (default: the Hermes
profile name); ``OAOS_GOVERNANCE_ACTOR`` (only when no gateway actor exists, e.g. the owner's
CLI); ``OAOS_GOVERNANCE_TIMEOUT`` seconds (default 5, at most 25, below Hermes' 30-second hook
limit); ``OAOS_GOVERNANCE_TASK_CLASS`` (routing task, default ``default``);
``OAOS_GOVERNANCE_SENSITIVITY`` (``sensitive`` keeps work off premium models).
"""

import hashlib
import http.client
import json
import logging
import os
import re
import socket
import threading
import time
import unicodedata
import uuid

__version__ = "0.1.0"

API = "/company/api/v1/"
CACHE_TTL_SECONDS = 60
DENIED_MODEL = "oaos-route-denied"
_FAIL_MESSAGE = "Company 거버넌스 확인 실패 — 작업을 차단했습니다(관리자에게 문의하세요)"
_LOG = logging.getLogger("oaos-governance")
_SEGMENT = re.compile(r"[^A-Za-z0-9_-]")
_PROFILE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,63}$")
_SENSITIVE = {
    "ciphertext", "nonce", "token", "secret", "password", "passwd", "key", "body",
    "snippet", "prompt", "apikey", "authorization", "cookie", "csrf", "privatekey",
}
_SENSITIVE_SUFFIX = ("token", "secret", "password", "apikey", "privatekey")
_LONG_VALUE = 1024

_cache_lock = threading.Lock()
_allow_cache = {}


# --- environment ----------------------------------------------------------------------------

def _session_env(name):
    """Hermes' public session context (gateway), then the process environment."""
    try:
        from gateway.session_context import get_session_env
        return get_session_env(name, "") or ""
    except Exception:  # noqa: BLE001 - outside the gateway (CLI, tests)
        return os.environ.get(name, "")


def _setting(name, default=""):
    """A profile setting: Hermes' profile secret scope (multiplexed gateway), else the process
    environment. A scope error (multiplexing with no scope) propagates: callers fail closed."""
    try:
        from agent.secret_scope import get_secret_str
    except Exception:  # noqa: BLE001 - outside Hermes (tests, CLI)
        return os.environ.get(name, default)
    return get_secret_str(name, default) or default


def _hermes_home():
    try:
        from hermes_constants import get_hermes_home
        return str(get_hermes_home())
    except Exception:  # noqa: BLE001 - outside Hermes
        home = os.environ.get("HERMES_HOME")
        return home or os.path.join(os.path.expanduser("~"), ".hermes")


def _profile():
    name = _setting("OAOS_GOVERNANCE_PROFILE", "")
    if not name:
        try:
            from hermes_cli.profiles import current_profile_name
            name = current_profile_name(default=None) or ""
        except Exception:  # noqa: BLE001
            name = ""
    name = name or _session_env("HERMES_SESSION_PROFILE") or "default"
    return name if _PROFILE.match(name) else ""


def _actor():
    return _session_env("HERMES_SESSION_ACTOR_ID") or _setting("OAOS_GOVERNANCE_ACTOR", "")


def _session_key(session_id):
    return _session_env("HERMES_SESSION_KEY") or str(session_id or "") or "local"


def _token():
    token = _setting("OAOS_GOVERNANCE_TOKEN", "")
    if token:
        return token.strip()
    path = _setting("OAOS_GOVERNANCE_TOKEN_FILE", "") or os.path.join(
        _hermes_home(), "oaos-governance.token")
    with open(path, encoding="ascii") as handle:
        return handle.read().strip()


def _socket_path():
    return _setting("OAOS_GOVERNANCE_SOCKET", "") or os.path.join(
        os.path.expanduser("~"), ".config", "oaos-company", "governance.sock")


def _timeout():
    try:
        value = float(_setting("OAOS_GOVERNANCE_TIMEOUT", "5"))
    except Exception:  # noqa: BLE001 - bad number or no scope: the default
        value = 5.0
    return min(max(value, 0.5), 25.0)


# --- transport ------------------------------------------------------------------------------

class _UnixConnection(http.client.HTTPConnection):
    def __init__(self, path, timeout):
        super().__init__("localhost", timeout=timeout)
        self._path = path

    def connect(self):
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(self.timeout)
        try:
            sock.connect(self._path)
        except BaseException:
            sock.close()
            raise
        self.sock = sock


class GovernanceError(Exception):
    """The API could not give a usable answer; callers fail closed."""


def _envelope(session_id):
    profile, actor = _profile(), _actor()
    if not profile or not actor:
        raise GovernanceError("profile or actor unavailable")
    return {
        "actor_id": actor,
        "profile": profile,
        "session_key": _session_key(session_id),
        "request_id": str(uuid.uuid4()),
    }


def _call(route, payload, method="POST"):
    """One API request. Returns the decoded JSON object of a 200 answer."""
    connection = _UnixConnection(_socket_path(), _timeout())
    try:
        headers = {"Authorization": "Bearer " + _token()}
        if method == "POST":
            body = json.dumps(payload, separators=(",", ":"), ensure_ascii=True).encode("ascii")
            headers["Content-Type"] = "application/json"
            connection.request("POST", API + route, body=body, headers=headers)
        else:
            from urllib.parse import urlencode
            connection.request("GET", API + route + "?" + urlencode(payload), headers=headers)
        response = connection.getresponse()
        raw = response.read(65536)
        status = response.status
    except (OSError, http.client.HTTPException, ValueError) as exc:
        raise GovernanceError(type(exc).__name__) from None
    finally:
        connection.close()
    try:
        answer = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        raise GovernanceError("invalid answer") from None
    if not isinstance(answer, dict):
        raise GovernanceError("invalid answer")
    if status != 200:
        raise GovernanceError("status %d %s" % (status, answer.get("reason", "")))
    return answer


# --- actions and digests --------------------------------------------------------------------

def _segment(text):
    value = _SEGMENT.sub("_", str(text))[:64]
    return value or "_"


def _toolset(tool_name):
    try:
        from tools.registry import registry
        return registry.get_toolset_for_tool(tool_name) or ""
    except Exception:  # noqa: BLE001
        return ""


def action_for(tool_name, toolset=None):
    """``tool.<toolset>.<tool>`` or ``mcp.<server>.<tool>`` (Hermes MCP toolsets are
    ``mcp-<server>`` and tool names ``mcp__<server>__<tool>``)."""
    name = str(tool_name or "")
    toolset = _toolset(name) if toolset is None else (toolset or "")
    if toolset.startswith("mcp-"):
        server = toolset[len("mcp-"):]
        prefix = "mcp__" + re.sub(r"[^A-Za-z0-9_]", "_", server) + "__"
        tool = name[len(prefix):] if name.startswith(prefix) else name
        return "mcp.%s.%s" % (_segment(server), _segment(tool))
    if name.startswith("mcp__"):
        parts = name[len("mcp__"):].split("__", 1)
        if len(parts) == 2:
            return "mcp.%s.%s" % (_segment(parts[0]), _segment(parts[1]))
    return "tool.%s.%s" % (_segment(toolset or "unregistered"), _segment(name))


def _sensitive(name):
    folded = re.sub(r"[^a-z0-9]", "", str(name).lower())
    return folded in _SENSITIVE or folded.endswith(_SENSITIVE_SUFFIX)


def _hashed(value):
    text = json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
                      default=str)
    return {"sha256": hashlib.sha256(text.encode("utf-8")).hexdigest()}


def normalise(value, key=None):
    """Canonical form of tool arguments: NFC strings, sorted keys; secret-named values and long
    bodies are replaced by their SHA-256 so even the in-process digest input holds no secret."""
    if key is not None and _sensitive(key):
        return _hashed(value)
    if isinstance(value, dict):
        return {str(k): normalise(v, k) for k, v in sorted(value.items(), key=lambda i: str(i[0]))}
    if isinstance(value, (list, tuple)):
        return [normalise(v) for v in value]
    if isinstance(value, str):
        text = unicodedata.normalize("NFC", value)
        return _hashed(text) if len(text) > _LONG_VALUE else text
    if value is None or isinstance(value, (bool, int, float)):
        return value
    return str(value)


def digest_for(args):
    canonical = json.dumps(normalise(args if isinstance(args, dict) else {}), sort_keys=True,
                           separators=(",", ":"), ensure_ascii=False)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


# --- read-only allow cache ------------------------------------------------------------------

def _cache_key(envelope, action):
    return (envelope["profile"], envelope["actor_id"], action)


def _remember_allow(envelope, action):
    with _cache_lock:
        _allow_cache[_cache_key(envelope, action)] = time.monotonic()


def _cached_allow(envelope, action):
    with _cache_lock:
        seen = _allow_cache.get(_cache_key(envelope, action))
        return seen is not None and time.monotonic() - seen <= CACHE_TTL_SECONDS


def _forget_allow(envelope, action):
    with _cache_lock:
        _allow_cache.pop(_cache_key(envelope, action), None)


# --- hooks ----------------------------------------------------------------------------------

def _block(message):
    return {"action": "block", "message": message}


def pre_tool_call(tool_name="", args=None, session_id="", **_kwargs):
    action = action_for(tool_name)
    envelope = None
    try:
        envelope = _envelope(session_id)
        payload = dict(envelope, action=action, digest=digest_for(args), target=action)
        answer = _call("authorize", payload)
    except Exception as exc:  # noqa: BLE001 - every failure is a block
        if envelope is not None and _cached_allow(envelope, action):
            _LOG.warning("oaos-governance: API unavailable (%s); cached allow for %s",
                         type(exc).__name__, action)
            return None
        _LOG.warning("oaos-governance: blocked %s (%s)", action, type(exc).__name__)
        return _block(_FAIL_MESSAGE)
    decision = answer.get("decision")
    if decision == "allow":
        if answer.get("reason") == "policy_allow":
            _remember_allow(envelope, action)
        return None
    _forget_allow(envelope, action)
    if decision == "pending":
        message = answer.get("message")
        if not isinstance(message, str) or not message:
            message = "관리자 승인 대기 — 승인 후 다시 요청하세요"
        return _block(message)
    return _block("Company 정책에 따라 차단된 작업입니다(%s: %s)"
                  % (action, answer.get("reason") or "deny"))


def _audit(event, session_id, outcome, action=None, reason=None, metadata=None):
    """Observer hooks: best effort; a failure is logged, never raised into Hermes."""
    try:
        payload = dict(_envelope(session_id), event=event, outcome=outcome,
                       metadata=metadata or {})
        if action:
            payload["action"] = action
        if reason:
            payload["reason"] = _segment(reason)[:64]
        _call("audit", payload)
    except Exception as exc:  # noqa: BLE001
        _LOG.warning("oaos-governance: audit %s not recorded (%s)", event, type(exc).__name__)


def post_tool_call(tool_name="", session_id="", duration_ms=None, status=None,
                   error_type=None, **_kwargs):
    ok = status in (None, "", "ok", "success", "completed")
    metadata = {"status": str(status or "ok")[:32]}
    if isinstance(duration_ms, (int, float)):
        metadata["duration_ms"] = int(duration_ms)
    if error_type:
        metadata["error_type"] = str(error_type)[:64]
    _audit("tool_call", session_id, "ok" if ok else "error", action=action_for(tool_name),
           metadata=metadata)


def on_session_start(session_id="", model=None, platform=None, **_kwargs):
    _audit("session_start", session_id, "info",
           metadata={"platform": str(platform or "")[:32], "model": str(model or "")[:128]})


def on_session_end(session_id="", completed=None, failed=None, interrupted=None,
                   turn_exit_reason=None, **_kwargs):
    _audit("session_end", session_id, "info", reason=turn_exit_reason,
           metadata={"completed": bool(completed), "failed": bool(failed),
                     "interrupted": bool(interrupted)})


def _gateway_headers(request, envelope, task, sensitivity):
    """Envelope headers for the Company LLM gateway, merged into ``extra_headers``."""
    headers = request.get("extra_headers")
    headers = dict(headers) if isinstance(headers, dict) else {}
    headers.update({
        "X-OAOS-Profile": envelope["profile"],
        "X-OAOS-Actor": envelope["actor_id"],
        "X-OAOS-Task-Class": task,
        "X-OAOS-Request-Id": envelope["request_id"],
    })
    if sensitivity == "sensitive":
        headers["X-OAOS-Sensitivity"] = "sensitive"
    request["extra_headers"] = headers


def llm_request(request=None, session_id="", **_kwargs):
    """Middleware (sync): the Company routing decision replaces ``model``; the gateway envelope
    headers are added."""
    request = dict(request or {})
    try:
        task = _setting("OAOS_GOVERNANCE_TASK_CLASS", "default") or "default"
        sensitivity = _setting("OAOS_GOVERNANCE_SENSITIVITY", "normal") or "normal"
        envelope = _envelope(session_id)
        payload = dict(envelope, task_class=task)
        if sensitivity == "sensitive":
            payload["sensitivity"] = "sensitive"
        answer = _call("route", payload)
        model = answer.get("model")
        if answer.get("decision") in ("allow", "fallback") and isinstance(model, str) and model:
            request["model"] = model
            _gateway_headers(request, envelope, task, sensitivity)
            return {"request": request, "reason": "company route " + answer["decision"],
                    "source": "oaos-governance"}
        reason = "company route denied"
    except Exception as exc:  # noqa: BLE001
        reason = "company route unavailable (%s)" % type(exc).__name__
    request["model"] = DENIED_MODEL
    return {"request": request, "reason": reason, "source": "oaos-governance"}


def register(ctx):
    ctx.register_hook("pre_tool_call", pre_tool_call)
    ctx.register_hook("post_tool_call", post_tool_call)
    ctx.register_hook("on_session_start", on_session_start)
    ctx.register_hook("on_session_end", on_session_end)
    ctx.register_middleware("llm_request", llm_request)
