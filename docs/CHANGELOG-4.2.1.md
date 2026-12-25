# Close Agent 4.2.1

4.2.1 修复凭据槽位串扰与旧 key 回流：用户在设置里换了新的模型 API Key 后，请求仍携带旧槽位 key（返回 401）的问题不再复现。本版不引入任何云端能力、账号登录、云厂商适配或第三方产品适配；源码树保持平台中立。

## 1. 问题与根因

用户 2026-12-23 09:36 在 Close 中把 `deepseek-flash` 的 key 换新后，09:36:50 与 09:37:06 的请求仍返回 `401 ... api key: ****7IdY is invalid`。只读核对（未打印任何明文）确认：

- 运行中的 GUI 通过 `GET /api/profiles` 返回的脱敏值显示：`profile:deepseek-flash` 与 `[model]`（`keyring:model`）都仍是旧 key（`sk-****7IdY`）。
- 日志时间线：09:36:49 保存 profile 时已把新 key 封入钥匙串槽位；同秒 09:36:50 的切换校验立即调用 `load_for_write` 解析引用，但进程级密钥缓存 `KEY_CACHE` 仍保留开机预热时读到的旧 key——`secrets::put` 写入新值后从未刷新缓存。于是校验发出的 `Authorization` 是旧 key，收到 401 后回滚并保存配置；回滚路径里 `cfg.profiles` / `[model]` 带着缓存解析出的旧明文，`seal_key_refs` 又把旧 key 重新写回两个槽位，形成“换了新 key 仍 401、且旧 key 永久覆盖新 key”的闭环。

同轮审计并修复的同类代码缺陷：

- `api_settings_post` 用 `resolve_model()` 取到的 `[model].api_key` 覆盖活动 profile 的 key：一次普通设置保存即可把旧 `keyring:model` 值写回用户刚修好的 profile。
- `api_profiles_post` 镜像 `[model]` 时只同步 `api_key` 不同步 `api_key_ref`，且空 key 保存会按 endpoint 回退继承 `[model].api_key`（`model_fallback_key`）/其他 profile 的 key。
- 配置加载时 `from_toml_str` 会把 `[model]` 明文旧 key 复制进“有自己的 `api_key_ref` 但尚未解析”的活动 profile。
- CLI `models add/use/edit/remove` 与 `settings set api-key` 存在同源问题（空 key 回退 `[model]`、切换不同步 `api_key_ref`、删除不清引用、设置 key 在 `[model]` 与 profile 端点不一致时不更新活动 profile）。
- GUI 钥匙串「重新填写 / 暂存明文 / 搬回钥匙串」只改单个槽位，不会同步活动 profile 与其 `[model]` 镜像。

## 2. 修复内容

- **写入即刷新缓存**（`close-core/src/secrets.rs`）：`put` 成功后更新 `KEY_CACHE` 中对应引用；`delete_bounded` 成功后淘汰缓存。保存新 key 后的首次读取/切换校验/下一次请求拿到的是新值。
- **凭据单一来源镜像**（`close-core/src/config/keys.rs`）：新增 `ModelConfig::mirror_profile`；profile 带 `api_key_ref` 时 `[model]` 指向同一引用（不再维护独立且易漂移的 `keyring:model`），明文 key 场景则同步明文。`capability::plan_switch`、GUI 设置/模型接口、CLI models 全部改走该镜像。
- **加载保护**（`close-core/src/config/loading.rs`）：已有 `api_key_ref` 的 profile 不再被 `[model]` 明文旧 key 填充。
- **GUI 保存路径**（`close-gui/src/server/settings.rs`、`folders.rs`）：
  - `resolve_model` 以活动 profile 为权威（含端点、模型、wire、能力开关、key 与引用）；
  - `POST /api/settings` 仅在请求显式带非空 key 时更新活动 profile 的 key 并清旧引用，保存后 `[model]` 重新镜像活动 profile；
  - `POST /api/profiles` 编辑已有 profile 且 key 留空/掩码时只保留该 profile 自己的槽位与引用，绝不回退 `[model]` 或其他 profile；显式新 key 清引用并覆盖；镜像 `[model]` 时 key 与 `api_key_ref` 一起同步；
  - `POST /api/model` 激活模型时同步镜像；
  - 钥匙串 `put/plaintext/reseal` 对活动模型做配对同步（选中 legacy `model` 行时落到活动 profile 槽位并镜像回来）。
- **CLI 路径**（`close-cli/src/cli/commands_ops.rs`、`parity.rs`）：`models add` 空 key 不再继承 `[model]` key；`models edit/add/use` 镜像 key 与引用；`models remove` 清理 `api_key_ref`；`settings set api-key` 直接更新活动 profile 并镜像 `[model]`。

## 3. 回归测试

- `close-core`：`secrets::p0_v311_tests::put_refreshes_the_cached_key_and_delete_evicts_it`（写入刷新缓存、删除淘汰缓存）。
- `close-gui/tests/v421_key_slot_crosstalk.rs`（3 项，隔离 `CLOSE_CODE_HOME` + memory keyring + 本地录制端点）：
  - 改 profile 新 key 后立即切换校验，断言 `Authorization` 是新 key、不再出现旧 key，且 `[model]` 指向 `keyring:profile:deepseek-flash`；
  - 普通设置保存不把旧 `[model]` key 写回活动 profile；
  - 空 key 编辑保留 profile 自身引用，不继承 `[model]` 旧 key。
- `close-cli/tests/v421_key_slot_crosstalk.rs`（3 项，真实二进制 + 隔离 `CLOSE_CODE_HOME` + file keyring + 本地 mock 端点）：
  - `settings set api-key` 更新活动 profile，`close ask` 实际发出的 `Authorization` 为新 key；
  - `models use` 把 profile 引用镜像进 `[model]`，解析到新 key；
  - `models add` 空 key 不继承旧 `[model]` key，且激活时清掉过期引用。
- 反向探针：以上新测试移植回 4.2.0 基线（56ffcac）独立 `CARGO_TARGET_DIR` 运行均为红色；验证记录随交付日志归档。

## 4. 版本与元数据

- 全域版本 4.2.1：根与成员 `Cargo.toml`、`Cargo.lock`、`CORE_VERSION`、`close-app/tauri.conf.json`、`build/runtime-manifest.toml`、`build/runtime-lock/*.json`、SDK 清单、`COMMIT.txt`、`AGENT_ATLAS.md`、`AI_HANDOFF.md`、`docs/ARCHITECTURE.md`、`README.md`、`docs/README.md`、`docs/v3/INSTALL.md`、`gen_handoff.py`，并重生成全部 `HANDOFF.md`。
- `v110_prompt_pack` 快照仅因提示词头部版本串 4.2.0 → 4.2.1 移动，按既有规则重录三组哈希，未放宽断言或预算。

## 5. 验证

- 全量 `cargo test --workspace --no-fail-fast`（独立 `CARGO_TARGET_DIR`、隔离 `CLOSE_CODE_HOME`/`CLOSE_CODE_DATA_DIR`、`CLOSE_CODE_KEYRING=memory`、`--test-threads=1`）：见交付日志。
- 门禁：platform-audit、doc-claims、map-check、local-only-audit、i18n-docs-check、workflow-audit、generate-runtime-lock --verify、brand-check、check-pin、scripts/tests 全部 0 不符；自研源码单文件 ≤10000 行；clean HEAD 打出的源码包通过 `verify-source-package.py`。
- 安装：`/Applications/Close Agent.app` 版本/codesign/`close --version`/build-info 核对；安装前后 `~/.close-code/config.toml` sha256 不变。
