# Vendor responses for the embedder contract tests

These responses are written from the vendors' API documentation (`docs/research/pipeline.md`, sections 5 and 7), not captured from live calls. They show that the adapter reads the documented shape, and not that an endpoint sends it. The data of `openai.json` is out of order, as the shape allows, because the adapter orders it by `index`. Replace a file with a captured response when a live check records it (#47, #48). Remove any key or account ID first.
