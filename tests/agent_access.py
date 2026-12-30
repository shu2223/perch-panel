"""Exercise the Docker boundary over HTTP without a local Docker daemon."""
import http.client
from contextlib import closing
import importlib.util
import threading
import unittest
from pathlib import Path
from http.server import ThreadingHTTPServer

path = Path(__file__).resolve().parents[1] / "deploy/docker-read.py"
spec = importlib.util.spec_from_file_location("gateway", path)
gateway = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gateway)


class ReadAccess(unittest.TestCase):
    def test_read_errors(self):
        failures = iter([PermissionError(), ConnectionRefusedError(), TimeoutError(),
                         http.client.BadStatusLine("invalid")])

        class Handler(gateway.Reader):
            def fetch(self, target):
                raise next(failures)

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        for status in [403, 503, 504, 500]:
            with closing(http.client.HTTPConnection(*server.server_address)) as c:
                c.request("GET", "/version")
                response = c.getresponse()
                self.assertEqual(response.status, status)
                self.assertNotIn(b"invalid", response.read())

    def test_read_contract(self):
        seen = []

        class Handler(gateway.Reader):
            def fetch(self, target):
                seen.append(target)
                return 200, "application/json", b"[]"

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.addCleanup(server.server_close)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)

        def request(method, path):
            with closing(http.client.HTTPConnection(*server.server_address)) as c:
                c.request(method, path, headers={"X-Extra": "ignored"})
                r = c.getresponse()
                r.read()
                return r.status

        container = "/v1.48/containers/" + "b" * 64
        for path in ("/version", "/v1.48/containers/json?all=true", container+"/logs?follow=true",
                     container+"/stats?stream=true", "/volumes", "/networks", "/images/json"):
            self.assertEqual(request("GET", path), 200)
        self.assertIn("tail=100", seen[2])
        self.assertIn("stream=false", seen[3])
        approved = list(seen)
        for path in (container+"/archive?path=/etc", container+"/json", container+"/export",
                     "/events", "/build", "/v1.48/../exec", "/%2fcontainers/json", "/secrets"):
            self.assertEqual(request("GET", path), 403)
        for verb in ("POST", "PUT", "DELETE", "PATCH", "CONNECT"):
            self.assertGreaterEqual(request(verb, "/containers/json"), 400)
        self.assertEqual(seen, approved)


if __name__ == "__main__":
    unittest.main()
