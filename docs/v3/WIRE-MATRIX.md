# wire compatibility matrix (v3.0 R10-C1)

Three vendors' wire x six contract points. Every cell either names the test that covers it, or says "unsupported" and why --
there is no third way of writing it. The tests are all in the unit test modules of `close-core`, because the parsing functions are private,
and a fixture must sit next to the parsing point (`cargo test -p close-core --lib`).

Date: 2026-12-12. Baseline: `8fab108` + R10 changes + R11 changes.

## 1 Matrix

Legend: [OK] has a fixture test / [PARTIAL] partial (states which part is missing) / [NO] unsupported (states why).

| Contract point | OpenAI-compatible (`src/openai_provider.rs`) | Anthropic (`src/providers/anthropic.rs`) | Gemini (`src/providers/gemini.rs`) |
|---|---|---|---|
| Streaming `tool_calls` assembly | [OK] `sse_stream_accumulates_tool_call_pieces`, `sse_flushes_all_parallel_tool_calls_in_one_chunk`, `sse_live_stream_end_emits_tool_calls`, `sse_drops_empty_named_tool_call` | [OK] `sse_events_produce_text_tool_usage_and_stop`, `preparing_announces_tool_use_then_growing_input_bytes` | [OK] `sse_parses_text_function_call_usage_and_stop`, `preparing_precedes_the_complete_function_call` |
| Thinking / reasoning field | [OK] `sse_stream_parses_text_and_preserves_reasoning`, `sse_stream_accepts_alternate_reasoning_field_names`, `wire_request_deepseek_reasoning_enables_thinking`, `reasoning_capable_name_registry` | [OK] `assistant_thinking_blocks_are_replayed_before_text_and_tools`, `redacted_thinking_round_trips_as_an_opaque_block`, `stream_joins_thinking_deltas_with_their_signature`, `thinking_is_requested_only_when_the_budget_fits` | [OK] `a_thought_part_is_reasoning_not_answer_text`, `a_tool_calls_thought_signature_is_replayed` |
| usage accounting | [OK] `sse_final_chunk_captures_usage`, `every_cache_counter_spelling_is_understood` | [OK] `usage_parses_prompt_cache_counters`, `stream_usage_carries_prompt_cache_counters` | [OK] `sse_parses_text_function_call_usage_and_stop` (both the prompt / candidates sections of `usageMetadata`) |
| Multimodal content parts | [OK] `vision_attaches_multimodal_to_last_user_message`, `every_attached_image_reaches_the_wire_in_order`, `no_vision_keeps_plain_string_content` | [OK] `body_maps_tools_vision_and_tool_results` | [OK] `vision_reaches_the_wire_as_inline_data_on_the_last_user_turn` |
| Error code mapping | [OK] `vendor_error_table_explains_real_causes`, `vendor_hint_wins_over_generic_status_text`, `an_http_200_error_body_is_reported_with_its_own_message` | [OK] `http_errors_name_the_real_cause` | [OK] `http_errors_name_the_real_cause`, `a_stream_error_event_is_an_error_not_a_truncated_stop` |
| Empty response and truncation | [OK] `a_non_streaming_length_finish_reason_is_truncation`, `a_length_finish_reason_is_truncation_not_a_normal_stop`, `a_body_with_no_choices_and_no_error_is_an_empty_response` (asserts the error string since R11) | [OK] `a_max_tokens_stop_reaches_the_one_shot_response_as_truncation`, `a_max_tokens_stop_reaches_the_stream_as_truncation`, `an_empty_content_array_parses_as_an_empty_answer` | [OK] `a_max_tokens_finish_reason_reaches_the_one_shot_response_as_truncation` (including `SAFETY` -> `ContentFilter`), `an_empty_candidates_array_is_an_error_not_an_empty_answer`, `a_stream_error_event_is_an_error_not_a_truncated_stop` |

Statistics: 18 cells **all [OK]**, **0 cells [PARTIAL]**, **0 cells [NO]**. The three [PARTIAL] cells left by R10 (all on the same row)
were filled in R11; see section 2.

## 2 How R10's three [PARTIAL] cells were filled (R11)

### 2.1 Non-streaming truncation: now all three have it

R10's gap: `ChatResponse` (`src/provider.rs`) only had `content / tool_calls / usage`, with no stop reason,
so a non-streaming answer cut off by `max_tokens` looked identical to a normal answer (OpenAI's `WireChoice` did not even
deserialize `finish_reason`; Anthropic / Gemini got it and discarded it).

R11's fix:

* `ChatResponse.stop_reason: Option<StopReason>`. `StopReason` gained `ContentFilter`,
  and `Other` now carries the vendor's own wording (`Other(String)`), so an unknown stop reason can be written to the log instead of being flattened;
* All three non-streaming parsers landed: OpenAI `finish_reason` (including the `length` / `max_tokens` / `token_limit` synonyms,
  via the vendor alias table), Anthropic `stop_reason=max_tokens`, Gemini `finishReason=MAX_TOKENS`;
* The default implementation of `chat_stream` folds `stop_reason` into `finish_reason` of the last chunk,
  so a "provider that only implements `chat()`" is also treated as truncated for the first time, and both paths use the same vocabulary;
* The turn terminal state honors it: `turn_outcome::truncation_downgrades` downgrades "a truncated Done" to `NeedsInput`,
  and writes the fixed line `the answer was truncated by length; continue?` in the interface and in history. Both freeze paths in `agent.rs` --
  `may_settle_on_evidence` and `[DONE]` -- come after the truncation check, so a truncated answer never freezes as Done.

### 2.2 Gemini empty response: now it is `Err`

`parse_generate` used to return `Ok` with empty content for `{"candidates":[]}`, disguising an upstream failure as
"the model said nothing". Now it goes through the same `providers::empty_response_error()` as OpenAI-compatible:
the string states `Empty chat response (empty response)`, and states explicitly "not a timeout, and not an auth failure".

Candidates blocked by a safety policy (`SAFETY` etc.) are no longer an empty response nor a normal stop: they land as `StopReason::ContentFilter`,
so "refused" and "empty response" are two different facts in the terminal state.

### 2.3 Still not covered

* Anthropic's empty `content` array is still a legal empty answer (the protocol allows it, e.g. a pure refusal) and does not go through `Err`;
* Multiple candidates (`candidates[1..]`) are still not read; all three use only the first candidate / first choice.

## 3 Fixtures added in R10 (11)

| Test | Which cell it fills |
|---|---|
| `openai_provider::tests::an_http_200_error_body_is_reported_with_its_own_message` | OpenAI / error code mapping (HTTP 200 with an error body) |
| `openai_provider::tests::a_length_finish_reason_is_truncation_not_a_normal_stop` | OpenAI / truncation (`length` and its synonyms) |
| `openai_provider::tests::every_cache_counter_spelling_is_understood` | OpenAI / usage (three cache field spellings) |
| `openai_provider::tests::a_body_with_no_choices_and_no_error_is_an_empty_response` | OpenAI / empty response |
| `providers::anthropic::tests::a_max_tokens_stop_reaches_the_stream_as_truncation` | Anthropic / truncation |
| `providers::anthropic::tests::an_empty_content_array_parses_as_an_empty_answer` | Anthropic / empty response |
| `providers::gemini::tests::http_errors_name_the_real_cause` | Gemini / error code mapping |
| `providers::gemini::tests::a_stream_error_event_is_an_error_not_a_truncated_stop` | Gemini / empty response and truncation (in-stream error event) |
| `providers::gemini::tests::vision_reaches_the_wire_as_inline_data_on_the_last_user_turn` | Gemini / multimodal |
| `providers::gemini::tests::a_thought_part_is_reasoning_not_answer_text` | Gemini / reasoning field |
| `providers::gemini::tests::a_tool_calls_thought_signature_is_replayed` | Gemini / reasoning field (signature replay) |

## 3.1 Fixtures added in R11 (5 + 1 ring-level)

| Test | Which cell it fills |
|---|---|
| `openai_provider::tests::a_non_streaming_length_finish_reason_is_truncation` | OpenAI / non-streaming truncation (three spellings -> `Length`, and downgraded to `NeedsInput`) |
| `openai_provider::tests::a_body_with_no_choices_and_no_error_is_an_empty_response` | OpenAI / empty response (now asserts the error string itself says empty response) |
| `providers::anthropic::tests::a_max_tokens_stop_reaches_the_one_shot_response_as_truncation` | Anthropic / non-streaming truncation |
| `providers::gemini::tests::a_max_tokens_finish_reason_reaches_the_one_shot_response_as_truncation` | Gemini / non-streaming truncation + `SAFETY` -> `ContentFilter` |
| `providers::gemini::tests::an_empty_candidates_array_is_an_error_not_an_empty_answer` | Gemini / empty response (`Err`; the string says empty response and states it is not a timeout/auth failure) |
| `r11_truncation::a_truncated_turn_is_never_done_and_says_so` | Ring level: a truncated turn's terminal state is not done, and the fixed line appears in the answer |

## 4 How to run

    cargo test -p close-core --lib                       # all fixtures (including this matrix's 11)
    cargo test -p close-core --lib openai_provider        # OpenAI-compatible only
    cargo test -p close-core --lib providers::anthropic   # Anthropic only
    cargo test -p close-core --lib providers::gemini      # Gemini only
