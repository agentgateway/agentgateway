#!/usr/bin/env python3
"""End-to-end smoke test for OpenAI-style JSON errors on LLM routes.

Starts the real `agentgateway` binary (the same `agentgateway -f <config>` invocation the
examples/ READMEs use) with a generated config, plus two local mock upstreams, then sends real HTTP
requests and checks the error responses:

  * AI routes (an `ai` backend) must return OpenAI-style JSON errors for 401/403/400/429/504, with
    the status, `error.type`/`error.code`, and the relevant headers preserved.
  * Plain (non-AI) routes with the same policies must keep their plaintext bodies.

Only the Python standard library is used. Usage:

    cargo build -p agentgateway-app
    python3 tools/smoke_openai_errors.py            # uses target/debug/agentgateway
    python3 tools/smoke_openai_errors.py --bin target/release/agentgateway
    python3 tools/smoke_openai_errors.py --build    # runs `cargo build -p agentgateway-app` first

Exit status is 0 only if every case passed.
"""

import argparse
import http.client
import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHAT_PATH = "/v1/chat/completions"
CHAT_BODY = json.dumps(
    {"model": "gpt-4o-mini", "messages": [{"role": "user", "content": "hi"}]}
)
COMPLETION = json.dumps(
    {
        "id": "chatcmpl-smoke",
        "object": "chat.completion",
        "created": 1,
        "model": "gpt-4o-mini",
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop",
            }
        ],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    }
).encode()

# Messages are the gateway's client-safe `external_message()` strings.
OPENAI_ERRORS = {
    400: ("invalid_request_error", "invalid_request"),
    401: ("invalid_request_error", "invalid_api_key"),
    403: ("permission_error", "authorization_failed"),
    429: ("rate_limit_error", "rate_limit_exceeded"),
    504: ("timeout_error", "request_timeout"),
}
MESSAGES = {
    401: "authentication failed",
    403: "authorization failed",
    429: "rate limit exceeded",
    504: "request timeout",
}


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Mock(ThreadingHTTPServer):
    """A tiny upstream. `delay` seconds before answering; counts requests."""

    daemon_threads = True

    def __init__(self, delay):
        class Handler(BaseHTTPRequestHandler):
            def _serve(self):
                length = int(self.headers.get("content-length") or 0)
                if length:
                    self.rfile.read(length)
                self.server.hits += 1
                time.sleep(self.server.delay)
                try:
                    self.send_response(200)
                    self.send_header("content-type", "application/json")
                    self.send_header("content-length", str(len(COMPLETION)))
                    self.end_headers()
                    self.wfile.write(COMPLETION)
                except OSError:
                    pass  # the gateway gave up (timeout case)

            do_GET = do_POST = _serve

            def log_message(self, *args):
                pass

        super().__init__(("127.0.0.1", 0), Handler)
        self.delay = delay
        self.hits = 0
        threading.Thread(target=self.serve_forever, daemon=True).start()

    @property
    def addr(self):
        return f"127.0.0.1:{self.server_address[1]}"


def ai_backend(upstream):
    return [
        {
            "ai": {
                "name": "openai",
                "provider": {"openAI": {"model": "gpt-4o-mini"}},
                "hostOverride": upstream,
            }
        }
    ]


def plain_backend(upstream):
    return [{"host": upstream}]


API_KEYS = {"keys": [{"key": "sk-good", "metadata": {}}], "mode": "strict"}
JWT = {
    "mode": "strict",  # the default (optional) lets token-less requests through
    "issuer": "agentgateway.dev",
    "audiences": ["test.agentgateway.dev"],
    # Relative to the folder the binary runs from (the repo root), as in examples/.
    "jwks": {"file": "./manifests/jwt/pub-key"},
}
RATE_LIMIT = [{"maxTokens": 1, "tokensPerFill": 1, "fillInterval": "60s"}]


def build_config(fast, slow):
    """Returns (config dict, {scenario: port}). One bind per scenario so each has its own policies."""
    ports = {}
    binds = []

    def add(name, backends, route_policies=None, gateway_policies=None):
        port = free_port()
        ports[name] = port
        # Listener-level (gateway) policies attach by listener name, so every listener needs its own;
        # otherwise a policy on one bind would apply to all of them.
        listener = {"name": f"listener-{name}", "routes": [{"name": name, "backends": backends}]}
        if route_policies:
            listener["routes"][0]["policies"] = route_policies
        if gateway_policies:
            listener["policies"] = gateway_policies
        binds.append({"port": port, "listeners": [listener]})

    for kind, backend in (("ai", ai_backend), ("plain", plain_backend)):
        add(f"{kind}-apikey", backend(fast.addr), {"apiKey": API_KEYS})
        add(f"{kind}-jwt", backend(fast.addr), {"jwtAuth": JWT})
        add(f"{kind}-gateway-apikey", backend(fast.addr), None, {"apiKey": API_KEYS})
        add(
            f"{kind}-authz",
            backend(fast.addr),
            {"authorization": {"rules": [{"deny": "true"}]}},
        )
        add(f"{kind}-ratelimit", backend(fast.addr), {"localRateLimit": RATE_LIMIT})
        add(
            f"{kind}-timeout",
            backend(slow.addr),
            {"timeout": {"requestTimeout": "500ms"}},
        )
    add("ai-plain", ai_backend(fast.addr))  # no policies: malformed-body case

    ports["_admin"], ports["_stats"], ports["_ready"] = (free_port() for _ in range(3))
    config = {
        "config": {
            "adminAddr": f"127.0.0.1:{ports['_admin']}",
            "statsAddr": f"127.0.0.1:{ports['_stats']}",
            "readinessAddr": f"127.0.0.1:{ports['_ready']}",
        },
        "binds": binds,
    }
    return config, ports


class Resp:
    def __init__(self, status, headers, body):
        self.status, self.headers, self.body = status, headers, body

    def header(self, name):
        return self.headers.get(name.lower())

    def json(self):
        try:
            return json.loads(self.body)
        except ValueError:
            return None


def send(port, method="POST", path=CHAT_PATH, body=CHAT_BODY, headers=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
    try:
        h = {"content-type": "application/json"}
        h.update(headers or {})
        conn.request(method, path, body=body if method != "GET" else None, headers=h)
        r = conn.getresponse()
        return Resp(r.status, {k.lower(): v for k, v in r.getheaders()}, r.read())
    finally:
        conn.close()


class Failure(Exception):
    pass


def check(cond, msg):
    if not cond:
        raise Failure(msg)


def expect_openai(resp, status, extra_headers=()):
    check(resp.status == status, f"status {resp.status}, want {status}; body={resp.body[:200]!r}")
    check(
        resp.header("content-type") == "application/json",
        f"content-type {resp.header('content-type')!r}, want application/json",
    )
    body = resp.json()
    check(
        isinstance(body, dict) and isinstance(body.get("error"), dict),
        f"body is not an {{'error': {{...}}}} object: {resp.body[:200]!r}",
    )
    err = body["error"]
    kind, code = OPENAI_ERRORS[status]
    check(err.get("type") == kind, f"error.type {err.get('type')!r}, want {kind!r}")
    check(err.get("code") == code, f"error.code {err.get('code')!r}, want {code!r}")
    check("param" in err, "error.param missing")
    check(
        isinstance(err.get("message"), str) and err["message"],
        f"error.message missing/empty: {err.get('message')!r}",
    )
    if status in MESSAGES:
        check(
            err["message"] == MESSAGES[status],
            f"error.message {err['message']!r}, want {MESSAGES[status]!r}",
        )
    for name, want in extra_headers:
        got = resp.header(name)
        check(got is not None, f"header {name} missing")
        if want is not None:
            check(got.startswith(want), f"header {name}={got!r}, want prefix {want!r}")


def expect_plain(resp, status, extra_headers=()):
    check(resp.status == status, f"status {resp.status}, want {status}; body={resp.body[:200]!r}")
    ct = resp.header("content-type") or ""
    check(ct.startswith("text/plain"), f"content-type {ct!r}, want text/plain")
    body = resp.json()
    check(
        not (isinstance(body, dict) and "error" in body),
        f"plain route unexpectedly returned a JSON error: {resp.body[:200]!r}",
    )
    for name, want in extra_headers:
        got = resp.header(name)
        check(got is not None, f"header {name} missing")
        if want is not None:
            check(got.startswith(want), f"header {name}={got!r}, want prefix {want!r}")


RL_HEADERS = (("retry-after", None), ("x-ratelimit-limit", "1"), ("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", None))
BAD_KEY = {"authorization": "Bearer sk-bad"}


def build_cases(ports):
    cases = []

    def case(name, fn):
        cases.append((name, fn))

    for kind, expect in (("ai", expect_openai), ("plain", expect_plain)):
        label = "AI   " if kind == "ai" else "plain"
        case(
            f"{label} 401 route API key",
            lambda e=expect, k=kind: e(send(ports[f"{k}-apikey"], headers=BAD_KEY), 401),
        )
        case(
            f"{label} 401 route JWT (WWW-Authenticate kept)",
            lambda e=expect, k=kind: e(
                send(ports[f"{k}-jwt"]), 401, (("www-authenticate", "Bearer"),)
            ),
        )
        case(
            f"{label} 401 gateway-level API key",
            lambda e=expect, k=kind: e(send(ports[f"{k}-gateway-apikey"], headers=BAD_KEY), 401),
        )
        case(
            f"{label} 403 authorization deny",
            lambda e=expect, k=kind: e(send(ports[f"{k}-authz"]), 403),
        )

        def rate_limit(e=expect, k=kind):
            first = send(ports[f"{k}-ratelimit"])  # consumes the only token
            check(first.status == 200, f"first request status {first.status}, want 200")
            e(send(ports[f"{k}-ratelimit"]), 429, RL_HEADERS)

        case(f"{label} 429 local rate limit (Retry-After, x-ratelimit-* kept)", rate_limit)
        case(
            f"{label} 504 request timeout (slow upstream)",
            lambda e=expect, k=kind: e(send(ports[f"{k}-timeout"]), 504),
        )

    case(
        "AI    400 malformed JSON body",
        lambda: expect_openai(send(ports["ai-plain"], body="{not json"), 400),
    )
    return cases


def wait_ready(proc, ports, deadline=60):
    end = time.time() + deadline
    probe = [ports["ai-plain"], ports["plain-timeout"]]
    while time.time() < end:
        if proc.poll() is not None:
            raise RuntimeError(f"agentgateway exited early with status {proc.returncode}")
        try:
            for p in probe:
                socket.create_connection(("127.0.0.1", p), timeout=0.5).close()
            return
        except OSError:
            time.sleep(0.2)
    raise RuntimeError("agentgateway did not start listening in time")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", default=os.path.join(REPO, "target/debug/agentgateway"))
    ap.add_argument("--build", action="store_true", help="run `cargo build -p agentgateway-app` first")
    ap.add_argument("--keep-logs", action="store_true", help="print the gateway log even if everything passes")
    args = ap.parse_args()

    if args.build:
        subprocess.run(["cargo", "build", "-p", "agentgateway-app"], cwd=REPO, check=True)
    if not os.path.exists(args.bin):
        sys.exit(f"{args.bin} not found; run `cargo build -p agentgateway-app` or pass --build/--bin")

    fast, slow = Mock(delay=0), Mock(delay=3)
    config, ports = build_config(fast, slow)
    tmp = tempfile.mkdtemp(prefix="agw-smoke-")
    cfg_path = os.path.join(tmp, "config.yaml")
    log_path = os.path.join(tmp, "gateway.log")
    with open(cfg_path, "w") as f:
        json.dump(config, f, indent=2)  # JSON is valid YAML

    proc = None
    results = []
    try:
        with open(log_path, "w") as log:
            proc = subprocess.Popen(
                [args.bin, "-f", cfg_path],
                cwd=REPO,
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=True,  # own process group, so cleanup kills children too
            )
        wait_ready(proc, ports)
        for name, fn in build_cases(ports):
            try:
                fn()
                results.append((name, True, ""))
            except Failure as e:
                results.append((name, False, str(e)))
            except Exception as e:  # connection errors etc. are failures, not crashes
                results.append((name, False, f"{type(e).__name__}: {e}"))
    except Exception as e:
        results.append(("startup", False, str(e)))
    finally:
        if proc is not None and proc.poll() is None:
            os.killpg(proc.pid, signal.SIGTERM)
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()
        fast.shutdown()
        slow.shutdown()

    width = max(len(n) for n, _, _ in results)
    for name, ok, detail in results:
        print(f"{'PASS' if ok else 'FAIL'}  {name.ljust(width)}" + (f"  -- {detail}" if detail else ""))
    failed = [r for r in results if not r[1]]
    print(f"\n{len(results) - len(failed)}/{len(results)} passed")
    print(
        "\nNOT covered by this script (needs infrastructure or is untestable locally):\n"
        "  - UpstreamCallTimeout from a connect timeout (only the request-timeout 504 is exercised)\n"
        "  - 429 from a remote rate limit service (needs an RLS gRPC server)\n"
        "  - gateway-level classification for a route that mixes AI and non-AI backends\n"
        "  - gateway-level JWT / ext_authz (only gateway-level API key is exercised)"
    )
    if failed or args.keep_logs:
        print(f"\ngateway log: {log_path}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
