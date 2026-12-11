'use strict'

// The Node binding of gnomon (ADR-0016). The native addon (native.js, built
// by napi-rs) runs each operation; this file gives each operation a method
// and turns a failed call into a GnomonError that carries the stable code.
//
// Make one Client at module scope, then a Caller for each user with
// client.asUser(claims), where `claims` are the user's verified JWT claims.
// Every call runs as that user under row-level security.
//
// The Pipeline calls are the entry point:
//
// - addEpisode({ scope, content, reference_time }) stores an Episode and runs
//   its stages. It waits for them unless the request says `wait: false`.
// - maintain({ scope }) repairs a Scope: missing Sentences, embeddings,
//   summaries and Communities.
// - context({ query }) gives the rows that answer a query, rendered for a
//   model.
//
// The Store calls sit beside them: getAsOf, traverse, search, citations,
// listNodeEpisodes, retractEpisode, the Erasure calls (eraseEpisode,
// eraseNode, eraseEdge, eraseScope) and Kind registration (registerKind,
// readKind). Erasure and Kind registration fail with the code `forbidden`
// until the deployment grants them.
//
// client.asWorker(tenant, scope, user?) gives a caller for the queue:
// runQueue runs queued stages within a deadline and countDue says how many
// are due. The binding starts no worker of its own, so a consumer calls
// runQueue from its own scheduler. A stage still running at the deadline gets the
// `pipeline.queue_grace` setting to finish, then is abandoned and another
// worker finishes it once its lease ends. In a binding it is 0 unless set,
// so the call returns by its deadline.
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
// `message` is the public detail, safe to show to a user of the consumer.
// `private_detail` is the full text of the error, which can name a host, a
// table or a value from a request, so a consumer logs it and does not show
// it. Left out, it is the message. Only the server's surfaces raise
// 'unauthenticated' and 'rate_limited'; this binding verifies no token and has
// no rate limiter.
class GnomonError extends Error {
  constructor(code, message, privateDetail = message) {
    super(message)
    this.name = 'GnomonError'
    this.code = code
    // Not enumerable, so that JSON.stringify(error) and a spread of the
    // error, which a consumer may send to its own users, leave it out.
    Object.defineProperty(this, 'private_detail', { value: privateDetail })
  }
}
GnomonError.CODES = CODES

// A native error with a stable code becomes a GnomonError. Any other, such as
// a wrong argument, is thrown as it is.
function rethrow(error) {
  if (error && KNOWN.has(error.code)) {
    // The native error's reason is a JSON object of the two details.
    const { message, privateDetail } = JSON.parse(error.message)
    throw new GnomonError(error.code, message, privateDetail)
  }
  throw error
}

// Each method and the operation, and so the HTTP route, it calls. The
// Pipeline calls come first: they are the entry point. The Store calls sit
// beside them. A test checks this against the core's list.
const OPERATIONS = Object.freeze({
  addEpisode: 'add_episode',
  maintain: 'maintain',
  context: 'context',
  runQueue: 'run_queue',
  countDue: 'count_due',
  getAsOf: 'get_as_of',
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
  kindSchemas: 'kind_schemas',
})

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
      throw new GnomonError(outcome.error, outcome.message, outcome.privateDetail)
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

// Throw it in a model function to say the model refused. The Pipeline does not
// retry a refusal, as it does not retry a vendor's.
class ModelRefused extends Error {
  constructor(reason = '') {
    super(reason)
    this.name = 'ModelRefused'
    this.reason = String(reason)
  }
}

// What a role's function threw, by the rules both bindings share (#59): a
// refusal, an error with an HTTP status (as the OpenAI and Anthropic SDKs'
// errors carry), or any other error by its class's name. Its message is left
// out, because it could repeat what was sent.
function raised(error) {
  if (error instanceof ModelRefused) return { refused: error.reason }
  for (const key of ['status', 'statusCode']) {
    const status = error?.[key]
    if (Number.isInteger(status) && status >= 100 && status < 600) return { status }
  }
  return { name: error?.constructor?.name ?? typeof error }
}

// The consumer's function as the native addon calls it: with the arguments
// as one array, settling with { ok } or { error } and never rejecting. A typed
// array, such as a Float32Array vector, becomes a plain array.
function role(fn, name) {
  if (fn == null) return undefined
  if (typeof fn !== 'function') throw new TypeError(`${name} must be a function`)
  return async (args) => {
    let value
    try {
      value = await fn(...args)
    } catch (e) {
      return { error: raised(e) }
    }
    try {
      const text = JSON.stringify(value, (_, v) => (ArrayBuffer.isView(v) ? Array.from(v) : v))
      return { ok: text === undefined ? null : JSON.parse(text) }
    } catch {
      return { error: { notJson: true } }
    }
  }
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
//
// `options.model`, `options.embedder` and `options.reranker` replace a role
// with your own async function, in place of the configuration's `models`
// entry (#59):
//
// - model(request) gets { role, instructions, messages: [{ author, text }],
//   schema } and returns the reply's JSON text, or { text, usage }. It serves
//   both chat roles.
// - embedder(texts, kind) gets texts and 'document' or 'query', and returns
//   one vector for each text, at most `embedderMaxBatch` (default 64) a call.
// - reranker(query, documents) returns [{ index, score }].
//
// Throw ModelRefused for a refusal, which is not retried. An error with an
// HTTP `status` or `statusCode` is retried after 429 or 5xx only; any other
// error is retried as a network error. Each call is cut off after
// `callbackDeadlineMs` (default 120000). A Promise cannot be cancelled, so a
// call keeps running when its Promise is dropped, and so does a function it
// is waiting on: the deadline is what bounds them.
class Client {
  constructor(config = null, options = {}) {
    const nativeOptions = {
      databaseUrl: options.databaseUrl,
      tls: options.tls,
      model: role(options.model, 'model'),
      embedder: role(options.embedder, 'embedder'),
      reranker: role(options.reranker, 'reranker'),
      embedderMaxBatch: options.embedderMaxBatch,
      callbackDeadlineMs: options.callbackDeadlineMs,
    }
    try {
      this._inner = new native.Client(config, nativeOptions)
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
  // `user` is the person a background job works for, if any: an Episode the
  // worker records names them in `recorded_by`, which is null without one.
  asWorker(tenant, scope, user) {
    return new Caller(this._inner.asWorker(tenant ?? null, scope, user ?? null))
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
  ModelRefused,
  OPERATIONS,
  errorCodes: native.errorCodes,
  operations: native.operations,
  version,
  schemaVersions,
}
