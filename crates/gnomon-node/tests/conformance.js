'use strict'

// The Node runner of the conformance suite (#49, ADR-0017).
//
// It replays one case file from crates/gnomon-conformance/cases through the
// installed package, with the rules documented in
// crates/gnomon-conformance/src/lib.rs: `${name}` bindings, `save` by JSON
// Pointer, and subset matching. A queue operation (run_queue, count_due)
// runs as the worker of the case's Tenant and first Scope, and every other
// as a user with the case's Scopes. An `error` expectation is compared with
// the GnomonError's `code`.
//
// The report names, for each step, the Surface that ran it and whether it ran
// as setup, in the shape of gnomon_conformance::Ran. This runner runs every
// step on the Node binding. A failure message names it too, and a case that
// passes prints its report as JSON.
//
//     node conformance.js <database-url> <case.json> <config.json>
//
// The config is the model configuration as JSON. The Rust driver,
// crates/gnomon/tests/conformance_node.rs, serves the scripted model
// (gnomon_conformance::endpoint), passes its configuration, and calls this
// once for each case on a fresh database to which the case's `grants` were
// applied.

const crypto = require('node:crypto')
const fs = require('node:fs')
const { Client, GnomonError, OPERATIONS } = require('gnomon-ai')

const QUEUE_OPERATIONS = new Set(['run_queue', 'count_due'])
const KNOWN_OPERATIONS = new Set(Object.values(OPERATIONS))

function substitute(value, bound) {
  if (typeof value === 'string') {
    if (value.startsWith('${') && value.endsWith('}')) {
      const name = value.slice(2, -1)
      if (!(name in bound)) throw new Error(`no value is bound to \${${name}}`)
      return bound[name]
    }
    return value
  }
  if (Array.isArray(value)) return value.map((v) => substitute(v, bound))
  if (value !== null && typeof value === 'object') {
    return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, substitute(v, bound)]))
  }
  return value
}

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

// Throws unless `actual` holds everything `expected` names.
function subset(expected, actual, where = '') {
  if (isObject(expected) && isObject(actual)) {
    for (const [key, want] of Object.entries(expected)) {
      if (!(key in actual)) throw new Error(`${where}/${key}: missing from the result`)
      subset(want, actual[key], `${where}/${key}`)
    }
  } else if (Array.isArray(expected) && Array.isArray(actual)) {
    if (expected.length !== actual.length) {
      throw new Error(`${where}: expected ${expected.length} items, got ${actual.length}`)
    }
    expected.forEach((want, i) => subset(want, actual[i], `${where}/${i}`))
  } else if (
    isObject(expected) ||
    Array.isArray(expected) ||
    typeof expected !== typeof actual ||
    expected !== actual
  ) {
    throw new Error(`${where}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`)
  }
}

// The value a JSON Pointer names.
function pointer(document, ref) {
  let node = document
  for (const raw of ref.split('/').slice(1)) {
    const part = raw.replaceAll('~1', '/').replaceAll('~0', '~')
    node = Array.isArray(node) ? node[Number(part)] : node[part]
  }
  return node
}

// Verified claims, in the shape gnomon.tenant_id() and gnomon.allowed_scopes()
// read.
function claims(tenant, scopes) {
  return {
    sub: crypto.randomUUID(),
    role: 'authenticated',
    app_metadata: { tenant_id: tenant, scopes },
  }
}

// Replays the case's steps and returns the report, one entry a step.
async function runCase(client, kase, tenant) {
  const scopes = kase.caller.scopes
  const user = client.asUser(claims(tenant, scopes))
  const worker = client.asWorker(tenant, scopes[0])
  const bound = { tenant }
  const report = []
  for (const [i, step] of kase.steps.entries()) {
    const where = `${kase.name}: step ${i + 1} (${step.operation}) on Node`
    const ran = { surfaces: ['node'], setup: false }
    if (!KNOWN_OPERATIONS.has(step.operation)) {
      throw new Error(`${where}: the Node runner has no operation ${step.operation}`)
    }
    const caller = QUEUE_OPERATIONS.has(step.operation) ? worker : user
    const request = substitute(step.input, bound)
    const expect = step.expect
    let body
    try {
      body = await caller.call(step.operation, request)
    } catch (e) {
      if (!(e instanceof GnomonError)) throw e
      if (!('error' in expect)) throw new Error(`${where}: expected a result, got the error ${e.code}`)
      if (expect.error !== e.code) {
        throw new Error(`${where}: expected the error ${expect.error}, got ${e.code}`)
      }
      report.push(ran)
      continue
    }
    if ('error' in expect) {
      throw new Error(`${where}: expected the error ${expect.error}, got ${JSON.stringify(body)}`)
    }
    try {
      subset(substitute(expect.ok, bound), body)
    } catch (e) {
      throw new Error(`${where}: ${e.message}`)
    }
    for (const [name, ref] of Object.entries(step.save ?? {})) {
      bound[name] = pointer(body, ref)
    }
    report.push(ran)
  }
  return report
}

async function main() {
  const [databaseUrl, file, configFile] = process.argv.slice(2)
  const kase = JSON.parse(fs.readFileSync(file, 'utf8'))
  const config = JSON.parse(fs.readFileSync(configFile, 'utf8'))
  const client = new Client(config, { databaseUrl, tls: 'plaintext' })
  console.log(JSON.stringify(await runCase(client, kase, crypto.randomUUID())))
}

main().catch((e) => {
  console.error(e.stack ?? e)
  process.exit(1)
})
