'use strict'

// A fake chat endpoint with OpenAI's Chat Completions API, for the client
// tests. It follows the conformance suite's scripted model in part: each name
// in square brackets in an Episode's content is a mention, of the first Node
// Kind the request offers, and every other step gets the empty answer. So
// content with no brackets writes nothing, and `[Jo] reported a problem.`
// writes one Node.
//
// A test can hold every reply until it calls `release()`, or never answer the
// first `holdFirst` requests at all, and it counts the requests by the step
// they ask for.
//
// The conformance runner uses the scripted model instead
// (gnomon_conformance::endpoint), which the Rust driver serves.

const http = require('node:http')

const KEYS = ['mentions', 'nodes', 'sentences', 'edges', 'judgements', 'labels']
const EPISODE_HEADER = 'The Episode, as a JSON string:\n'

// The reply to one request, from its JSON Schema and its user turns.
function answer(key, properties, prompt) {
  if (key === 'mentions') {
    const kind = properties.mentions.items.properties.kind.enum[0]
    const at = prompt.indexOf(EPISODE_HEADER)
    const content = at < 0 ? '' : JSON.parse(prompt.slice(at + EPISODE_HEADER.length).split('\n')[0])
    const names = [...new Set([...content.matchAll(/\[([^\]]+)\]/g)].map((m) => m[1].trim()))]
    return { mentions: names.map((name) => ({ name, kind })) }
  }
  if (key === 'summary') return { summary: 'Known.' }
  return { [key]: [] }
}

class FakeModel {
  constructor({ hold = false, holdFirst = 0 } = {}) {
    this.counts = {}
    this.requests = 0
    this._held = hold
    this._holdFirst = holdFirst
    this._waiting = []
    this._received = []
    this._disconnected = []
    this._disconnects = 0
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

  // Resolves once the client has closed the connection of a request it never
  // got an answer to.
  disconnected() {
    if (this._disconnects > 0) return Promise.resolve()
    return new Promise((resolve) => this._disconnected.push(resolve))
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
    const prompt = body.messages
      .filter((m) => m.role === 'user')
      .map((m) => m.content)
      .join('\n')
    this.requests += 1
    this.counts[key] = (this.counts[key] ?? 0) + 1
    for (const resolve of this._received.splice(0)) resolve()
    if (this._holdFirst > 0) {
      this._holdFirst -= 1
      res.on('close', () => {
        this._disconnects += 1
        for (const resolve of this._disconnected.splice(0)) resolve()
      })
      return
    }
    const send = () => {
      const reply = JSON.stringify({
        choices: [{ message: { role: 'assistant', content: JSON.stringify(answer(key, properties, prompt)) } }],
      })
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(reply)
    }
    if (this._held) this._waiting.push(send)
    else send()
  }
}

module.exports = { FakeModel }
