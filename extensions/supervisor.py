"""Optional two-slot coordinator for trusted local workers with the same snapshot schema.

Calls are serialized. Workers buffer effects and return their state with each reply. They must
not perform external actions. The coordinator can then retry an unfinished call against A's
last acknowledged state. Administrative operations stay outside the public request path.
"""

from http.client import HTTPConnection, HTTPException
import json
from threading import Lock

LIMIT = 4 * 1024 * 1024


def exchange(port, path, body=None):
    conn = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        data = json.dumps(body).encode() if body is not None else None
        if data and len(data) > LIMIT:
            raise ValueError("Oversize request")
        conn.request(
            "GET" if data is None else "POST", path, data, {"Content-Type": "application/json"}
        )
        res = conn.getresponse()
        length = res.getheader("Content-Length", "")
        if (
            res.status != 200
            or res.getheader("Transfer-Encoding")
            or not length.isdecimal()
            or not 0 < int(length) <= LIMIT
        ):
            raise OSError("Invalid response frame")
        raw = res.read(int(length))
        if len(raw) != int(length):
            raise OSError("Truncated response")
        return json.loads(raw)
    finally:
        conn.close()


class Supervisor:
    """A is last-known-good. B must pass health, compatibility and snapshot import."""

    def __init__(self, port):
        self.lock = Lock()
        self.primary = self.active = port
        self.schema = self.health(port)
        self.snapshot = self.validate(exchange(port, "/snapshot"))
        self.failed = False

    @staticmethod
    def health(port):
        meta = exchange(port, "/health")
        if meta.get("ready") is not True or not meta.get("contracts"):
            raise ValueError("Worker unavailable")
        return meta["contracts"]

    def validate(self, snap):
        if set(snap["cell_states"]) != set(self.schema) or not isinstance(snap["causal_log"], list):
            raise ValueError("Incompatible snapshot")
        return snap

    def restore(self, port):
        if self.health(port) != self.schema:
            raise ValueError("Contract mismatch")
        if exchange(port, "/snapshot", self.snapshot) != {"ok": True}:
            raise ValueError("Snapshot import failed")

    def promote(self, port):
        with self.lock:
            if self.failed or self.active != self.primary or port == self.primary:
                raise ValueError("Expected a healthy A and a distinct B")
            self.restore(port)
            self.active = port

    def invoke(self, request):
        with self.lock:
            if self.failed:
                raise RuntimeError("No healthy primary")
            for _ in range(2):
                try:
                    reply = exchange(self.active, "/invoke", request)
                    result = reply["result"]
                    if not isinstance(result, dict) or not result.get("status"):
                        raise ValueError("Invalid worker result")
                    self.snapshot = self.validate(reply["snapshot"])
                    return result
                except (HTTPException, OSError, ValueError, TypeError, KeyError):
                    if self.active == self.primary:
                        self.failed = True
                        raise
                    self.failed = True
                    self.restore(self.primary)
                    self.active = self.primary
                    self.failed = False
            raise RuntimeError("Both slots failed")
