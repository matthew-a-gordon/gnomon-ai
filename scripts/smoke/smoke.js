'use strict'

// Smoke test of the installed gnomon-ai npm packages (#69).
//
//   node smoke.js <version> [<database url>]
//
// Loads the package (and so this platform's addon), checks the release it
// states, and, given a database, calls runQueue as the worker of one Scope on
// an empty queue. No model is called.

const assert = require('node:assert/strict')
const gnomon = require('gnomon-ai')

const MODEL = { adapter: 'openai', base_url: 'http://127.0.0.1:1/v1', model: 'none' }

async function main(version, databaseUrl) {
  assert.equal(gnomon.version, version)
  const { oldest, newest } = gnomon.schemaVersions
  console.log(`gnomon-ai ${gnomon.version}, gnomon.schema_version ${oldest} to ${newest}`)
  if (!databaseUrl) {
    console.log('no database: load only')
    return
  }
  const client = new gnomon.Client(
    { models: { main: MODEL, small: MODEL } },
    { databaseUrl, tls: 'plaintext' },
  )
  const report = await client.asWorker(null, 'smoke').runQueue({})
  console.log('runQueue:', JSON.stringify(report))
}

main(...process.argv.slice(2)).catch((e) => {
  console.error(e)
  process.exit(1)
})
