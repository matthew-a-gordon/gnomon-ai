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
const vm = require('node:vm')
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

test('an error keeps a private detail apart from its message', () => {
  // Checked whole: the stack also holds the checkout's path (#514).
  const detail = 'permission denied for table episodes'
  const error = new GnomonError('forbidden', 'the caller may not make this call', detail)
  assert.equal(error.message, 'the caller may not make this call')
  assert.equal(error.private_detail, detail)
  // The stack, which a consumer may log or show, starts with the public message.
  assert.ok(!String(error.stack).includes(detail))
  // Nor does serializing the error, which a consumer may send to its users.
  assert.ok(!JSON.stringify(error).includes(detail))
  assert.ok(!JSON.stringify({ ...error }).includes(detail))
  // Built with a message alone, the private detail is that message.
  assert.equal(new GnomonError('database', 'boom').private_detail, 'boom')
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

test('the installed package carries the README and its examples compile', () => {
  // npm shows the README packed with the main package (#70).
  const installed = path.dirname(require.resolve('gnomon-ai/package.json'))
  const readme = fs.readFileSync(path.join(installed, 'README.md'), 'utf8')
  assert.equal(readme, fs.readFileSync(path.join(__dirname, '..', 'README.md'), 'utf8'))
  // The consumer guide's examples too.
  const guide = fs.readFileSync(path.join(__dirname, '..', '..', '..', 'docs', 'consumer-guide.md'), 'utf8')
  for (const [name, text] of [['README.md', readme], ['consumer-guide.md', guide]]) {
    const examples = [...text.matchAll(/```js\n([\s\S]*?)```/g)].map((m) => m[1])
    assert.ok(examples.length > 0, `${name} has a JS example`)
    for (const example of examples) {
      // Compiles only: a syntax error throws here.
      new vm.Script(`(async () => {\n${example}\n})`, { filename: name })
    }
    // The examples call methods the Caller has.
    for (const [, method] of text.matchAll(/caller\.(\w+)\(/g)) {
      assert.equal(typeof Caller.prototype[method], 'function', `${name}: ${method}`)
    }
  }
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

// A background job for a person passes their user ID, and the Episodes it
// records name them in recorded_by; without one it is null.
test('a worker that works for a user records them', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    const client = new Client(model.config(), { databaseUrl, tls: 'plaintext' })
    const tenant = crypto.randomUUID()
    for (const [user, expected] of [['user-7', 'user-7'], [undefined, null]]) {
      const worker = client.asWorker(tenant, 'support', user)
      const added = await worker.addEpisode({
        tenant,
        scope: 'support',
        content: 'Jo reported a billing problem.',
        reference_time: '2026-03-01T09:00:00Z',
        wait: false,
      })
      const read = await worker.getAsOf({ tenant, target: { type: 'episode', id: added.episode_id } })
      assert.equal(read.episode.recorded_by, expected, String(user))
    }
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

test('a database-class error has the public detail as its message and the full text apart', () => {
  assert.throws(
    () => new Client(NO_MODEL, { databaseUrl: 'postgres://a b c:x/' }),
    (e) => {
      assert.equal(e.code, 'invalid_connection')
      assert.equal(e.message, 'the call could not be completed')
      assert.match(e.private_detail, /^invalid connection settings: /)
      return true
    },
  )
})

test('a forbidden error has the public detail as its message and the full text apart', async () => {
  const url = needsDatabase()
  await withModel({}, async (model) => {
    const client = new Client(model.config(), { databaseUrl: url, tls: 'plaintext' })
    const tenant = crypto.randomUUID()
    const caller = client.asUser(claims(tenant, ['support']))
    // Kind registration needs a grant this database lacks.
    await assert.rejects(caller.registerKind({ tenant, name: 'person', of: { type: 'node' } }), (e) => {
      assert.equal(e.code, 'forbidden')
      assert.equal(e.message, 'the caller may not make this call')
      assert.match(e.private_detail, /^forbidden: /)
      return true
    })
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

test('the request timeout is read and must be below the stage deadline', () => {
  const options = { databaseUrl: 'postgres://nobody@127.0.0.1:1/none' }
  const models = (seconds) => ({
    models: { ...NO_MODEL.models, request_timeout_seconds: seconds },
  })
  new Client({ ...NO_MODEL, ...models(299) }, options)
  assert.throws(
    () => new Client({ ...NO_MODEL, ...models(300) }, options),
    /models\.request_timeout_seconds.*pipeline\.stage_deadline/,
  )
})

test('the scope lock timeout is read and must be below the statement timeout', () => {
  const options = { databaseUrl: 'postgres://nobody@127.0.0.1:1/none' }
  const pipeline = (seconds) => ({ pipeline: { scope_lock_timeout_seconds: seconds } })
  new Client({ ...NO_MODEL, ...pipeline(29) }, options)
  assert.throws(
    () => new Client({ ...NO_MODEL, ...pipeline(30) }, options),
    /pipeline\.scope_lock_timeout_seconds.*pool\.statement_timeout/,
  )
  new Client({ ...NO_MODEL, ...pipeline(30), pool: { statement_timeout: 0 } }, options)
})

test('the pool comes from the pool section', () => {
  const options = { databaseUrl: 'postgres://nobody@127.0.0.1:1/none' }
  new Client({ ...NO_MODEL, pool: { max: 1, connect_timeout: 1 } }, options)
  assert.throws(() => new Client({ ...NO_MODEL, pool: { maxx: 1 } }, options), /maxx/)
  assert.throws(() => new Client({ ...NO_MODEL, pool: { max: 0 } }, options), {
    code: 'InvalidArg',
    message: /pool\.max/,
  })
})

test('the pool section takes the database limits', () => {
  const options = { databaseUrl: 'postgres://nobody@127.0.0.1:1/none' }
  const limits = [
    'statement_timeout',
    'idle_in_transaction_timeout',
    'connection_check_interval',
    'long_statement_timeout',
  ]
  const pool = (value) => ({ ...NO_MODEL, pool: Object.fromEntries(limits.map((key) => [key, value])) })
  // 0 turns a limit off.
  new Client(pool(0), options)
  new Client(pool(90), options)
  for (const key of limits) {
    assert.throws(
      () => new Client({ ...NO_MODEL, pool: { [key]: -1 } }, options),
      new RegExp(`pool\\.${key}`),
    )
  }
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

// The queue, and nothing in the background (#61, ADR-0016).

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

// A TCP proxy in front of the database that counts the connections opened
// through it and the bytes sent each way.
async function countingProxy(url) {
  const host = /host=(\S+)/.exec(url)[1]
  const port = Number(/port=(\d+)/.exec(url)[1])
  const seen = { connections: 0, bytes: 0 }
  const sockets = new Set()
  const server = net.createServer((client) => {
    seen.connections += 1
    const upstream = net.connect(port, host)
    for (const [from, to] of [
      [client, upstream],
      [upstream, client],
    ]) {
      sockets.add(from)
      from.on('data', (chunk) => {
        seen.bytes += chunk.length
        to.write(chunk)
      })
      from.on('close', () => to.destroy())
      from.on('error', () => to.destroy())
    }
  })
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  const proxied = url.replace(/host=\S+/, 'host=127.0.0.1').replace(/port=\d+/, `port=${server.address().port}`)
  const close = () => {
    for (const s of sockets) s.destroy()
    return new Promise((resolve) => server.close(resolve))
  }
  return { url: proxied, seen: () => ({ ...seen }), close }
}

test('a client and its calls leave nothing running between calls', async () => {
  const proxy = await countingProxy(needsDatabase())
  try {
    await withModel({}, async (model) => {
      // An idle timeout of 1 second: a reaper or keepalive on a timer would
      // show within the wait below.
      const config = { ...model.config(), pool: { idle_timeout: 1 } }
      const client = new Client(config, { databaseUrl: proxy.url, tls: 'plaintext' })
      const tenant = crypto.randomUUID()
      const user = client.asUser(claims(tenant, ['support']))
      const worker = client.asWorker(tenant, 'support')
      await sleep(500)
      assert.deepEqual(proxy.seen(), { connections: 0, bytes: 0 }, 'creating the client sent something')

      const episode = { tenant, scope: 'support', reference_time: '2026-03-01T09:00:00Z' }
      const added = await user.addEpisode({ ...episode, content: '[Jo] reported a problem.' })
      await user.addEpisode({ ...episode, content: 'Later.', wait: false })
      const ran = await worker.runQueue({ tenant })
      assert.equal(added.complete, true)
      assert.equal(ran.left_due.stages, 0)

      // After the calls return, nothing reaches the database or the model.
      const afterCalls = proxy.seen()
      const requests = model.requests
      assert.ok(afterCalls.connections >= 1)
      await sleep(2500)
      assert.deepEqual(proxy.seen(), afterCalls, 'something ran after the calls returned')
      assert.equal(model.requests, requests)

      // The next call still works: it replaces the connection that sat idle
      // past the timeout when it takes it.
      assert.deepEqual(await worker.countDue({ tenant }), { stages: 0, maintains: 0 })
    })
  } finally {
    await proxy.close()
  }
})

// Nothing the binding starts keeps the event loop alive, so a process that
// made its calls and never closed its client exits on its own.
test('a process exits on its own once its calls return', async () => {
  const databaseUrl = needsDatabase()
  await withModel({}, async (model) => {
    const script = `
      const { Client } = require('gnomon-ai')
      const tenant = require('node:crypto').randomUUID()
      const client = new Client(JSON.parse(process.env.CONFIG), { databaseUrl: process.env.URL, tls: 'plaintext' })
      const claims = { sub: tenant, role: 'authenticated', app_metadata: { tenant_id: tenant, scopes: ['support'] } }
      const episode = { tenant, scope: 'support', reference_time: '2026-03-01T09:00:00Z', content: '[Jo] spoke.' }
      ;(async () => {
        await client.asUser(claims).addEpisode({ ...episode, wait: false })
        const ran = await client.asWorker(tenant, 'support').runQueue({ tenant })
        if (ran.left_due.stages !== 0) throw new Error(JSON.stringify(ran))
        process.stdout.write('done\\n')
      })()
    `
    const child = require('node:child_process').spawn(process.execPath, ['-e', script], {
      env: { ...process.env, CONFIG: JSON.stringify(model.config()), URL: databaseUrl },
      stdio: ['ignore', 'pipe', 'inherit'],
    })
    let doneAt
    child.stdout.on('data', (chunk) => {
      if (String(chunk).includes('done')) doneAt = Date.now()
    })
    const exited = new Promise((resolve) => child.on('exit', (code) => resolve(code)))
    const timeout = sleep(30_000).then(() => 'timeout')
    const code = await Promise.race([exited, timeout])
    if (code === 'timeout') child.kill('SIGKILL')
    assert.equal(code, 0)
    assert.ok(doneAt, 'the calls did not finish')
    assert.ok(Date.now() - doneAt < 2000, `the process lived ${Date.now() - doneAt} ms after its calls`)
  })
})

// The first model request is never answered, so the stage is still running
// when the first call's deadline passes. A binding's queue_grace is 0 unless
// set, so it is abandoned there, and its lease of 2 seconds keeps every worker
// off it until it ends.
test('a stage abandoned at the deadline is finished by another worker after its lease', async () => {
  const databaseUrl = needsDatabase()
  await withModel({ holdFirst: 1 }, async (model) => {
    const models = { ...model.config().models, request_timeout_seconds: 1 }
    const config = { ...model.config(), models, pipeline: { stage_deadline: 2, lease_margin: 0 } }
    const tenant = crypto.randomUUID()
    const first = new Client(config, { databaseUrl, tls: 'plaintext' })
    const user = first.asUser(claims(tenant, ['support']))
    await user.addEpisode({
      tenant,
      scope: 'support',
      content: '[Jo] reported a problem.',
      reference_time: '2026-03-01T09:00:00Z',
      wait: false,
    })

    const started = Date.now()
    const cut = await first.asWorker(tenant, 'support').runQueue({ tenant, deadline_ms: 300 })
    assert.ok(Date.now() - started < 900, 'the call outlived its deadline')
    assert.equal(cut.stopped, 'deadline')
    assert.deepEqual([cut.stages, cut.abandoned], [0, 1])
    assert.equal(cut.left_due.stages, 0, 'the lease still holds the stage')
    await model.disconnected()

    // Another worker, with a pool of its own as another function would have,
    // finds nothing due until the lease ends, then finishes the stage.
    const other = new Client(config, { databaseUrl, tls: 'plaintext' }).asWorker(tenant, 'support')
    assert.equal((await other.runQueue({ tenant })).stages, 0)
    await sleep(2200)
    const late = await other.runQueue({ tenant })
    assert.equal(late.stopped, 'empty')
    assert.equal(late.failed, 0)
    assert.ok(late.succeeded >= 1)
    assert.deepEqual(late.left_due, { stages: 0, maintains: 0 })

    // The abandoned attempt committed nothing, so Jo was written once.
    const found = await user.search({ tenant, text: 'Jo', weights: { neighbourhood: 0 } })
    assert.deepEqual(
      found.results.map((r) => r.hit.of),
      ['node'],
    )
  })
})
