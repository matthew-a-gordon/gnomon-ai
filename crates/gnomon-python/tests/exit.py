"""An async call, then the interpreter's exit, which must end with status 0.

An async call's result reaches the event loop from a thread of the binding's
runtime. That thread is still inside Python for a moment after the awaiting
code sees the result, so a script whose last act is an async call used to
exit while it ran, and the process died with SIGSEGV in about one run in
twenty. The binding now waits for that thread at exit.

    python exit.py <database-url>

The Rust driver, `crates/gnomon/tests/conformance_python.rs`, runs this many
times and checks that every run exits 0.
"""

from __future__ import annotations

import asyncio
import sys
import uuid

import gnomon

# The call below asks no model, so the models need not answer.
MODEL = {"adapter": "openai", "base_url": "http://127.0.0.1:9", "model": "unused"}

if __name__ == "__main__":
    config = {"models": {"main": MODEL, "small": MODEL}}
    client = gnomon.Client(config, database_url=sys.argv[1], tls="plaintext")
    tenant = str(uuid.uuid4())
    caller = client.as_user(
        {
            "sub": str(uuid.uuid4()),
            "role": "authenticated",
            "app_metadata": {"tenant_id": tenant, "scopes": ["exit"]},
        }
    )

    async def last() -> None:
        await caller.kind_schemas()

    asyncio.run(last())
