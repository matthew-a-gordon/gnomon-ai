'use strict'

// Tests of the callbacks (#59): the chat model, the embedder and the reranker
// replaced with JS async functions. The Rust driver
// crates/gnomon/tests/conformance_node.rs runs them with
// GNOMON_TEST_NODE_DATABASE_URL naming a migrated database and
// GNOMON_TEST_SCRIPTED_MODEL_URL the conformance suite's scripted model, which
// the model function asks, so the Pipeline writes the graph the built-in
// adapter would write.

const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const { test } = require('node:test')
const { Client, ModelRefused } = require('gnomon-ai')

const DATABASE_URL = process.env.GNOMON_TEST_NODE_DATABASE_URL
const SCRIPTED_URL = process.env.GNOMON_TEST_SCRIPTED_MODEL_URL
// The test database's embedding dimension.
const DIMENSION = 1536
const EPISODE = {
  scope: 'support',
  content: '[Ada] met [Babbage] and [Lovelace].',
  reference_time: '2026-03-01T09:00:00Z',
}

function needsDatabase() {
  assert.ok(DATABASE_URL, 'set GNOMON_TEST_NODE_DATABASE_URL to a migrated database')
  assert.ok(SCRIPTED_URL, 'set GNOMON_TEST_SCRIPTED_MODEL_URL to the scripted model')
  return DATABASE_URL
}

// The request sent to the scripted model in OpenAI's Chat Completions shape,
// as a consumer's function would send it to a provider.
async function askScripted(request) {
  const messages = [{ role: 'system', content: request.instructions }]
  for (const m of request.messages) messages.push({ role: m.author, content: m.text })
  const response = await fetch(`${SCRIPTED_URL}/chat/completions`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      messages,
      response_format: { type: 'json_schema', json_schema: { name: 'reply', schema: request.schema } },
    }),
  })
  return (await response.json()).choices[0].message.content
}

function vector(text) {
  const v = new Float32Array(DIMENSION)
  let sum = 0
  for (const c of text) sum += c.codePointAt(0)
  v[sum % DIMENSION] = 1
  return v
}

// The three functions, which count their calls.
function roles() {
  const calls = { model: 0, embedder: 0, reranker: 0, kinds: new Set(), queries: [] }
  return {
    calls,
    async model(request) {
      calls.model += 1
      assert.deepEqual(Object.keys(request).sort(), ['instructions', 'messages', 'role', 'schema'])
      return askScripted(request)
    },
    async embedder(texts, kind) {
      calls.embedder += 1
      calls.kinds.add(kind)
      return texts.map(vector)
    },
    async reranker(query, documents) {
      calls.reranker += 1
      calls.queries.push(query)
      // The last document first.
      return documents.map((_, index) => ({ index, score: index }))
    },
  }
}

function claims(tenant) {
  return { sub: crypto.randomUUID(), role: 'authenticated', app_metadata: { tenant_id: tenant, scopes: ['support'] } }
}

function client(options) {
  return new Client({}, { databaseUrl: DATABASE_URL, tls: 'plaintext', ...options })
}

function callerFor(options) {
  const tenant = crypto.randomUUID()
  return { caller: client(options).asUser(claims(tenant)), tenant }
}

function stage(added, name) {
  return added.stages.find((s) => s.stage === name)?.status
}

class StatusError extends Error {
  constructor(status) {
    super(`status ${status}`)
    this.status = status
  }
}

const never = () => new Promise(() => {})

test('ModelRefused is an Error that carries its reason', () => {
  const refused = new ModelRefused('policy')
  assert.ok(refused instanceof Error)
  assert.equal(refused.name, 'ModelRefused')
  assert.equal(refused.reason, 'policy')
})

test('a role must be a function and the deadline positive', () => {
  const databaseUrl = 'host=127.0.0.1 port=1 dbname=x user=x'
  assert.throws(() => new Client({}, { databaseUrl, model: 'not a function' }), TypeError)
  for (const callbackDeadlineMs of [0, -1, Number.NaN]) {
    assert.throws(
      () => new Client({}, { databaseUrl, model: roles().model, callbackDeadlineMs }),
      { code: 'InvalidArg', message: /callbackDeadlineMs must be a positive number/ },
    )
  }
  assert.throws(
    () => new Client({}, { databaseUrl, embedder: roles().embedder, embedderMaxBatch: 0 }),
    { code: 'InvalidArg', message: /embedderMaxBatch must be at least 1/ },
  )
  // A model function stands in for the configuration's chat roles.
  new Client({}, { databaseUrl, model: roles().model })
})

test('each role can be an async function', async () => {
  needsDatabase()
  const r = roles()
  const { caller, tenant } = callerFor({ model: r.model, embedder: r.embedder, reranker: r.reranker })
  const added = await caller.addEpisode({ ...EPISODE, tenant })
  assert.equal(added.complete, true, JSON.stringify(added))
  assert.equal(stage(added, 'embeddings'), 'written')
  const found = await caller.context({ query: 'Ada', tenant })
  assert.equal(found.embedded, true)
  assert.equal(found.reranked, true)
  assert.ok(found.rows.length > 1)
  assert.ok(r.calls.model > 0)
  assert.ok(r.calls.embedder > 0)
  assert.deepEqual([...r.calls.kinds].sort(), ['document', 'query'])
  assert.deepEqual(r.calls.queries, ['Ada'])
})

test('an error thrown in a model function is retried by the adapters rules', async () => {
  needsDatabase()
  const r = roles()
  let failures = 1
  const flaky = async (request) => {
    if (failures > 0) {
      failures -= 1
      throw new TypeError("Jo's Episode text")
    }
    return r.model(request)
  }
  const { caller, tenant } = callerFor({ model: flaky })
  const added = await caller.addEpisode({ ...EPISODE, tenant })
  assert.equal(added.complete, true, JSON.stringify(added))
  assert.equal(failures, 0)
})

test('a permanent error in a model function fails the stage without a retry', async () => {
  needsDatabase()
  for (const error of [new StatusError(400), new ModelRefused('policy')]) {
    let calls = 0
    const refusing = async () => {
      calls += 1
      throw error
    }
    const { caller, tenant } = callerFor({ model: refusing })
    const started = Date.now()
    const added = await caller.addEpisode({ ...EPISODE, tenant })
    assert.equal(stage(added, 'graph'), 'failed')
    // One call: a retry would come after a wait of a second.
    assert.equal(calls, 1, error.name)
    assert.ok(Date.now() - started < 1000)
  }
})

test('a failing reranker or embedder leaves the fused order and the text search', async () => {
  needsDatabase()
  const r = roles()
  const { caller, tenant } = callerFor({ model: r.model, embedder: r.embedder, reranker: r.reranker })
  await caller.addEpisode({ ...EPISODE, tenant })
  const broken = async () => {
    throw new StatusError(400)
  }
  const brokenCaller = client({ model: r.model, embedder: broken, reranker: broken }).asUser(claims(tenant))
  const found = await brokenCaller.context({ query: 'Ada', tenant })
  assert.equal(found.embedded, false)
  assert.equal(found.reranked, false)
  assert.ok(found.rows.length > 0)
})

test('a function that never returns is cut off at the deadline', async () => {
  needsDatabase()
  const r = roles()
  const { caller, tenant } = callerFor({ model: r.model, embedder: r.embedder })
  await caller.addEpisode({ ...EPISODE, tenant })
  const stuck = client({ model: r.model, embedder: r.embedder, reranker: never, callbackDeadlineMs: 200 })
  const started = Date.now()
  const found = await stuck.asUser(claims(tenant)).context({ query: 'Ada', tenant })
  const took = Date.now() - started
  // The reranker is not retried: Context answers in the fused order.
  assert.equal(found.reranked, false)
  assert.ok(found.rows.length > 0)
  assert.ok(took >= 200 && took < 5000, `took ${took} ms`)
})

test('a model function that never returns fails the stage after its retries', async () => {
  needsDatabase()
  let calls = 0
  const stuck = () => {
    calls += 1
    return never()
  }
  const { caller, tenant } = callerFor({ model: stuck, callbackDeadlineMs: 200 })
  const added = await caller.addEpisode({ ...EPISODE, tenant })
  assert.equal(stage(added, 'graph'), 'failed')
  // Cut off each time, and retried within the attempt budget: three retries
  // after 1, 2 and 4 seconds.
  assert.equal(calls, 4)
})

// A JS Promise cannot be cancelled, and the binding does not try (ADR-0016):
// a call whose Promise nothing holds runs to its end, and goes on asking the
// model once the held function returns. Python differs: cancelling the
// awaiting task drops the Rust call (test_callbacks.py).
test('dropping a Promise does not stop the call or the function it waits on', async () => {
  needsDatabase()
  let calls = 0
  let entered
  const reached = new Promise((resolve) => (entered = resolve))
  let release
  const released = new Promise((resolve) => (release = resolve))
  const held = async (request) => {
    calls += 1
    if (calls === 1) {
      entered()
      await released
    }
    return askScripted(request)
  }
  const { caller, tenant } = callerFor({ model: held })
  const request = { ...EPISODE, tenant, episode_id: crypto.randomUUID() }
  // Started and dropped: nothing keeps the Promise.
  void caller.addEpisode(request)
  await reached
  if (global.gc) global.gc()
  release()

  // The dropped call goes on to the graph stage's later model calls.
  const deadline = Date.now() + 20_000
  while (calls < 2) {
    assert.ok(Date.now() < deadline, 'the dropped call stopped at the held function')
    await new Promise((resolve) => setTimeout(resolve, 50))
  }
  // And it finishes the Episode: a second call finds the graph committed.
  for (;;) {
    const again = await caller.addEpisode(request)
    if (again.complete && stage(again, 'graph') === 'unchanged') break
    assert.ok(Date.now() < deadline, `the dropped call did not finish: ${JSON.stringify(again)}`)
    await new Promise((resolve) => setTimeout(resolve, 100))
  }
})
