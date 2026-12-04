'use strict'

// The isolation run of the conformance suite (#63) through the installed
// package: 24 callers in 12 Tenants at once on one database, with the steps
// documented in crates/gnomon-conformance/src/isolation.rs. The callers
// share 12 Clients, each with its own pool, so behind a pooler their
// transactions share server connections.
//
//     node isolation.js <database-url> <config.json>
//
// The Rust driver, crates/gnomon/tests/conformance_node.rs, serves the
// scripted model, passes its configuration, and watches the login role's
// connections while this runs.

const crypto = require('node:crypto')
const fs = require('node:fs')
const { Client, GnomonError } = require('gnomon-ai')

const CALLERS = 24
const ROUNDS = 5
const CLIENTS = 12

function read(tenant, id) {
  return { tenant, target: { type: 'episode', id } }
}

async function outcome(promise) {
  try {
    return { ok: await promise }
  } catch (e) {
    if (!(e instanceof GnomonError)) throw e
    return { error: e.code }
  }
}

async function runCaller(i, client, tenants, latest) {
  const tenant = tenants[Math.floor(i / 2)]
  const scope = `isolation-${i}`
  const caller = client.asUser({
    sub: crypto.randomUUID(),
    role: 'authenticated',
    app_metadata: { tenant_id: tenant, scopes: [scope] },
  })
  const sibling = i ^ 1
  const stranger = (i + 2) % CALLERS
  let recordedBy
  let checks = 0
  for (let round = 0; round < ROUNDS; round++) {
    const where = (step) => `caller ${i}, round ${round}, ${step}`
    const content = `isolation caller ${i} round ${round}`
    const added = await caller.addEpisode({
      tenant,
      scope,
      content,
      reference_time: '2026-03-01T09:00:00Z',
    })
    const id = added.episode_id
    latest[i] = id

    const own = (await caller.getAsOf(read(tenant, id))).episode
    if (!own || own.tenant !== tenant || own.scope !== scope || own.content !== content) {
      throw new Error(`${where('own read')}: read ${JSON.stringify(own)}`)
    }
    if (recordedBy === undefined) recordedBy = own.recorded_by
    if (own.recorded_by !== recordedBy) {
      throw new Error(`${where('own read')}: recorded by ${own.recorded_by}, first by ${recordedBy}`)
    }
    checks++

    if (latest[sibling]) {
      const got = await outcome(caller.getAsOf(read(tenant, latest[sibling])))
      if (!('ok' in got) || got.ok.episode !== null) {
        throw new Error(`${where('sibling read')}: ${JSON.stringify(got)}`)
      }
      checks++
    }
    const theirs = latest[stranger]
    if (theirs) {
      const got = await outcome(caller.getAsOf(read(tenant, theirs)))
      if (!('ok' in got) || got.ok.episode !== null) {
        throw new Error(`${where('stranger read')}: ${JSON.stringify(got)}`)
      }
      const named = await outcome(caller.getAsOf(read(tenants[Math.floor(stranger / 2)], theirs)))
      if (named.error !== 'tenant_mismatch') {
        throw new Error(`${where("stranger's Tenant")}: ${JSON.stringify(named)}`)
      }
      checks += 2
    }
  }
  return checks
}

async function main() {
  const [databaseUrl, configFile] = process.argv.slice(2)
  const config = JSON.parse(fs.readFileSync(configFile, 'utf8'))
  const clients = Array.from(
    { length: CLIENTS },
    () => new Client(config, { databaseUrl, tls: 'plaintext' }),
  )
  const tenants = Array.from({ length: CALLERS / 2 }, () => crypto.randomUUID())
  const latest = new Array(CALLERS).fill(null)
  const results = await Promise.allSettled(
    Array.from({ length: CALLERS }, (_, i) => runCaller(i, clients[i % CLIENTS], tenants, latest)),
  )
  const failures = results.filter((r) => r.status === 'rejected').map((r) => r.reason.message)
  const checks = results.reduce((n, r) => n + (r.status === 'fulfilled' ? r.value : 0), 0)
  if (failures.length === 0 && checks <= CALLERS * ROUNDS) {
    failures.push(`only ${checks} checks ran, none across callers`)
  }
  if (failures.length > 0) throw new Error(failures.join('\n'))
  console.log(`${CALLERS} callers on ${CALLERS / 2} Tenants, ${ROUNDS} rounds: ${checks} checks`)
}

main().catch((e) => {
  console.error(e.stack ?? e)
  process.exit(1)
})
