/**
 * Wire protocol for the Close Agent SDK runtime: newline-delimited JSON-RPC 2.0
 * over byte streams, plus the request/result/notification shapes shared with
 * the close sdk server and the Python SDK.
 */

import { randomUUID } from 'node:crypto'
import type { Readable, Writable } from 'node:stream'
import { StringDecoder } from 'node:string_decoder'

export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue }
export type JsonObject = { [key: string]: JsonValue }
export type JsonRpcId = string | number

export class JsonRpcResponseError extends Error {
  constructor(readonly code: number | undefined, message: string, readonly data?: unknown) {
    super(message)
    this.name = 'JsonRpcResponseError'
  }
}

export type RequestHandler = (method: string, params: JsonObject) => Promise<unknown> | unknown
export type NotificationHandler = (method: string, params: JsonObject) => void

export interface JsonRpcTransportPeer {
  request(method: string, params: object, signal?: AbortSignal): Promise<unknown>
  notify(method: string, params?: object): void
}

interface Pending {
  resolve: (value: unknown) => void
  reject: (error: Error) => void
}

function objectParams(params: unknown): JsonObject {
  return params !== null && typeof params === 'object' && !Array.isArray(params)
    ? (params as JsonObject)
    : {}
}

export class JsonRpcLineTransport implements JsonRpcTransportPeer {
  private buffer = ''
  private failure: Error | undefined
  private readonly decoder = new StringDecoder('utf8')
  private started = false
  private requestHandler: RequestHandler | undefined
  private notificationHandler: NotificationHandler | undefined
  private readonly pending = new Map<JsonRpcId, Pending>()

  constructor(
    private readonly input: Readable,
    private readonly output: Writable,
  ) {}

  start(): void {
    if (this.started) return
    this.started = true
    this.input.on('data', this.onData)
    this.input.on('error', this.onInputError)
    this.input.on('end', this.onInputEnd)
  }

  close(): void {
    this.input.off('data', this.onData)
    this.input.off('error', this.onInputError)
    this.input.off('end', this.onInputEnd)
    this.failPending(new Error('JSON-RPC transport closed'))
  }

  onRequest(handler: RequestHandler): void {
    this.requestHandler = handler
  }

  onNotification(handler: NotificationHandler): void {
    this.notificationHandler = handler
  }

  request(method: string, params: object, signal?: AbortSignal): Promise<unknown> {
    if (this.failure !== undefined) return Promise.reject(this.failure)
    const id = `req_${randomUUID().replaceAll('-', '')}`
    return new Promise((resolve, reject) => {
      if (signal?.aborted) {
        reject(new Error(`JSON-RPC request aborted: ${String(signal.reason)}`))
        return
      }
      let detach = (): void => {}
      if (signal !== undefined) {
        const onAbort = (): void => {
          this.pending.delete(id)
          reject(new Error(`JSON-RPC request aborted: ${String(signal.reason)}`))
        }
        signal.addEventListener('abort', onAbort, { once: true })
        detach = () => signal.removeEventListener('abort', onAbort)
      }
      this.pending.set(id, {
        resolve: (value) => { detach(); resolve(value) },
        reject: (error) => { detach(); reject(error) },
      })
      try {
        this.write({ jsonrpc: '2.0', id, method, params })
      } catch (error) {
        this.pending.delete(id)
        detach()
        reject(error instanceof Error ? error : new Error(String(error)))
      }
    })
  }

  notify(method: string, params?: object): void {
    this.write(params === undefined ? { jsonrpc: '2.0', method } : { jsonrpc: '2.0', method, params })
  }

  private readonly onData = (chunk: Buffer | string): void => {
    this.buffer += typeof chunk === 'string' ? chunk : this.decoder.write(chunk)
    this.drainLines()
  }

  private drainLines(): void {
    for (;;) {
      const newline = this.buffer.indexOf('\n')
      if (newline < 0) break
      const line = this.buffer.slice(0, newline).trim()
      this.buffer = this.buffer.slice(newline + 1)
      if (!line) continue
      this.handleLine(line)
    }
  }

  private readonly onInputError = (error: Error): void => {
    this.failPending(error)
  }

  private readonly onInputEnd = (): void => {
    this.buffer += this.decoder.end()
    this.drainLines()
    this.failPending(new Error('JSON-RPC input closed'))
  }

  private handleLine(line: string): void {
    let frame: unknown
    try {
      frame = JSON.parse(line)
    } catch {
      return
    }
    if (!frame || typeof frame !== 'object') return
    const obj = frame as Record<string, unknown>
    const id = obj.id
    const method = obj.method
    if ((typeof id === 'string' || typeof id === 'number') && typeof method === 'string') {
      this.handleIncomingRequest(id, method, objectParams(obj.params))
      return
    }
    if (typeof id === 'string' || typeof id === 'number') {
      this.handleIncomingResponse(id, obj)
    }
  }

  private handleIncomingRequest(id: JsonRpcId, method: string, params: JsonObject): void {
    const handler = this.requestHandler
    if (!handler) {
      this.writeError(id, -32601, `method not found: ${method}`)
      return
    }
    Promise.resolve()
      .then(() => handler(method, params))
      .then(
        (result) => this.write({ jsonrpc: '2.0', id, result }),
        (error: unknown) =>
          this.writeError(id, -32603, error instanceof Error ? error.message : String(error)),
      )
  }

  private handleIncomingResponse(id: JsonRpcId, frame: Record<string, unknown>): void {
    const pending = this.pending.get(id)
    if (!pending) return
    this.pending.delete(id)
    if (frame.error && typeof frame.error === 'object') {
      const err = frame.error as Record<string, unknown>
      pending.reject(
        new JsonRpcResponseError(
          typeof err.code === 'number' ? err.code : undefined,
          typeof err.message === 'string' ? err.message : 'JSON-RPC error',
          err.data,
        ),
      )
      return
    }
    pending.resolve(frame.result)
  }

  private writeError(id: JsonRpcId, code: number, message: string): void {
    this.write({ jsonrpc: '2.0', id, error: { code, message } })
  }

  private write(message: Record<string, unknown>): void {
    this.output.write(`${JSON.stringify(message)}\n`)
  }

  private failPending(error: Error): void {
    this.failure ??= error
    const pending = [...this.pending.values()]
    this.pending.clear()
    for (const waiter of pending) waiter.reject(error)
  }
}

// Re-exported protocol method and notification names.
export const SDK_METHODS = {
  initialize: 'initialize',
  prompt: 'session/prompt',
  query: 'session/query',
  resume: 'session/resume',
  wait: 'session/wait',
  cwdGet: 'session/working-directory/get',
  cwdSet: 'session/working-directory/set',
  shutdown: 'shutdown',
} as const

export const SDK_NOTIFICATIONS = {
  event: 'session.event',
  status: 'session.status',
  queryCompleted: 'session.query.completed',
  userQuestionCancelled: 'user-question.cancelled',
} as const
