# Vendor x dialect x thinking matrix (1.1.6)

> Measured = curl straight to the endpoint (2026-12-02, real bigmodel key); unit test = covered by cargo test;
> unverified = no evidence, not claimed.

| Vendor/endpoint | dialect | Supports toggle | Supported levels | Error shape on refusal | Our behavior | Evidence |
| --- | --- | --- | --- | --- | --- | --- |
| bigmodel glm-5.3 | GlmEffort | no (1210) | low/high/max (medium is rejected) | 400 code:1210, Chinese message "this model always thinks..." | does not send disabled; medium clamped to low; 400 triggers retry + memory | measured (low/high/max/no-arg/enabled all 200, disabled/medium both 400) + unit tests |
| bigmodel glm-4.x | Glm | thinking.type | -- | (not encountered) | on->enabled / off->disabled | unit test (wire layer) |
| DeepSeek official | DeepSeek | thinking.type | high/max | English unknown field (relay) | normal | unit test |
| OpenAI o series/gpt-5.1+ | OpenAIFlexible | reasoning_effort:none | low/med/high | invalid_request_error | normal | unit test |
| OpenRouter | OpenRouter | reasoning.effort | all levels | English | normal | unit test |
| Qwen DashScope 4+ | QwenHybrid | enable_thinking:false + budget:0 | all levels | English | normal | unit test |
| Gemini 2.5 pro | Gemini | no (budget 0 = 400) | low/med/high | English | can_disable=false | unit test |
| Gemini 3 | GeminiLevel | no OFF | low/high | English | does not send OFF | unit test |
| Claude | Anthropic | budget_tokens | all levels (mapped) | English | normal | unit test |
| Unknown relay + uncatalogued model | OpenAIReasoning (guess) | no (v1.1.6 fail-open) | low/med/high (guess) | any | the guess only records the level and never claims OFF; off -> no control | guessed_dialect_never_claims_a_disable_form |
| one-api style 200+error | -- | -- | -- | HTTP 200 body with error code:1210 | retry once without the thinking field + memory | thinking_rejection_detection_chinese_protocol_layer (mock) |
| FastAPI 422 | -- | -- | -- | detail:[{loc:[body,thinking]...}] | 4xx retry path covered | thinking_rejection_detection_422_and_json_detail |

## Unverified cells (listed honestly)

- The max level of bigmodel glm-5.3: **already measured 200 by the first review round** (that cell is filled in).
- Moonshot K3: the reviewer measured **429 insufficient balance**, cannot decide -> unverified. Doubao, MiniMax, Grok 4: static table + unit tests only, no endpoint measurement.
- The `deepseek-chat` cell: the reviewer's key was actually a deepseek-flash proxy, so its 200 cannot prove deepseek-chat's level behavior -> that row still counts as a unit test.
- fake-compat (self-hosted 8799) end to end: **measured** -- with the thinking field 400 (1210, Chinese) -> automatic retry 200, no error bubble in the UI.
- HTTP 200 with an error in the body: two end-to-end unit tests already exist (1210 retried once and succeeded; an unrelated error is not retried and the original text is surfaced).
