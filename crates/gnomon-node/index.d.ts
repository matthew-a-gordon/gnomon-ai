// The types of the Node binding's entry point, index.js. The native addon's
// own types are native.d.ts, which napi-rs generates.
//
// A request is the body the HTTP route of the same operation takes, and a
// result is the body it returns (ADR-0017). Their types are api.d.ts, which
// scripts/api-types.js generates from the server's OpenAPI document, so they
// follow the Rust types. Run `npm run types` after a change to one.

import type { ErrorCode, Json, Operations } from './api'

export * from './api'

/** A chat request, as a model function gets it. */
export interface ModelRequest {
  role: 'main' | 'small'
  /** The system prompt. */
  instructions: string
  messages: { author: 'user' | 'assistant'; text: string }[]
  /** The JSON Schema the reply must have. */
  schema: { [key: string]: Json }
}

/** What a model function returns: the reply's JSON text, or it with usage. */
export type ModelReply =
  | string
  | {
      text: string
      usage?: {
        model: string | null
        input_tokens: number
        output_tokens: number
        cost_usd: number | null
      } | null
    }

/**
 * How the Client connects, and the roles that are your own async functions
 * (#59). A function that throws `ModelRefused` fails the stage without a
 * retry. An error with an HTTP `status` (or `statusCode`) is retried after
 * 429 or 5xx only. Any other error is retried as a network error. Each call
 * is cut off at `callbackDeadlineMs`. Dropping a call's Promise does not
 * stop the call, or a function it is waiting on.
 */
export interface ClientOptions {
  /** The connection string. Left out, it is GNOMON_DATABASE_URL. */
  databaseUrl?: string
  /** "verify" (the default), "unverified" or "plaintext". */
  tls?: 'verify' | 'unverified' | 'plaintext'
  /** The chat model, for both roles, in place of models.main and models.small. */
  model?: (request: ModelRequest) => ModelReply | Promise<ModelReply>
  /** The embedder: one vector for each text. */
  embedder?: (
    texts: string[],
    kind: 'document' | 'query',
  ) => ArrayLike<number>[] | Promise<ArrayLike<number>[]>
  /** The reranker: each document's index in `documents` and its score. */
  reranker?: (
    query: string,
    documents: string[],
  ) => { index: number; score: number }[] | Promise<{ index: number; score: number }[]>
  /** The most texts one embedder call gets. Left out, it is 64. */
  embedderMaxBatch?: number
  /** How long a role's function may take, in milliseconds. Left out, it is 120000. */
  callbackDeadlineMs?: number
}

/** Throw it in a model function to say the model refused. It is not retried. */
export declare class ModelRefused extends Error {
  constructor(reason?: string)
  readonly name: 'ModelRefused'
  readonly reason: string
}

/** A request body: an object of JSON values. */
export type Request = { [key: string]: Json }

/** The request of an operation. */
type Req<Name extends keyof Operations> = Operations[Name]['request']
/** The response of an operation. */
type Res<Name extends keyof Operations> = Promise<Operations[Name]['response']>

/**
 * The error of every failed gnomon call. Its `message` is the public detail,
 * which is safe to show to a user of the consumer. `private_detail` is the
 * full text of the error, which can name a host, a table or a value from a
 * request, so log it and do not show it.
 *
 * Only the server's Surfaces, HTTP and MCP, raise the codes `unauthenticated`
 * and `rate_limited`: this binding verifies no token and has no rate limiter.
 * They stay in `ErrorCode` so that every code has a class.
 */
export declare class GnomonError extends Error {
  /** `privateDetail`, left out, is `message`. */
  constructor(code: ErrorCode, message: string, privateDetail?: string)
  readonly name: 'GnomonError'
  readonly code: ErrorCode
  /** The full text of the error. Log it on purpose; do not show it. */
  readonly private_detail: string
  static readonly CODES: readonly ErrorCode[]
}

/**
 * A Client acting as one user, or as the worker of one Scope. Every method
 * returns a Promise. Dropping the Promise does not stop the call.
 */
export declare class Caller {
  /** Runs one operation by name with the request body its route takes. */
  call(operation: string, request?: Request): Promise<Json>

  // The Pipeline calls: the entry point.

  /**
   * Stores an Episode and runs its stages. `wait` defaults to true: the
   * Promise settles when every stage has run. With `wait: false` it settles
   * once the Episode is stored, and runQueue runs the stages.
   */
  addEpisode(request: Req<'add_episode'>): Res<'add_episode'>
  /**
   * Repairs a Scope (`{ scope, valid_at? }`): fills the Sentences,
   * embeddings, Node summaries and Communities that are missing or stale.
   */
  maintain(request: Req<'maintain'>): Res<'maintain'>
  /**
   * The rows the caller may read that answer `query`, within `max_tokens`,
   * as of a valid time and a known time, rendered as `text` for a model.
   */
  context(request: Req<'context'>): Res<'context'>
  /**
   * Runs queued stages until the queue is empty, `deadline_ms` passes or
   * `max_stages` have run. Call it on a caller from Client.asWorker.
   */
  runQueue(request?: Req<'run_queue'>): Res<'run_queue'>
  /** How many stages and Maintain runs are due in the worker's Scope. */
  countDue(request?: Req<'count_due'>): Res<'count_due'>

  // The Store calls, beside them.

  /** Reads an Episode, a Node or an Edge as of a valid time and a known time. */
  getAsOf(request: Req<'get_as_of'>): Res<'get_as_of'>
  /** The Edges from and to `node_id`, a page at a time (`cursor`). */
  traverse(request: Req<'traverse'>): Res<'traverse'>
  /** Searches by `text`, an `embedding`, or `seeds` and their neighbourhood. */
  search(request: Req<'search'>): Res<'search'>
  /** The Episodes a Node or Edge Version (`version_id`) cites, a page at a time. */
  citations(request: Req<'citations'>): Res<'citations'>
  /** The Episodes that mention `node_id`, a page at a time. */
  listNodeEpisodes(request: Req<'list_node_episodes'>): Res<'list_node_episodes'>
  /** Retracts `episode_id`: it stays in history and stops being believed. */
  retractEpisode(request: Req<'retract_episode'>): Res<'retract_episode'>
  /** Erases `episode_id` and what only it supported. Needs the Erasure grant. */
  eraseEpisode(request: Req<'erase_episode'>): Res<'erase_episode'>
  /** Erases `node_id`, its Versions and its Edges. Needs the Erasure grant. */
  eraseNode(request: Req<'erase_node'>): Res<'erase_node'>
  /** Erases `edge_id` and its Versions. Needs the Erasure grant. */
  eraseEdge(request: Req<'erase_edge'>): Res<'erase_edge'>
  /** Erases a whole `scope`. Needs the Erasure grant. */
  eraseScope(request: Req<'erase_scope'>): Res<'erase_scope'>
  /** Registers a Node or Edge Kind. Needs the Kind registration grant. */
  registerKind(request: Req<'register_kind'>): Res<'register_kind'>
  /** Reads a Kind by `name`. */
  readKind(request: Req<'read_kind'>): Res<'read_kind'>
  /**
   * The JSON Schema of every Kind the Tenant registered, flattened with its
   * ancestors, for a consumer's own type generator. Property values cross
   * the binding as plain JSON, and no Kind-specific class is generated.
   */
  kindSchemas(request?: Req<'kind_schemas'>): Res<'kind_schemas'>
}

/**
 * One client per process, made at module scope. Creating it reads the
 * configuration and opens no connection.
 */
export declare class Client {
  /**
   * `config` is the path of a TOML file, an object, or null for the
   * environment alone; `GNOMON_*` variables are laid over it.
   */
  constructor(config?: string | { [key: string]: Json } | null, options?: ClientOptions)
  /** A caller that runs each call as the user the verified claims name. */
  asUser(claims: { [key: string]: Json }): Caller
  /**
   * A caller that runs the queue in one Tenant and Scope. `user` is the
   * person a background job works for, if any: an Episode the worker records
   * names them in `recorded_by`.
   */
  asWorker(tenant: string | null | undefined, scope: string, user?: string | null): Caller
}

/** Each method of Caller and the operation it calls. */
export declare const OPERATIONS: Readonly<Record<string, string>>

/** The core's stable error codes, from the native addon. */
export declare function errorCodes(): string[]

/** The core's operations, in the documented order, from the native addon. */
export declare function operations(): string[]

/** The release, which the npm packages, the wheel, the server and the Rust crate share. */
export declare const version: string

/**
 * The oldest and newest `gnomon.schema_version` this release runs against,
 * both included. A database outside them fails each call with
 * `schema_version`.
 */
export declare const schemaVersions: Readonly<{ oldest: number; newest: number }>
