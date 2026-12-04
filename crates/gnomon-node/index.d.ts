// The types of the Node binding's entry point, index.js. The native addon's
// own types are native.d.ts, which napi-rs generates.
//
// A request is the body the HTTP route of the same operation takes, and a
// result is the body it returns (ADR-0017). `add_episode` and `get_as_of`
// are typed here; the other operations take and return plain JSON until the
// generated types land.

import type { ClientOptions } from './native'

export type { ClientOptions }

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
  addEpisode(request: AddEpisodeRequest): Promise<AddEpisodeResponse>
  getAsOf(request: GetAsOfRequest): Promise<GetAsOfResponse>
  context(request: Request): Promise<Json>
  maintain(request: Request): Promise<Json>
  runQueue(request?: Request): Promise<Json>
  countDue(request?: Request): Promise<Json>
  traverse(request: Request): Promise<Json>
  search(request: Request): Promise<Json>
  citations(request: Request): Promise<Json>
  listNodeEpisodes(request: Request): Promise<Json>
  retractEpisode(request: Request): Promise<Json>
  eraseEpisode(request: Request): Promise<Json>
  eraseNode(request: Request): Promise<Json>
  eraseEdge(request: Request): Promise<Json>
  eraseScope(request: Request): Promise<Json>
  registerKind(request: Request): Promise<Json>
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

/** The release, which the npm packages, the wheel, the server and the Rust crate share. */
export declare const version: string

/**
 * The oldest and newest `gnomon.schema_version` this release runs against,
 * both included. A database outside them fails each call with
 * `schema_version`.
 */
export declare const schemaVersions: Readonly<{ oldest: number; newest: number }>
