/**
 * Low-level JSON-RPC client for the Close Agent SDK runtime subprocess (close sdk).
 * Mirrors the Python SDK's CloseClient protocol client layout:
 * owns the child process, fans notifications to subscriptions, answers
 * server-initiated approval/question requests, and tears down through a
 * bounded shutdown ladder.
 */

import { spawn, type ChildProcess } from 'node:child_process'
import {
  JsonRpcLineTransport,
  JsonRpcResponseError,
  SDK_METHODS,
  type JsonObject,
} from './protocol.js'

export class TransportClosedError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'TransportClosedError'
  }
}

export class RequestTimeoutError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'RequestTimeoutError'
  }
}

export class SdkProtocolError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'SdkProtocolError'
  }
}

export interface CloseClientOptions {
  closeBin?: string
  cwd?: string
  env?: Record<string, string>
  initializeTimeoutMs?: number
  requestTimeoutMs?: number
  shutdownTimeoutMs?: number
  onApprovalRequest?: (params: JsonObject) => Promise<string> | string
  onUserQuestion?: (params: JsonObject) => Promise<JsonObject> | JsonObject
}

export interface Notification {
  method: string
  params: JsonObject
  sessionId?: string
}

export interface InitializeResult {
  serverInfo: { name: string; version: string }
}

export interface NotificationSubscription extends AsyncIterable<Notification> {
  next(): Promise<Notification>
  tryNext(): Notification | undefined
  close(): void
}

class SubscriptionImpl implements NotificationSubscription {
  private readonly queue: Notification[] = []
  private readonly waiters: { resolve: (n: Notification) => void; reject: (e: Error) => void }[] = []
  private failure: Error | undefined
  private closed = false

  constructor(private readonly filter?: (n: Notification) => boolean) {}

  push(notification: Notification): void {
    if (this.closed) return
    if (this.filter !== undefined && !this.filter(notification)) return
    const waiter = this.waiters.shift()
    if (waiter) waiter.resolve(notification)
    else this.queue.push(notification)
  }

  fail(error: Error): void {
    this.failure ??= error
    for (const w of this.waiters.splice(0)) w.reject(this.failure)
  }

  next(): Promise<Notification> {
    const queued = this.queue.shift()
    if (queued) return Promise.resolve(queued)
    if (this.failure) return Promise.reject(this.failure)
    if (this.closed) return Promise.reject(new TransportClosedError('subscription closed'))
    return new Promise((resolve, reject) => this.waiters.push({ resolve, reject }))
  }

  tryNext(): Notification | undefined {
    return this.queue.shift()
  }

  close(): void {
    this.closed = true
    this.queue.length = 0
    this.fail(new TransportClosedError('notification subscription closed'))
  }

  async *[Symbol.asyncIterator](): AsyncIterator<Notification> {
    for (;;) yield await this.next()
  }
}

export class CloseClient {
  private child: ChildProcess | undefined
  private transport: JsonRpcLineTransport | undefined
  private readonly subscriptions = new Set<SubscriptionImpl>()
  private readonly pendingRuntimeRequests = new Map<string, AbortController>()
  private stderrTail: string[] = []
  private closing = false

  constructor(readonly options: CloseClientOptions = {}) {}

  start(): void {
    if (this.closing) throw new TransportClosedError('Close SDK runtime client is closed')
    if (this.child !== undefined) return
    const binary = this.options.closeBin ?? process.env.CLOSE_BIN ?? 'close'
    const env = { ...process.env, ...(this.options.env ?? {}) }
    const child = spawn(binary, ['sdk'], {
      cwd: this.options.cwd,
      env,
      stdio: ['pipe', 'pipe', 'pipe'],
    })
    this.child = child
    child.stdin.on('error', () => {})
    child.stderr.setEncoding('utf8')
    child.stderr.on('data', (chunk: string) => {
      for (const line of chunk.split('\n')) {
        if (line.trim()) this.stderrTail.push(line)
      }
      if (this.stderrTail.length > 400) this.stderrTail = this.stderrTail.slice(-400)
    })
    child.once('exit', () => {
      for (const sub of this.subscriptions) sub.fail(new TransportClosedError('Close SDK runtime exited'))
    })
    const transport = new JsonRpcLineTransport(child.stdout, child.stdin)
    transport.onRequest(async (method, params) => this.handleRuntimeRequest(method, params))
    transport.start()
    this.transport = transport
  }

  private async handleRuntimeRequest(method: string, params: JsonObject): Promise<unknown> {
    if (method === 'approval/request') {
      const handler = this.options.onApprovalRequest
      if (!handler) return { outcome: 'rejected' }
      let outcome = await handler(params)
      if (!['allowed-once', 'rejected', 'cancelled'].includes(outcome)) outcome = 'rejected'
      return { outcome }
    }
    if (method === 'user-question/ask') {
      const handler = this.options.onUserQuestion
      if (!handler) return { cancelled: true }
      return await handler(params)
    }
    throw new SdkProtocolError(`unknown runtime request: ${method}`)
  }

  subscribe(filter?: (n: Notification) => boolean): NotificationSubscription {
    const sub = new SubscriptionImpl(filter)
    this.subscriptions.add(sub)
    return {
      next: () => sub.next(),
      tryNext: () => sub.tryNext(),
      close: () => {
        this.subscriptions.delete(sub)
        sub.close()
      },
      [Symbol.asyncIterator]: () => sub[Symbol.asyncIterator](),
    }
  }

  private async request(method: string, params: JsonObject | undefined, timeoutMs?: number): Promise<unknown> {
    if (!this.transport) throw new TransportClosedError('Close SDK runtime is not started')
    const effective = timeoutMs ?? this.options.requestTimeoutMs
    if (effective === undefined) return await this.transport.request(method, params ?? {})
    return await Promise.race([
      this.transport.request(method, params ?? {}),
      new Promise<never>((_, reject) =>
        setTimeout(() => reject(new RequestTimeoutError(`${method} timed out`)), effective),
      ),
    ])
  }

  async initialize(params: {
    cwd: string
    provider?: string
    model?: string
    reasoningEffort?: string
    maxTokens?: number
    approvalRequests?: boolean
    userQuestions?: boolean
  }): Promise<InitializeResult> {
    const payload: JsonObject = {
      cwd: params.cwd,
      provider: params.provider ?? 'mock',
      model: params.model ?? 'mock-model',
    }
    if (params.reasoningEffort !== undefined) payload.reasoningEffort = params.reasoningEffort
    if (params.maxTokens !== undefined) payload.maxTokens = params.maxTokens
    if (params.approvalRequests) payload.approvalRequests = true
    if (params.userQuestions) payload.capabilities = { userQuestions: true }
    const raw = await this.request(SDK_METHODS.initialize, payload, this.options.initializeTimeoutMs ?? 30000)
    return raw as InitializeResult
  }

  async sessionPrompt(sessionId: string, contentBlocks: JsonObject[], timeZone?: string): Promise<string> {
    const payload: JsonObject = { sessionId, contentBlocks }
    if (timeZone !== undefined) payload.timeZone = timeZone
    const result = await this.request(SDK_METHODS.prompt, payload)
    if (!result || typeof result !== 'object' || typeof (result as JsonObject).messageId !== 'string') {
      throw new SdkProtocolError('session/prompt response is missing messageId')
    }
    return (result as { messageId: string }).messageId
  }

  async sessionQuery(sessionId: string, contentBlocks: JsonObject[]): Promise<JsonObject> {
    const result = await this.request(SDK_METHODS.query, { sessionId, contentBlocks })
    if (!result || typeof result !== 'object') throw new SdkProtocolError('session/query response is not an object')
    const obj = result as JsonObject
    if (obj.kind !== 'prompt' && obj.kind !== 'command') {
      throw new SdkProtocolError('session/query response has an unknown kind')
    }
    return obj
  }

  async sessionResume(sessionId: string, permissionMode?: string): Promise<void> {
    const payload: JsonObject = { sessionId }
    if (permissionMode !== undefined) payload.permissionMode = permissionMode
    await this.request(SDK_METHODS.resume, payload)
  }

  async sessionWait(sessionId: string, timeoutMs?: number): Promise<void> {
    await this.request(SDK_METHODS.wait, { sessionId }, timeoutMs)
  }

  async getWorkingDirectory(sessionId: string): Promise<string> {
    const result = await this.request(SDK_METHODS.cwdGet, { sessionId })
    const cwd = result && typeof result === 'object' ? (result as JsonObject).cwd : undefined
    if (typeof cwd !== 'string') throw new SdkProtocolError('working-directory/get response is missing cwd')
    return cwd
  }

  async setWorkingDirectory(sessionId: string, path: string): Promise<string> {
    const result = await this.request(SDK_METHODS.cwdSet, { sessionId, path })
    const cwd = result && typeof result === 'object' ? (result as JsonObject).cwd : undefined
    if (typeof cwd !== 'string') throw new SdkProtocolError('working-directory/set response is missing cwd')
    return cwd
  }

  async close(): Promise<void> {
    if (this.closing) return
    this.closing = true
    if (!this.child) return
    const timeout = this.options.shutdownTimeoutMs ?? 2000
    try {
      await this.request(SDK_METHODS.shutdown, {}, timeout)
    } catch {
      // ignore; the kill ladder below still reaps the child
    }
    try {
      this.child.stdin?.end()
    } catch {}
    const exited = await new Promise<boolean>((resolve) => {
      if (!this.child || this.child.exitCode !== null) return resolve(true)
      const timer = setTimeout(() => resolve(false), timeout)
      this.child.once('exit', () => {
        clearTimeout(timer)
        resolve(true)
      })
    })
    if (!exited && this.child.exitCode === null) this.child.kill('SIGTERM')
    if (this.child.exitCode === null) {
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          this.child?.kill('SIGKILL')
          resolve()
        }, timeout)
        this.child?.once('exit', () => {
          clearTimeout(timer)
          resolve()
        })
      })
    }
    this.transport?.close()
    this.child = undefined
    this.transport = undefined
    for (const sub of this.subscriptions) sub.close()
    this.subscriptions.clear()
  }
}

export { JsonRpcResponseError }
