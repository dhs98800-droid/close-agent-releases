# Model providers

Close Agent reaches models through three native wire protocols plus local
OpenAI-compatible servers, selected by configuration rather than by model name.

## Protocol selection

- `close-core/src/providers/mod.rs` defines `ApiWire` and the single builder
  entry point for providers.
- `close-core/src/providers/anthropic.rs`: native Anthropic Messages wire.
- `close-core/src/providers/gemini.rs`: native Gemini wire.
- `close-core/src/openai_provider/`: OpenAI-compatible HTTP with SSE, tool
  calls, vision and retry handling.
- `close-core/src/thinking/`: `ThinkingWire` dialect matrix and effort
  levels, with budget conversion per dialect.
- `close-core/src/vendors.rs` registers built-in vendors (domains, dialect,
  window, vision); `vendor_presets.rs` lets users add `[[vendors]]` presets
  that can narrow but never shadow built-ins.

## Discovery and capability

- `providers/discovery.rs` queries `/models` where the endpoint supports it;
  `endpoint.rs` and `probe.rs` probe capabilities with a one-token request
  (`CLOSE_DISABLE_PROBE=1` disables probing).
- `capability.rs` measures what the endpoint really accepts instead of
  assuming: tool schema support, parallel tool calls in one message, and the
  real context window.
- `provider_error.rs` maps the three provider failure classes to three
  different next actions without adding hidden retries.

## Secrets and network

API keys are stored in the OS keychain by `secrets.rs`, never in
`config.toml`, and masked in GUI responses. Outbound requests obey the egress
policy in `net.rs` (see `docs/security.md`).

## Adding a wire

Add a file under `close-core/src/providers/`, register it in
`providers/mod.rs` and update `thinking.rs` if the dialect needs new effort
mapping. Do not grow `openai_provider.rs` with unrelated protocols.
`close-core/tests/vendor_wire.rs` and `v310_keynames.rs` on the GUI side keep
the vendor table and displayed names consistent.
