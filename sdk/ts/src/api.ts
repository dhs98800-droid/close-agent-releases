/**
 * High-level Close Agent SDK: CloseAgent and Session.
 */

import { randomUUID } from 'node:crypto'
import { CloseClient, type CloseClientOptions, type Notification } from './client.js'
import { SdkProtocolError } from './client.js'
import type { JsonObject } from './protocol.js'

export interface CloseAgentOptions extends CloseClientOptions {
  provider?: string
  model?: string
  reasoningEffort?: string
  maxTokens?: number
  approvalRequests?: boolean
  userQuestions?: boolean
  /** Working directory recorded on the session (defaults to process.cwd()). */
  cwd?: string
  /** Working directory for the spawned runtime subprocess. */
  runtimeCwd?: string
}

export interface RunResult {
  sessionId: string
  finalResponse: string
  finishReason: string | undefined
  events: JsonObject[]
  notifications: Notification[]
}

export type PromptInput = string | JsonObject | JsonObject[]

function normalizeBlocks(input: PromptInput): JsonObject[] {
  if (typeof input === 'string') return [{ type: 'text', text: input }]
  if (Array.isArray(input)) return input
  return [input]
}

export class Session {
  constructor(readonly agent: CloseAgent, readonly id: string) {}

  async getWorkingDirectory(): Promise<string> {
    await this.agent.start()
    return await this.agent.client.getWorkingDirectory(this.id)
  }

  async setWorkingDirectory(path: string): Promise<string> {
    await this.agent.start()
    return await this.agent.client.setWorkingDirectory(this.id, path)
  }

  async wait(timeoutMs?: number): Promise<void> {
    await this.agent.start()
    await this.agent.client.sessionWait(this.id, timeoutMs)
  }

  async prompt(input: PromptInput, timeZone?: string): Promise<string> {
    await this.agent.start()
    return await this.agent.client.sessionPrompt(this.id, normalizeBlocks(input), timeZone)
  }

  async query(input: PromptInput): Promise<JsonObject> {
    await this.agent.start()
    return await this.agent.client.sessionQuery(this.id, normalizeBlocks(input))
  }

  async run(input: PromptInput, options: { onNotification?: (n: Notification) => void; timeZone?: string; commandTimeoutMs?: number } = {}): Promise<RunResult> {
    await this.agent.start()
    const blocks = normalizeBlocks(input)
    const text = blocks.map((b) => (b.type === 'text' ? String(b.text ?? '') : '')).join('')
    const events: JsonObject[] = []
    const notifications: Notification[] = []
    const sub = this.agent.client.subscribe((n) => n.sessionId === this.id && (
      n.method === 'session.event' || n.method === 'session.status' || n.method === 'session.query.completed'
    ))
    try {
      const trimmed = text.trim()
      if (trimmed.startsWith('/') && !trimmed.includes('\n')) {
        const result = await this.agent.client.sessionQuery(this.id, blocks)
        if (result.kind === 'command') {
          const execution = (result.execution ?? {}) as JsonObject
          const res = (execution.result ?? {}) as JsonObject
          const textOut = String(res.text ?? '')
          return {
            sessionId: this.id,
            finalResponse: textOut,
            finishReason: String(res.kind ?? 'success'),
            events: [{ type: 'command/done', kind: res.kind, text: textOut }],
            notifications,
          }
        }
      } else {
        await this.agent.client.sessionPrompt(this.id, blocks, options.timeZone)
      }
      let response = ''
      let finishReason: string | undefined
      const deadline = Date.now() + (options.commandTimeoutMs ?? 300000)
      for (;;) {
        const remaining = deadline - Date.now()
        if (remaining <= 0) throw new SdkProtocolError('timed out waiting for the turn to finish')
        const n = await Promise.race([
          sub.next(),
          new Promise<never>((_, reject) => setTimeout(() => reject(new SdkProtocolError('timed out waiting for the turn to finish')), remaining)),
        ])
        notifications.push(n)
        options.onNotification?.(n)
        if (n.method === 'session.event') {
          const event = n.params.event as JsonObject | undefined
          if (event) {
            events.push(event)
            if (event.type === 'assistant/message') {
              const message = (event.message ?? {}) as JsonObject
              const content = Array.isArray(message.content) ? (message.content as JsonObject[]) : []
              response = content.filter((b) => b.type === 'text').map((b) => String(b.text ?? '')).join('')
              finishReason = typeof event.finishReason === 'string' ? event.finishReason : undefined
            } else if (event.type === 'turn/finished') {
              break
            }
          }
        }
      }
      return { sessionId: this.id, finalResponse: response, finishReason, events, notifications }
    } finally {
      sub.close()
    }
  }
}

export class CloseAgent {
  readonly client: CloseClient
  private initialized = false
  serverInfo: { name: string; version: string } | undefined

  constructor(readonly options: CloseAgentOptions = {}) {
    this.client = new CloseClient({
      ...options,
      cwd: options.runtimeCwd ?? options.cwd,
    })
  }

  async start(): Promise<void> {
    if (this.initialized) return
    this.client.start()
    const init = await this.client.initialize({
      cwd: this.options.cwd ?? process.cwd(),
      provider: this.options.provider ?? 'mock',
      model: this.options.model ?? 'mock-model',
      reasoningEffort: this.options.reasoningEffort,
      maxTokens: this.options.maxTokens,
      approvalRequests: this.options.approvalRequests,
      userQuestions: this.options.userQuestions,
    })
    this.serverInfo = init.serverInfo
    this.initialized = true
  }

  async close(): Promise<void> {
    await this.client.close()
    this.initialized = false
  }

  async startSession(sessionId?: string): Promise<Session> {
    await this.start()
    return new Session(this, sessionId ?? `session-${randomUUID().replaceAll('-', '')}`)
  }

  async resumeSession(sessionId: string): Promise<Session> {
    await this.start()
    await this.client.sessionResume(sessionId)
    return new Session(this, sessionId)
  }

  async run(input: PromptInput, options: { sessionId?: string; onNotification?: (n: Notification) => void; timeZone?: string } = {}): Promise<RunResult> {
    const session = await this.startSession(options.sessionId)
    return await session.run(input, options)
  }
}
