# 模型接入

Close Agent 通过三种原生线协议以及本地 OpenAI 兼容服务访问模型，按配置而不是
按模型名选择。

## 协议选择

- `close-core/src/providers/mod.rs` 定义 `ApiWire` 以及唯一的 provider 构建入口。
- `close-core/src/providers/anthropic.rs`：原生 Anthropic Messages 线协议。
- `close-core/src/providers/gemini.rs`：原生 Gemini 线协议。
- `close-core/src/openai_provider/`：OpenAI 兼容 HTTP，支持 SSE、工具调用、
  视觉与重试。
- `close-core/src/thinking/`：`ThinkingWire` 方言矩阵与强度档位，以及按方言
  换算的预算。
- `close-core/src/vendors.rs` 注册内置厂商（域名、方言、窗口、视觉）；
  `vendor_presets.rs` 允许用户添加 `[[vendors]]` 预设，只能收窄、不能遮蔽内置。

## 发现与能力

- `providers/discovery.rs` 在端点支持时查询 `/models`；`endpoint.rs` 与
  `probe.rs` 用 1 token 请求探测能力（`CLOSE_DISABLE_PROBE=1` 可关闭探测）。
- `capability.rs` 实测端点真实接受的能力而不是假设：工具 schema 支持、单条
  消息多工具调用、真实窗口。
- `provider_error.rs` 把三类失败映射为三种不同的下一步，不增加隐藏重试。

## 密钥与网络

API Key 由 `secrets.rs` 存入操作系统钥匙串，不写进 `config.toml`，并在 GUI
响应中掩码。出站请求遵守 `net.rs` 中的出站策略（见 `docs/security.md`）。

## 新增线协议

在 `close-core/src/providers/` 下新增文件，在 `providers/mod.rs` 注册；若方言
需要新的强度映射，同时更新 `thinking.rs`。不要把无关协议塞进
`openai_provider.rs`。`close-core/tests/vendor_wire.rs` 与 GUI 侧的
`v310_keynames.rs` 保持厂商表与展示名称一致。
