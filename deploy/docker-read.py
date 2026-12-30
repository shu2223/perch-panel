#!/usr/bin/python3
"""Socket-activated local Docker reader. Build each upstream request from scratch."""
import http.client
from http.server import BaseHTTPRequestHandler
from pathlib import Path
import re
import socket
import socketserver
import threading

LIMIT = 16 * 1024 * 1024
LISTS = {
    "/version": "/version",
    "/containers/json": "/containers/json?all=true",
    "/images/json": "/images/json",
    "/networks": "/networks",
    "/volumes": "/volumes",
}


def endpoint(path):
    route = path.partition("?")[0]
    match = re.fullmatch(r"(/v1\.[0-9]{1,3})?(/.+)", route)
    if not match:
        return None
    version, route = match.groups("")
    if route in LISTS:
        return version + LISTS[route]
    item = re.fullmatch(r"/containers/[0-9a-f]{64}/(logs|stats)", route)
    if not item:
        return None
    query = ("stdout=true&stderr=true&timestamps=true&tail=100&follow=false"
             if item[1] == "logs" else "stream=false&one-shot=true")
    return version + route + "?" + query


class Reader(BaseHTTPRequestHandler):
    timeout = 5

    def log_message(self, *args):
        pass  # Do not log request paths or daemon responses.

    def fetch(self, target):
        daemon = http.client.HTTPConnection("localhost")
        try:
            daemon.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            daemon.sock.settimeout(8)
            daemon.sock.connect("/var/run/docker.sock")
            daemon.request("GET", target, headers={"Connection": "close"})
            response = daemon.getresponse()
            if response.status != 200:
                return response.status, "application/json", b'{"message":"Docker read failed"}'
            body = response.read(LIMIT + 1)
            if len(body) > LIMIT:
                return 413, "text/plain", b""
            return 200, response.getheader("Content-Type", "application/json"), body
        finally:
            daemon.close()

    def do_GET(self):
        self.close_connection = True
        target = endpoint(self.path)
        if not target:
            self.send_error(403)
            return
        try:
            code, mime, body = self.fetch(target)
        except FileNotFoundError:
            installed = any(Path(p).exists() for p in (
                "/usr/bin/dockerd", "/usr/local/bin/dockerd", "/lib/systemd/system/docker.service",
                "/etc/systemd/system/docker.service"))
            self.send_error(503 if installed else 502)
            return
        except PermissionError:
            self.send_error(403)
            return
        except TimeoutError:
            self.send_error(504)
            return
        except ConnectionRefusedError:
            self.send_error(503)
            return
        except (OSError, http.client.HTTPException):
            self.send_error(500)
            return
        self.send_response(code)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    class Server(socketserver.ThreadingUnixStreamServer):
        daemon_threads = True
        slots = threading.BoundedSemaphore(12)

        def process_request(self, request, address):
            if not self.slots.acquire(blocking=False):
                self.shutdown_request(request)
                return
            super().process_request(request, address)

        def process_request_thread(self, request, address):
            try:
                super().process_request_thread(request, address)
            finally:
                self.slots.release()

    with Server("", Reader, bind_and_activate=False) as server:
        server.socket.close()
        server.socket = socket.socket(fileno=3)
        server.serve_forever()
