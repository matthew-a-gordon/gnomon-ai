"""A fake chat endpoint with OpenAI's Chat Completions API, for the tests.

It follows the conformance suite's scripted model in part: each name in
square brackets in an Episode's content is a mention, of the first Node Kind
the request offers, and every other step gets the empty answer. So content
with no brackets writes nothing, and `[Jo] reported a problem.` writes one
Node.

In `hang` mode it holds each request open until the client closes the
connection, and records that it did, which shows a cancelled call dropped its
Rust future. `hang_first=n` holds only the first n requests that way.
"""

from __future__ import annotations

import json
import re
import select
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

KEYS = ("mentions", "nodes", "sentences", "edges", "judgements", "labels")
EPISODE_HEADER = "The Episode, as a JSON string:\n"


def answer(schema: dict, prompt: str) -> dict:
    """The reply to one request, from its JSON Schema and its user turns."""
    properties = schema["properties"]
    if "mentions" in properties:
        kind = properties["mentions"]["items"]["properties"]["kind"]["enum"][0]
        content = ""
        if EPISODE_HEADER in prompt:
            content = json.loads(prompt.split(EPISODE_HEADER, 1)[1].splitlines()[0])
        names = dict.fromkeys(n.strip() for n in re.findall(r"\[([^\]]+)\]", content))
        return {"mentions": [{"name": name, "kind": kind} for name in names]}
    if "summary" in properties:
        return {"summary": "Known from the Episodes."}
    return {next(k for k in KEYS if k in properties): []}


class FakeModel:
    def __init__(self, hang: bool = False, hang_first: int = 0) -> None:
        self.hang = hang
        self.hang_first = hang_first
        self.requests = 0
        self.disconnected = threading.Event()
        self.received = threading.Event()
        self.lock = threading.Lock()
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def do_POST(self) -> None:
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                with owner.lock:
                    owner.requests += 1
                    hold = owner.hang or owner.requests <= owner.hang_first
                owner.received.set()
                if hold:
                    # Readable with no data means the peer closed the socket.
                    while True:
                        readable, _, _ = select.select([self.connection], [], [], 0.05)
                        if readable and not self.connection.recv(1, 2):  # MSG_PEEK
                            owner.disconnected.set()
                            return
                schema = body["response_format"]["json_schema"]["schema"]
                prompt = "\n".join(m["content"] for m in body["messages"] if m["role"] == "user")
                text = json.dumps(answer(schema, prompt))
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
