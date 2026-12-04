'use strict'

// The Node binding's own tests (#52). The Rust driver
// crates/gnomon/tests/conformance_node.rs runs them against the installed
// package, with GNOMON_TEST_NODE_DATABASE_URL naming a migrated database.

const assert = require('node:assert/strict')
const crypto = require('node:crypto')
const fs = require('node:fs')
const net = require('node:net')
const os = require('node:os')
const path = require('node:path')
const { test } = require('node:test')
const { Caller, Client, GnomonError, OPERATIONS, errorCodes, operations, schemaVersions, version } = require('gnomon-ai')
const { FakeModel } = require('./fake-model.js')

const DATABASE_URL = process.env.GNOMON_TEST_NODE_DATABASE_URL

// A model configuration for a test that makes no model call.
const NO_MODEL = (() => {
  const model = { adapter: 'openai', base_url: 'http://127.0.0.1:1/v1', model: 'none' }
  return { models: { main: model, small: model } }
})()

function claims(tenant, scopes) {
  return { sub: crypto.randomUUID(), role: 'authenticated', app_metadata: { tenant_id: tenant, scopes } }
}

function needsDatabase() {
  assert.ok(DATABASE_URL, 'set GNOMON_TEST_NODE_DATABASE_URL to a migrated database')
  return DATABASE_URL
}

async function withModel(options, body) {
  const model = await new FakeModel(options).start()
  try {
    return await body(model)
  } finally {
    await model.close()
  }
}

test('the error codes are the core codes', () => {
  assert.deepEqual([...GnomonError.CODES], errorCodes())
})

test('the package states its release and the schema versions it accepts', () => {
  // One version for the npm packages and the core they hold (#69).
  assert.equal(version, require('gnomon-ai/package.json').version)
  // The newest is the last migration file's number.
  const migrations = path.join(__dirname, '..', '..', 'gnomon', 'migrations')
  const files = fs.readdirSync(migrations).filter((f) => f.endsWith('.sql'))
  assert.equal(schemaVersions.newest, Math.max(...files.map((f) => Number(f.slice(0, 4)))))
  assert.ok(schemaVersions.oldest >= 1 && schemaVersions.oldest <= schemaVersions.newest)
})

test('every operation has a method, the Pipeline calls first', () => {
  assert.deepEqual(Object.values(OPERATIONS), operations())
  assert.deepEqual(Object.keys(OPERATIONS).slice(0, 3), ['addEpisode', 'maintain', 'context'])
  for (const method of Object.keys(OPERATIONS)) {
    assert.equal(typeof Caller.prototype[method], 'function', method)
  }
})

test('an operation that does not exist fails with invalid_request', async () => {
  const client = new Client(NO_MODEL, { databaseUrl: 'postgres://nobody@127.0.0.1:1/none' })
  const caller = client.asUser(claims(crypto.randomUUID(), ['support']))
  await assert.rejects(caller.call('drop_tables', {}), { name: 'GnomonError', code: 'invalid_request' })
})

test('the Pipeline calls work', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    const client = new Client(model.config(), { databaseUrl, tls: 'plaintext' })
    const tenant = crypto.randomUUID()
    const caller = client.asUser(claims(tenant, ['support']))
    const episode = { tenant, scope: 'support', reference_time: '2026-03-01T09:00:00Z' }
    const added = await caller.addEpisode({ ...episode, content: 'Jo reported a billing problem.' })
    assert.equal(added.complete, true)
    const maintained = await caller.maintain({ tenant, scope: 'support' })
    assert.deepEqual(maintained.failures, [])
    const found = await caller.context({ tenant, query: 'billing', max_tokens: 500 })
    assert.equal(typeof found.text, 'string')
    assert.ok(Array.isArray(found.rows))

    // The queue runs as the worker of one Scope.
    const queued = await caller.addEpisode({ ...episode, content: 'Later.', wait: false })
    const worker = client.asWorker(tenant, 'support')
    assert.ok((await worker.countDue({ tenant })).stages >= 1)
    const ran = await worker.runQueue({ tenant, deadline_ms: 20000 })
    assert.equal(ran.left_due.stages, 0)
    const read = await caller.getAsOf({ tenant, target: { type: 'episode', id: queued.episode_id } })
    assert.equal(read.episode.content, 'Later.')
  })
})

test('the Store calls work', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    const client = new Client(model.config(), { databaseUrl, tls: 'plaintext' })
    const tenant = crypto.randomUUID()
    const caller = client.asUser(claims(tenant, ['support']))
    const added = await caller.addEpisode({
      tenant,
      scope: 'support',
      content: 'Jo reported a billing problem.',
      reference_time: '2026-03-01T09:00:00Z',
    })
    const nowhere = crypto.randomUUID()
    assert.deepEqual((await caller.search({ tenant, text: 'billing' })).results, [])
    assert.deepEqual((await caller.traverse({ tenant, node_id: nowhere })).steps, [])
    assert.deepEqual((await caller.citations({ tenant, version_id: nowhere })).citations, [])
    assert.deepEqual((await caller.listNodeEpisodes({ tenant, node_id: nowhere })).episodes, [])
    assert.equal((await caller.readKind({ tenant, name: 'no_such_kind' })).kind, null)
    await assert.rejects(caller.traverse({ tenant, node_id: nowhere, limit: 0 }), { code: 'invalid_request' })

    // Erasure and Kind registration need a grant this database lacks.
    const forbidden = { name: 'GnomonError', code: 'forbidden' }
    await assert.rejects(caller.eraseEpisode({ tenant, episode_id: added.episode_id }), forbidden)
    await assert.rejects(caller.eraseNode({ tenant, node_id: nowhere }), forbidden)
    await assert.rejects(caller.eraseEdge({ tenant, edge_id: nowhere }), forbidden)
    await assert.rejects(caller.eraseScope({ tenant, scope: 'support' }), forbidden)
    await assert.rejects(caller.registerKind({ tenant, name: 'person', of: { type: 'node' } }), forbidden)

    const retracted = await caller.retractEpisode({ tenant, episode_id: added.episode_id })
    assert.ok(Array.isArray(retracted.retracted))
    const read = await caller.getAsOf({ tenant, target: { type: 'episode', id: added.episode_id } })
    assert.notEqual(read.episode.retracted, null)
  })
})

test('creating a client opens no connection', async () => {
  let connections = 0
  const server = net.createServer((socket) => {
    connections += 1
    socket.destroy()
  })
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  try {
    await withModel({}, async (model) => {
      const url = `postgres://nobody@127.0.0.1:${server.address().port}/none`
      const client = new Client(model.config(), { databaseUrl: url, tls: 'plaintext' })
      client.asUser(claims(crypto.randomUUID(), ['support']))
      await new Promise((resolve) => setTimeout(resolve, 200))
      assert.equal(connections, 0)
    })
  } finally {
    server.close()
  }
})

test('a request the request type refuses fails with invalid_request', async () => {
  await withModel({}, async (model) => {
    const client = new Client(model.config(), {
      databaseUrl: 'postgres://nobody@127.0.0.1:1/none',
      tls: 'plaintext',
    })
    const caller = client.asUser(claims(crypto.randomUUID(), ['support']))
    await assert.rejects(caller.addEpisode({ content: 'no scope' }), (e) => {
      assert.ok(e instanceof GnomonError)
      assert.ok(e instanceof Error)
      assert.equal(e.name, 'GnomonError')
      assert.equal(e.code, 'invalid_request')
      return true
    })
  })
})

test('a database that cannot be reached fails with unavailable', async () => {
  await withModel({}, async (model) => {
    const client = new Client(model.config(), {
      databaseUrl: 'postgres://nobody@127.0.0.1:1/none',
      tls: 'plaintext',
    })
    const caller = client.asUser(claims(crypto.randomUUID(), ['support']))
    const request = { target: { type: 'episode', id: crypto.randomUUID() } }
    await assert.rejects(caller.getAsOf(request), { name: 'GnomonError', code: 'unavailable' })
  })
})

test('a connection string that does not parse fails with invalid_connection', () => {
  assert.throws(() => new Client(NO_MODEL, { databaseUrl: 'postgres://a b c:x/' }), {
    name: 'GnomonError',
    code: 'invalid_connection',
  })
})

test('a misspelt setting is refused, from an object or a file', () => {
  const options = { databaseUrl: 'postgres://nobody@127.0.0.1:1/none' }
  assert.throws(() => new Client({ modles: {} }, options), /modles/)
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'gnomon-node-'))
  const file = path.join(dir, 'gnomon.toml')
  fs.writeFileSync(file, '[modles]\n')
  try {
    assert.throws(() => new Client(file, options), /modles/)
  } finally {
    fs.rmSync(dir, { recursive: true })
  }
})

test('the pool comes from the pool section', () => {
  const options = { databaseUrl: 'postgres://nobody@127.0.0.1:1/none' }
  new Client({ ...NO_MODEL, pool: { max: 1, connect_timeout: 1 } }, options)
  assert.throws(() => new Client({ ...NO_MODEL, pool: { maxx: 1 } }, options), /maxx/)
  assert.throws(() => new Client({ ...NO_MODEL, pool: { max: 0 } }, options))
})

test('without databaseUrl the connection string comes from GNOMON_DATABASE_URL', () => {
  const saved = process.env.GNOMON_DATABASE_URL
  delete process.env.GNOMON_DATABASE_URL
  try {
    assert.throws(() => new Client(NO_MODEL), /GNOMON_DATABASE_URL/)
    process.env.GNOMON_DATABASE_URL = 'postgres://a b c:x/'
    assert.throws(() => new Client(NO_MODEL), { code: 'invalid_connection' })
  } finally {
    if (saved === undefined) delete process.env.GNOMON_DATABASE_URL
    else process.env.GNOMON_DATABASE_URL = saved
  }
})

// An Episode written and read back, with the configuration from each source.
async function writeAndRead(client) {
  const tenant = crypto.randomUUID()
  const caller = client.asUser(claims(tenant, ['support']))
  const added = await caller.addEpisode({
    tenant,
    scope: 'support',
    content: 'Jo reported a billing problem.',
    reference_time: '2026-03-01T09:00:00Z',
  })
  assert.equal(added.complete, true)
  const read = await caller.getAsOf({ tenant, target: { type: 'episode', id: added.episode_id } })
  assert.equal(read.episode.id, added.episode_id)
  assert.equal(read.episode.content, 'Jo reported a billing problem.')
  assert.equal(read.node, null)
}

test('the configuration comes from an object', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    await writeAndRead(new Client(model.config(), { databaseUrl, tls: 'plaintext' }))
  })
})

test('the configuration comes from a file path', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'gnomon-node-'))
    const file = path.join(dir, 'gnomon.toml')
    const role = `adapter = "openai"\nbase_url = "${model.baseUrl}"\nmodel = "fake"\n`
    fs.writeFileSync(file, `[models.main]\n${role}\n[models.small]\n${role}`)
    try {
      await writeAndRead(new Client(file, { databaseUrl, tls: 'plaintext' }))
    } finally {
      fs.rmSync(dir, { recursive: true })
    }
  })
})

test('the configuration comes from the environment', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    const vars = {}
    for (const role of ['MAIN', 'SMALL']) {
      vars[`GNOMON_MODELS__${role}__ADAPTER`] = 'openai'
      vars[`GNOMON_MODELS__${role}__BASE_URL`] = model.baseUrl
      vars[`GNOMON_MODELS__${role}__MODEL`] = 'fake'
    }
    Object.assign(process.env, vars)
    try {
      await writeAndRead(new Client(null, { databaseUrl, tls: 'plaintext' }))
    } finally {
      for (const name of Object.keys(vars)) delete process.env[name]
    }
  })
})

test('a reused Episode ID with other content fails with episode_id_reused', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    const client = new Client(model.config(), { databaseUrl, tls: 'plaintext' })
    const tenant = crypto.randomUUID()
    const caller = client.asUser(claims(tenant, ['support']))
    const request = {
      tenant,
      scope: 'support',
      episode_id: crypto.randomUUID(),
      content: 'Jo called.',
      reference_time: '2026-03-01T09:00:00Z',
    }
    await caller.addEpisode(request)
    await assert.rejects(caller.addEpisode({ ...request, content: 'Sam called.' }), {
      code: 'episode_id_reused',
    })
  })
})

// A JS Promise cannot be cancelled, and the binding does not try: a call whose
// Promise nothing holds any more runs to its end (ADR-0016). The model holds
// its first reply until the Promise is gone. Once the reply is sent, the
// dropped call commits the graph stage, so a second call for the same Episode
// finds it committed and asks the model for no more mentions.
test('dropping a Promise does not cancel the Rust work', async () => {
  const databaseUrl = needsDatabase()
  await withModel({ hold: true }, async (model) => {
    const client = new Client(model.config(), { databaseUrl, tls: 'plaintext' })
    const tenant = crypto.randomUUID()
    const caller = client.asUser(claims(tenant, ['support']))
    const request = {
      tenant,
      scope: 'support',
      episode_id: crypto.randomUUID(),
      content: 'Jo reported a billing problem.',
      reference_time: '2026-03-01T09:00:00Z',
    }
    const received = model.received()
    // Started and dropped: nothing keeps the Promise.
    void caller.addEpisode(request)
    await received
    if (global.gc) global.gc()
    model.release()

    const deadline = Date.now() + 20_000
    let graph
    for (;;) {
      const again = await caller.addEpisode(request)
      graph = again.stages.find((s) => s.stage === 'graph')
      if (again.complete && graph.status === 'unchanged') break
      assert.ok(Date.now() < deadline, `the dropped call did not finish: ${JSON.stringify(again)}`)
      await new Promise((resolve) => setTimeout(resolve, 100))
    }
    assert.equal(model.counts.mentions, 1, 'the graph stage asked for mentions once')
  })
})
