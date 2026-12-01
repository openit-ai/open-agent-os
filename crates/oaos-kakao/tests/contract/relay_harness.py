"""Starts one relay implementation on a free loopback port with an isolated database.

Never touches the live relay, database or media directory.

  KAKAO_AGENT_BIN   path to the binary (default target/release/oaos-kakao)
  KAKAO_IMPL        rust (default). `python` runs the same contract against the original Python
                    implementation this crate was ported from (not part of this repository):
                    KAKAO_RELAY_PY, KAKAO_BRIDGE_PY, KAKAO_MCP_PY and KAKAO_MCP_PYTHON name its files.
"""
import json
import os
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]          # repository root
KEY = "isolated-test-only"

PYTHON_LAUNCHER = r"""
import importlib.util, os, sys
spec = importlib.util.spec_from_file_location("relay_under_test", sys.argv[1])
relay = importlib.util.module_from_spec(spec)
spec.loader.exec_module(relay)
relay.DB = os.environ["KAKAO_RELAY_DB"]
relay.MEDIA_DIR = os.environ["KAKAO_RELAY_MEDIA_DIR"]
relay.KEY = os.environ["KAKAO_RELAY_KEY"]
relay.db().close()
relay.ThreadingHTTPServer(("127.0.0.1", int(os.environ["KAKAO_RELAY_PORT"])), relay.H).serve_forever()
"""


def impl():
    return os.environ.get("KAKAO_IMPL", "rust")


def rust_bin():
    return os.environ.get("KAKAO_AGENT_BIN", str(ROOT / "target" / "release" / "oaos-kakao"))


def python_relay():
    return os.environ["KAKAO_RELAY_PY"]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Relay:
    def __init__(self, directory, which=None, key=KEY):
        self.dir = Path(directory)
        self.which = which or impl()
        self.key = key
        self.db = self.dir / "test.db"
        self.media = self.dir / "media"
        self.port = free_port()
        self.url = "http://127.0.0.1:%d" % self.port
        self.proc = None

    def env(self):
        env = dict(os.environ, KAKAO_RELAY_KEY=self.key, KAKAO_RELAY_DB=str(self.db),
                   KAKAO_RELAY_MEDIA_DIR=str(self.media), KAKAO_RELAY_PORT=str(self.port))
        return env

    def start(self):
        if self.which == "python":
            cmd = [sys.executable, "-c", PYTHON_LAUNCHER, python_relay()]
        else:
            cmd = [rust_bin(), "relay"]
        self.proc = subprocess.Popen(cmd, env=self.env(), stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        deadline = time.time() + 10
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("relay exited: " + self.proc.stderr.read().decode(errors="replace")[-500:])
            try:
                with socket.create_connection(("127.0.0.1", self.port), timeout=0.2):
                    return self
            except OSError:
                time.sleep(0.01)
        raise RuntimeError("relay did not start")

    def stop(self):
        if self.proc is not None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
            self.proc.stderr.close()
            self.proc = None

    def req(self, path, data=None, auth=True, raw=None, timeout=25, key=None):
        headers = {"Content-Type": "application/json"}
        if auth:
            headers["Authorization"] = "Bearer " + (key or self.key)
        body = raw if raw is not None else (None if data is None else json.dumps(data).encode())
        request = urllib.request.Request(self.url + path, data=body, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                return response.status, json.load(response)
        except urllib.error.HTTPError as error:
            return error.code, json.load(error)
