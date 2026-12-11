// What the package's types allow and refuse, checked by `tsc --noEmit`
// (scripts/test-node.sh) and never run. Each `@ts-expect-error` line must be
// a type error: if the types stopped refusing it, tsc would fail on the
// unused directive.

import {
  Client,
  GnomonError,
  ModelRefused,
  OPERATIONS,
  schemaVersions,
  version,
} from '../index'
import type { AddEpisodeResponse, ErrorCode, Json, RunQueueResponse } from '../index'

export async function allowed(): Promise<void> {
  const client = new Client(null, { databaseUrl: 'postgres://localhost/db', tls: 'plaintext' })
  new Client('gnomon.toml')
  new Client({ pipeline: { queue_grace: 0 } }, {
    model: async (request) => (request.role === 'main' ? '{}' : { text: '{}', usage: null }),
    embedder: async (texts, kind) => texts.map(() => new Float32Array(kind === 'query' ? 3 : 4)),
    reranker: (_query, documents) => documents.map((_, index) => ({ index, score: 1 })),
    embedderMaxBatch: 16,
    callbackDeadlineMs: 5000,
  })

  const caller = client.asUser({ sub: 'user-1', app_metadata: { tenant_id: 't', scopes: ['support'] } })
  const added: AddEpisodeResponse = await caller.addEpisode({
    scope: 'support',
    content: 'Jo reported a billing problem.',
    reference_time: '2026-03-01T09:00:00Z',
    wait: false,
  })
  const id: string = added.episode_id
  await caller.getAsOf({ target: { type: 'episode', id } })
  await caller.context({ query: 'billing', max_tokens: 500 })

  const worker = client.asWorker(null, 'support')
  client.asWorker('6f1d3a52-9c1e-4c0b-8f0e-2d5b7c9a1e44', 'support', 'user-7')
  client.asWorker(undefined, 'support', null)
  const ran: RunQueueResponse = await worker.runQueue()
  await worker.runQueue({ deadline_ms: 20000, max_stages: 10 })
  await worker.countDue()
  const anything: Json = await caller.call('search', { text: 'Jo' })

  try {
    await caller.retractEpisode({ episode_id: id })
  } catch (e) {
    if (e instanceof GnomonError) {
      const code: ErrorCode = e.code
      const publicDetail: string = e.message
      const privateDetail: string = e.private_detail
      void [code, publicDetail, privateDetail]
    }
  }
  throw new ModelRefused('no')
  void [ran, anything, OPERATIONS, version, schemaVersions.oldest]
}

export async function refused(client: Client): Promise<void> {
  // @ts-expect-error: tls is one of three names
  new Client(null, { tls: 'insecure' })
  // @ts-expect-error: a model function gets one request
  new Client(null, { model: async (a: string, b: string) => a + b })
  // @ts-expect-error: an embedder returns vectors
  new Client(null, { embedder: async (texts: string[]) => texts })

  // @ts-expect-error: a worker needs a Scope
  client.asWorker('t')
  // @ts-expect-error: the user is a user ID
  client.asWorker('t', 'support', 7)

  const caller = client.asUser({ sub: 'user-1' })
  // @ts-expect-error: an Episode needs its scope, content and reference_time
  await caller.addEpisode({ content: 'Jo' })
  await caller.addEpisode({
    scope: 'support',
    content: 'Jo',
    reference_time: '2026-03-01T09:00:00Z',
    // @ts-expect-error: a key the request does not have
    priority: 1,
  })
  // @ts-expect-error: deadline_ms is a number
  await caller.runQueue({ deadline_ms: '5000' })
  // @ts-expect-error: a target names its type
  await caller.getAsOf({ target: { id: 'x' } })
  // @ts-expect-error: context needs a query
  await caller.context({})

  const added = await caller.addEpisode({
    scope: 'support',
    content: 'Jo',
    reference_time: '2026-03-01T09:00:00Z',
  })
  // @ts-expect-error: a field the response does not have
  void added.node_ids
  // @ts-expect-error: episode_id is a string
  const n: number = added.episode_id
  // @ts-expect-error: not a stable error code
  const code: ErrorCode = 'not_found'
  void [n, code]
}
