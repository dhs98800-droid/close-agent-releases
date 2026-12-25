# Close Agent TypeScript SDK

TypeScript client for the Close Agent SDK runtime (`close sdk`), speaking the
same newline-delimited JSON-RPC 2.0 protocol as the Python SDK:

| File | Role |
|---|---|
| `src/protocol.ts` | `JsonRpcLineTransport` (NDJSON JSON-RPC 2.0), method/notification names, shared JSON types |
| `src/client.ts` | `CloseClient` — spawns `close sdk`, initialize, subscriptions, server request handlers, bounded shutdown ladder |
| `src/api.ts` | `CloseAgent` / `Session` — high-level run() collecting events until turn completion, slash commands |

## Usage

```ts
import { CloseAgent } from '@close-agent/sdk'

const agent = new CloseAgent({
  closeBin: '/path/to/close',
  provider: 'mock',
  model: 'mock-model',
})
const result = await agent.run('hello')
console.log(result.finalResponse, result.finishReason)
await agent.close()
```

## Notes

- Node >= 18, ESM (`"type": "module"`), strict TypeScript.
- `npm run build` compiles `src/` with `tsc`; `npm run typecheck` checks
  without emitting.
- Requests: `initialize`, `session/prompt`, `session/query`, `session/resume`,
  `session/wait`, `session/working-directory/get`, `session/working-directory/set`,
  `shutdown`. Notifications: `session.event`, `session.status`,
  `session.query.completed`, `user-question.cancelled`. Server requests:
  `approval/request` and `user-question/ask`.
