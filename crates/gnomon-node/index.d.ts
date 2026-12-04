// The types of the Node binding's entry point, index.js. The native addon's
// own types are native.d.ts, which napi-rs generates.
//
// A request is the body the HTTP route of the same operation takes, and a
// result is the body it returns (ADR-0017). `add_episode` and `get_as_of`
// are typed here; the other operations take and return plain JSON until the
// generated types land.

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

/** A JSON value, as a request body or a result holds it. */
export type Json = null | boolean | number | string | Json[] | { [key: string]: Json }

/** A request body: an object of JSON values. */
export type Request = { [key: string]: Json }

export interface AddEpisodeRequest {
  /** The Tenant to write in. Left out, it is the default Tenant. */
  tenant?: string
  scope: string
  content: string
  /** When the Episode happened, as an RFC 3339 time. */
  reference_time: string
  authority?: number
  /** The Episode's ID, to resume an earlier call. Left out, one is made. */
  episode_id?: string
  /** Whether to run the stages before returning. Left out, it is true. */
  wait?: boolean
  background?: string[]
}

export interface StageView {
  stage: string
  status: 'written' | 'unchanged' | 'failed' | 'pending'
}

export interface AddEpisodeResponse {
  episode_id: string
  complete: boolean
  stages: StageView[]
}

export type AsOfTarget =
  | { type: 'episode'; id: string }
  | { type: 'node'; id: string }
  | { type: 'edge'; id: string }

export interface GetAsOfRequest {
  tenant?: string
  target: AsOfTarget
  /** When in the world, as an RFC 3339 time. Left out, it is now. */
  valid_at?: string
  /** According to what gnomon believed at this RFC 3339 time. */
  known_at?: string
}

export interface EpisodeView {
  id: string
  tenant: string
  scope: string
  content: string
  reference_time: string
  authority: number | null
  recorded_at: string
  recorded_by: string | null
  retracted: { [key: string]: Json } | null
}

export interface GetAsOfResponse {
  episode: EpisodeView | null
  node: { [key: string]: Json } | null
  edge: { [key: string]: Json } | null
}

/** The stable error codes (ADR-0017). */
export type ErrorCode =
  | 'schema_version'
  | 'invalid_embedding_dimension'
  | 'invalid_kind'
  | 'kind_conflict'
  | 'invalid_write'
  | 'tenant_required'
  | 'tenant_mismatch'
  | 'invalid_connection'
  | 'stage_claim_lost'
  | 'forbidden'
  | 'conflict'
  | 'unavailable'
  | 'rolled_back'
  | 'database'
  | 'episode_id_reused'
  | 'background_unreadable'
  | 'background_other_scope'
  | 'too_much_background'
  | 'invalid_request'
  | 'rate_limited'
  | 'unauthenticated'

/** The error of every failed gnomon call. */
export declare class GnomonError extends Error {
  constructor(code: ErrorCode, message: string)
  readonly name: 'GnomonError'
  readonly code: ErrorCode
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
  addEpisode(request: AddEpisodeRequest): Promise<AddEpisodeResponse>
  /**
   * Repairs a Scope (`{ scope, valid_at? }`): fills the Sentences,
   * embeddings, Node summaries and Communities that are missing or stale.
   */
  maintain(request: Request): Promise<Json>
  /**
   * The rows the caller may read that answer `query`, within `max_tokens`,
   * as of a valid time and a known time, rendered as `text` for a model.
   */
  context(request: Request): Promise<Json>
  /**
   * Runs queued stages until the queue is empty, `deadline_ms` passes or
   * `max_stages` have run. Call it on a caller from Client.asWorker.
   */
  runQueue(request?: Request): Promise<Json>
  /** How many stages and Maintain runs are due in the worker's Scope. */
  countDue(request?: Request): Promise<Json>

  // The Store calls, beside them.

  /** Reads an Episode, a Node or an Edge as of a valid time and a known time. */
  getAsOf(request: GetAsOfRequest): Promise<GetAsOfResponse>
  /** The Edges from and to `node_id`, a page at a time (`cursor`). */
  traverse(request: Request): Promise<Json>
  /** Searches by `text`, an `embedding`, or `seeds` and their neighbourhood. */
  search(request: Request): Promise<Json>
  /** The Episodes a Node or Edge Version (`version_id`) cites, a page at a time. */
  citations(request: Request): Promise<Json>
  /** The Episodes that mention `node_id`, a page at a time. */
  listNodeEpisodes(request: Request): Promise<Json>
  /** Retracts `episode_id`: it stays in history and stops being believed. */
  retractEpisode(request: Request): Promise<Json>
  /** Erases `episode_id` and what only it supported. Needs the Erasure grant. */
  eraseEpisode(request: Request): Promise<Json>
  /** Erases `node_id`, its Versions and its Edges. Needs the Erasure grant. */
  eraseNode(request: Request): Promise<Json>
  /** Erases `edge_id` and its Versions. Needs the Erasure grant. */
  eraseEdge(request: Request): Promise<Json>
  /** Erases a whole `scope`. Needs the Erasure grant. */
  eraseScope(request: Request): Promise<Json>
  /** Registers a Node or Edge Kind. Needs the Kind registration grant. */
  registerKind(request: Request): Promise<Json>
  /** Reads a Kind by `name`. */
  readKind(request: Request): Promise<Json>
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
  /** A caller that runs the queue in one Tenant and Scope. */
  asWorker(tenant: string | null | undefined, scope: string): Caller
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
