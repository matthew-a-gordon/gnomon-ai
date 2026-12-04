'use strict'

// A fake chat endpoint with OpenAI's Chat Completions API, for the client
// tests. It extracts nothing: every step gets the empty answer. A test can
// hold every reply until it calls `release()`, and counts the requests by the
// step they ask for.
//
// The conformance runner uses the scripted model instead
// (gnomon_conformance::endpoint), which the Rust driver serves.

const http = require('node:http')

const KEYS = ['mentions', 'nodes', 'sentences', 'edges', 'judgements', 'labels']

class FakeModel {
  constructor({ hold = false } = {}) {
    this.counts = {}
    this._held = hold
    this._waiting = []
    this._received = []
    this.server = http.createServer((req, res) => {
      let data = ''
      req.on('data', (chunk) => (data += chunk))
      req.on('end', () => this._answer(JSON.parse(data), res))
    })
  }

  async start() {
    await new Promise((resolve) => this.server.listen(0, '127.0.0.1', resolve))
    return this
  }

  get baseUrl() {
    return `http://127.0.0.1:${this.server.address().port}/v1`
  }

  // A configuration whose two chat roles use this endpoint.
  config() {
    const model = { adapter: 'openai', base_url: this.baseUrl, model: 'fake' }
    return { models: { main: model, small: model } }
  }

  // Resolves when the endpoint has received a request.
  received() {
    return new Promise((resolve) => this._received.push(resolve))
  }

  // Sends every held reply, and every later one at once.
  release() {
    this._held = false
    for (const send of this._waiting.splice(0)) send()
  }

  close() {
    this.server.closeAllConnections()
    return new Promise((resolve) => this.server.close(resolve))
  }

  _answer(body, res) {
    const properties = body.response_format.json_schema.schema.properties
    const key = KEYS.find((k) => k in properties) ?? 'summary'
    this.counts[key] = (this.counts[key] ?? 0) + 1
    for (const resolve of this._received.splice(0)) resolve()
    const answer = key === 'summary' ? { summary: 'Known.' } : { [key]: [] }
    const send = () => {
      const reply = JSON.stringify({
        choices: [{ message: { role: 'assistant', content: JSON.stringify(answer) } }],
      })
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(reply)
    }
    if (this._held) this._waiting.push(send)
    else send()
  }
}

module.exports = { FakeModel }
