# wire 兼容性矩阵（v3.0 R10-C1）

三家 wire × 六个契约点。每一格要么写着覆盖它的测试名，要么写着「未支持」和原因——
没有第三种写法。测试都在 `close-core` 的单元测试模块里，因为解析函数是私有的，
fixture 必须贴着解析点（`cargo test -p close-core --lib`）。

日期：2026-12-12。基线：`8fab108` + R10 改动 + R11 改动。

## 1 矩阵

图例：✅ 有 fixture 测试 / ⚠️ 部分（写清缺哪一段）/ ❌ 未支持（写原因）。

| 契约点 | OpenAI 兼容（`src/openai_provider.rs`） | Anthropic（`src/providers/anthropic.rs`） | Gemini（`src/providers/gemini.rs`） |
|---|---|---|---|
| 流式 `tool_calls` 拼接 | ✅ `sse_stream_accumulates_tool_call_pieces`、`sse_flushes_all_parallel_tool_calls_in_one_chunk`、`sse_live_stream_end_emits_tool_calls`、`sse_drops_empty_named_tool_call` | ✅ `sse_events_produce_text_tool_usage_and_stop`、`preparing_announces_tool_use_then_growing_input_bytes` | ✅ `sse_parses_text_function_call_usage_and_stop`、`preparing_precedes_the_complete_function_call` |
| 思考 / reasoning 字段 | ✅ `sse_stream_parses_text_and_preserves_reasoning`、`sse_stream_accepts_alternate_reasoning_field_names`、`wire_request_deepseek_reasoning_enables_thinking`、`reasoning_capable_name_registry` | ✅ `assistant_thinking_blocks_are_replayed_before_text_and_tools`、`redacted_thinking_round_trips_as_an_opaque_block`、`stream_joins_thinking_deltas_with_their_signature`、`thinking_is_requested_only_when_the_budget_fits` | ✅ `a_thought_part_is_reasoning_not_answer_text`、`a_tool_calls_thought_signature_is_replayed` |
| usage 记账 | ✅ `sse_final_chunk_captures_usage`、`every_cache_counter_spelling_is_understood` | ✅ `usage_parses_prompt_cache_counters`、`stream_usage_carries_prompt_cache_counters` | ✅ `sse_parses_text_function_call_usage_and_stop`（`usageMetadata` 的 prompt / candidates 两段） |
| 多模态 content parts | ✅ `vision_attaches_multimodal_to_last_user_message`、`every_attached_image_reaches_the_wire_in_order`、`no_vision_keeps_plain_string_content` | ✅ `body_maps_tools_vision_and_tool_results` | ✅ `vision_reaches_the_wire_as_inline_data_on_the_last_user_turn` |
| 错误码映射 | ✅ `vendor_error_table_explains_real_causes`、`vendor_hint_wins_over_generic_status_text`、`an_http_200_error_body_is_reported_with_its_own_message` | ✅ `http_errors_name_the_real_cause` | ✅ `http_errors_name_the_real_cause`、`a_stream_error_event_is_an_error_not_a_truncated_stop` |
| 空响应与截断 | ✅ `a_non_streaming_length_finish_reason_is_truncation`、`a_length_finish_reason_is_truncation_not_a_normal_stop`、`a_body_with_no_choices_and_no_error_is_an_empty_response`（R11 起断言错误串） | ✅ `a_max_tokens_stop_reaches_the_one_shot_response_as_truncation`、`a_max_tokens_stop_reaches_the_stream_as_truncation`、`an_empty_content_array_parses_as_an_empty_answer` | ✅ `a_max_tokens_finish_reason_reaches_the_one_shot_response_as_truncation`（含 `SAFETY` → `ContentFilter`）、`an_empty_candidates_array_is_an_error_not_an_empty_answer`、`a_stream_error_event_is_an_error_not_a_truncated_stop` |

统计：18 格**全部 ✅**、**0 格 ⚠️**、**0 格 ❌**。R10 留下的三格 ⚠️（同一行）
已在 R11 补上，见 §2。

## 2 R10 的三格 ⚠️ 是怎么补上的（R11）

### 2.1 非流式截断：现在三家都有

R10 的缺口：`ChatResponse`（`src/provider.rs`）只有 `content / tool_calls / usage`，没有停止原因，
所以一次被 `max_tokens` 截断的非流式回答和正常回答一模一样（OpenAI `WireChoice` 连
`finish_reason` 都不反序列化，Anthropic / Gemini 拿到后丢弃）。

R11 的补法：

* `ChatResponse.stop_reason: Option<StopReason>`。`StopReason` 补了 `ContentFilter`，
  `Other` 改为携带供应商自己的写法（`Other(String)`），所以未知停止原因能被写进日志而不是被抹平；
* 三家非流式解析都落地：OpenAI `finish_reason`（含 `length` / `max_tokens` / `token_limit` 同义写法，
  走供应商别名表）、Anthropic `stop_reason=max_tokens`、Gemini `finishReason=MAX_TOKENS`；
* `chat_stream` 的默认实现把 `stop_reason` 折成 `finish_reason` 放进最后一个 chunk，
  所以「只实现 `chat()` 的供应商」第一次也能被当作截断处理，两条路径用同一套词表；
* 回合终态认它：`turn_outcome::truncation_downgrades` 把「被截断的 Done」降为 `NeedsInput`，
  并在界面与历史里写固定一行 `回答被长度截断，要不要继续`。`agent.rs` 的
  `may_settle_on_evidence` 与 `[DONE]` 两条定格路径都在截断判断之后，被截断的回答不会定格成 Done。

### 2.2 Gemini 空响应：现在是 `Err`

`parse_generate` 对 `{"candidates":[]}` 过去返回 `Ok` 和空 content，把一个上游故障伪装成
「模型说了空话」。现在与 OpenAI 兼容走同一个 `providers::empty_response_error()`：
串里写明是 `Empty chat response (空响应)`，并明确「不是超时，也不是鉴权失败」。

安全策略挡掉的候选（`SAFETY` 等）不再是空响应也不是正常 stop：它落成 `StopReason::ContentFilter`，
所以「被拒绝」和「空响应」在终态上是两个不同的事实。

### 2.3 仍然没覆盖的

* Anthropic 的空 `content` 数组仍是合法的空答案（协议允许，例如纯拒绝），不走 `Err`；
* 多候选（`candidates[1..]`）仍未读取，三家都只用第一个候选 / 第一个 choice。

## 3 R10 补上的 fixture（11 条）

| 测试 | 补的是哪一格 |
|---|---|
| `openai_provider::tests::an_http_200_error_body_is_reported_with_its_own_message` | OpenAI / 错误码映射（HTTP 200 带 error body） |
| `openai_provider::tests::a_length_finish_reason_is_truncation_not_a_normal_stop` | OpenAI / 截断（`length` 及其同义词） |
| `openai_provider::tests::every_cache_counter_spelling_is_understood` | OpenAI / usage（三种缓存字段写法） |
| `openai_provider::tests::a_body_with_no_choices_and_no_error_is_an_empty_response` | OpenAI / 空响应 |
| `providers::anthropic::tests::a_max_tokens_stop_reaches_the_stream_as_truncation` | Anthropic / 截断 |
| `providers::anthropic::tests::an_empty_content_array_parses_as_an_empty_answer` | Anthropic / 空响应 |
| `providers::gemini::tests::http_errors_name_the_real_cause` | Gemini / 错误码映射 |
| `providers::gemini::tests::a_stream_error_event_is_an_error_not_a_truncated_stop` | Gemini / 空响应与截断（流内 error 事件） |
| `providers::gemini::tests::vision_reaches_the_wire_as_inline_data_on_the_last_user_turn` | Gemini / 多模态 |
| `providers::gemini::tests::a_thought_part_is_reasoning_not_answer_text` | Gemini / 思考字段 |
| `providers::gemini::tests::a_tool_calls_thought_signature_is_replayed` | Gemini / 思考字段（签名回放） |

## 3.1 R11 补上的 fixture（5 条 + 1 条环级）

| 测试 | 补的是哪一格 |
|---|---|
| `openai_provider::tests::a_non_streaming_length_finish_reason_is_truncation` | OpenAI / 非流式截断（三种写法 → `Length`，且降为 `NeedsInput`） |
| `openai_provider::tests::a_body_with_no_choices_and_no_error_is_an_empty_response` | OpenAI / 空响应（现在断言错误串本身就写着 empty / 空响应） |
| `providers::anthropic::tests::a_max_tokens_stop_reaches_the_one_shot_response_as_truncation` | Anthropic / 非流式截断 |
| `providers::gemini::tests::a_max_tokens_finish_reason_reaches_the_one_shot_response_as_truncation` | Gemini / 非流式截断 + `SAFETY` → `ContentFilter` |
| `providers::gemini::tests::an_empty_candidates_array_is_an_error_not_an_empty_answer` | Gemini / 空响应（`Err`，串含空响应且说明不是超时/鉴权） |
| `r11_truncation::a_truncated_turn_is_never_done_and_says_so` | 环级：被截断的回合终态不是 done，且固定一行出现在回答里 |

## 4 怎么跑

    cargo test -p close-core --lib                       # 全部 fixture（含本矩阵的 11 条）
    cargo test -p close-core --lib openai_provider        # 只跑 OpenAI 兼容
    cargo test -p close-core --lib providers::anthropic   # 只跑 Anthropic
    cargo test -p close-core --lib providers::gemini      # 只跑 Gemini
