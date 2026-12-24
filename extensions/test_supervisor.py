"""Two disposable loopback HTTP worker processes, each running a real SMART VM."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import ctypes
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import multiprocessing
import os
import unittest

from control import EX, call, demo, get, install, public, runtime
from supervisor import Supervisor
from test_control import PRICE, ORDER


def worker(pipe, pk, bundle, fault):
    env = demo.load_envelope(EX / "envelope.smart")
    with runtime(pk, env) as rt:
        install(rt, bundle)
        rt.lib.smart_import_snapshot.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
        rt.lib.smart_import_snapshot.restype = ctypes.c_void_p

        def snapshot():
            return get(rt, "export_snapshot")["snapshot"]

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def respond(self, obj, cut=False):
                raw = json.dumps(obj).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                if cut:
                    self.wfile.write(raw[: len(raw) // 2])
                    self.wfile.flush()
                    os._exit(77)  # Only this disposable child, between headers and body completion.
                self.wfile.write(raw)

            def do_GET(self):
                if self.path == "/health":
                    spec = env[1]["spec_hash"] if fault != "schema" else "incompatible"
                    self.respond({"ready": True, "contracts": {PRICE: spec}})
                elif self.path == "/snapshot":
                    self.respond(snapshot())
                else:
                    self.send_error(404)

            def do_POST(self):
                size = int(self.headers["Content-Length"])
                if not 0 < size <= 4194304:
                    return self.send_error(413)
                obj = json.loads(self.rfile.read(size))
                if self.path == "/snapshot":
                    call(rt, "import_snapshot", obj)
                    self.respond({"ok": True})
                elif self.path == "/invoke":
                    result = rt.invoke(PRICE, obj)["result"]
                    snap = snapshot()
                    self.respond(
                        {"result": result, "snapshot": snap},
                        fault == "truncate" and len(snap["causal_log"]) == 3,
                    )
                else:
                    self.send_error(404)

        with HTTPServer(("127.0.0.1", 0), Handler) as server:
            pipe.send(server.server_port)
            server.serve_forever()


@contextmanager
def launch(version, fault=None):
    ctx = multiprocessing.get_context("spawn")
    recv, send = ctx.Pipe(False)
    sk = demo.Ed25519PrivateKey.generate()
    b = demo.admit_patch(
        sk, demo.load_envelope(EX / "envelope.smart"), EX / f"impl_v{version}.smart"
    )
    p = ctx.Process(target=worker, args=(send, public(sk), b, fault))
    p.start()
    send.close()
    try:
        if not recv.poll(10):
            raise TimeoutError("Slot start failed")
        yield recv.recv(), p
    finally:
        recv.close()
        if p.is_alive():
            p.terminate()
        p.join(timeout=5)


class HandoffTests(unittest.TestCase):
    def test_schema_mismatch_keeps_primary(self):
        with launch(1) as (a, _), launch(2, "schema") as (b, _):
            host = Supervisor(a)
            with self.assertRaisesRegex(ValueError, "Contract mismatch"):
                host.promote(b)
            self.assertEqual(host.invoke(ORDER)["version"], 1)

    def test_exit_and_incomplete_reply(self):
        for failure in ("kill", "truncate"):
            with self.subTest(failure=failure), launch(1) as (a, _), launch(2, failure) as (
                b,
                child,
            ):
                host = Supervisor(a)
                self.assertEqual(host.invoke(ORDER)["output"]["discount"], 0)
                host.promote(b)
                self.assertEqual(host.invoke(ORDER)["output"]["discount"], 1500)
                if failure == "kill":
                    child.kill()
                    child.join(5)
                with ThreadPoolExecutor(max_workers=8) as pool:
                    replies = list(pool.map(host.invoke, [ORDER] * 32))
                self.assertEqual(host.active, a)
                self.assertTrue(all(r["status"] == "ok" and r["version"] == 1 for r in replies))
                self.assertEqual(len(host.snapshot["causal_log"]), 34)
                self.assertEqual(
                    host.snapshot["cell_states"][PRICE]["invocations"]["data"],
                    {"type": "Int", "value": 34},
                )
                if failure == "truncate":
                    child.join(5)
                    self.assertEqual(child.exitcode, 77)
