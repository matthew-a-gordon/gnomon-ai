'use strict'

// The Node binding of gnomon (ADR-0016). The native addon (native.js, built
// by napi-rs) runs each operation; this file gives each operation a method
// and turns a failed call into a GnomonError that carries the stable code.
//
// A request is the body the HTTP route takes, with the same snake_case keys,
// and a result is the body it returns, so the conformance cases replay here
// unchanged.

const native = require('./native.js')

// The stable error codes (ADR-0017), in the core's order. A test checks this
// list against the core's.
const CODES = Object.freeze([
  'schema_version',
  'invalid_embedding_dimension',
  'invalid_kind',
  'kind_conflict',
  'invalid_write',
  'tenant_required',
  'tenant_mismatch',
  'invalid_connection',
  'stage_claim_lost',
  'forbidden',
  'conflict',
  'unavailable',
  'rolled_back',
  'database',
  'episode_id_reused',
  'background_unreadable',
  'background_other_scope',
  'too_much_background',
  'invalid_request',
  'rate_limited',
  'unauthenticated',
])

const KNOWN = new Set(CODES)

// The error of every failed gnomon call. `code` is one of GnomonError.CODES.
class GnomonError extends Error {
  constructor(code, message) {
    super(message)
    this.name = 'GnomonError'
    this.code = code
  }
}
GnomonError.CODES = CODES

// A native error with a stable code becomes a GnomonError. Any other, such as
// a wrong argument, is thrown as it is.
function rethrow(error) {
  if (error && KNOWN.has(error.code)) {
    throw new GnomonError(error.code, error.message)
  }
  throw error
}

// Each method and the operation, and so the HTTP route, it calls.
const OPERATIONS = {
  addEpisode: 'add_episode',
  getAsOf: 'get_as_of',
  context: 'context',
  maintain: 'maintain',
  runQueue: 'run_queue',
  countDue: 'count_due',
  traverse: 'traverse',
  search: 'search',
  citations: 'citations',
  listNodeEpisodes: 'list_node_episodes',
  retractEpisode: 'retract_episode',
  eraseEpisode: 'erase_episode',
  eraseNode: 'erase_node',
  eraseEdge: 'erase_edge',
  eraseScope: 'erase_scope',
  registerKind: 'register_kind',
  readKind: 'read_kind',
}

// A Client acting as one user, or as the worker of one Scope. Every method
// returns a Promise. Dropping the Promise does not stop the call: it runs to
// its end in Rust.
class Caller {
  constructor(inner) {
    this._inner = inner
  }

  // Runs one operation by name, with the request body the HTTP route takes.
  async call(operation, request = {}) {
    const outcome = await this._inner.call(operation, request)
    if ('error' in outcome) {
      throw new GnomonError(outcome.error, outcome.message)
    }
    return outcome.ok
  }
}

for (const [method, operation] of Object.entries(OPERATIONS)) {
  Object.defineProperty(Caller.prototype, method, {
    value: function (request = {}) {
      return this.call(operation, request)
    },
    writable: true,
    configurable: true,
  })
}

// One client per process, made at module scope. Creating it reads the
// configuration and opens no connection.
//
// `config` is the path of a TOML file, an object, or null for the
// environment alone; GNOMON_* variables are laid over it. `options` holds
// `databaseUrl` (else GNOMON_DATABASE_URL) and `tls`
// ("verify", "unverified" or "plaintext"). The pool comes from the
// configuration's [pool] section: at most 2 connections unless pool.max says
// otherwise.
class Client {
  constructor(config = null, options = {}) {
    try {
      this._inner = new native.Client(config, options)
    } catch (e) {
      rethrow(e)
    }
  }

  // A caller that runs each call as the user the verified `claims` name,
  // under row-level security.
  asUser(claims) {
    return new Caller(this._inner.asUser(claims))
  }

  // A caller that runs the queue (runQueue, countDue) in one Tenant and
  // Scope. A null Tenant is the default Tenant of a single-tenant deployment.
  asWorker(tenant, scope) {
    return new Caller(this._inner.asWorker(tenant ?? null, scope))
  }
}

// The release, which the npm packages, the wheel, the server and the Rust
// crate share.
const version = native.version()

// The oldest and newest gnomon.schema_version this release runs against, both
// included. A database outside them fails each call with schema_version.
const schemaVersions = Object.freeze(native.schemaVersions())

module.exports = {
  Client,
  Caller,
  GnomonError,
  OPERATIONS,
  errorCodes: native.errorCodes,
  version,
  schemaVersions,
}
