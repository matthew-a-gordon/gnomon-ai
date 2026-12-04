"""Smoke test of an installed gnomon-ai wheel (#69).

    python smoke.py <version> [<database url>]

Imports the wheel, checks the release it states, and, given a database, calls
run_queue as the worker of one Scope on an empty queue. No model is called.
"""

import sys

import gnomon

# A model configuration for calls that reach no model.
MODEL = {"adapter": "openai", "base_url": "http://127.0.0.1:1/v1", "model": "none"}


def main(version, database_url=None):
    assert gnomon.__version__ == version, (gnomon.__version__, version)
    oldest, newest = gnomon.SCHEMA_VERSIONS
    print(f"gnomon-ai {gnomon.__version__}, gnomon.schema_version {oldest} to {newest}")
    if database_url is None:
        print("no database: import only")
        return
    client = gnomon.Client(
        {"models": {"main": MODEL, "small": MODEL}}, database_url=database_url, tls="plaintext"
    )
    report = client.as_worker(None, "smoke").run_queue_sync()
    print("run_queue:", report)


if __name__ == "__main__":
    main(*sys.argv[1:])
