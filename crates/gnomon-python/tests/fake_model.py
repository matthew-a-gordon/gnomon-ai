"""A fake chat endpoint with OpenAI's Chat Completions API, for the tests.

It extracts nothing from any Episode, as the Rust conformance runner's model
does. In `hang` mode it holds each request open until the client closes the
connection, and records that it did, which shows a cancelled call dropped its
Rust future.
"""

from __future__ import annotations

import json
import select
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

KEYS = ("mentions", "nodes", "sentences", "edges")


class FakeModel:
    def __init__(self, hang: bool = False) -> None:
        self.hang = hang
        self.requests = 0
        self.disconnected = threading.Event()
        self.received = threading.Event()
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def do_POST(self) -> None:
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                owner.requests += 1
                owner.received.set()
                if owner.hang:
                    # Readable with no data means the peer closed the socket.
                    while True:
                        readable, _, _ = select.select([self.connection], [], [], 0.05)
                        if readable and not self.connection.recv(1, 2):  # MSG_PEEK
                            owner.disconnected.set()
                            return
                properties = body["response_format"]["json_schema"]["schema"]["properties"]
                key = next(k for k in KEYS if k in properties)
                text = json.dumps({key: []})
                reply = json.dumps({"choices": [{"message": {"content": text}}]}).encode()
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(reply)))
                self.end_headers()
                self.wfile.write(reply)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.server.server_address[1]}/v1"

    def config(self) -> dict:
        """A configuration whose two chat roles use this endpoint."""
        model = {"adapter": "openai", "base_url": self.base_url, "model": "fake"}
        return {"models": {"main": model, "small": model}}

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
