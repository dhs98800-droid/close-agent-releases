# 自动更新：接线、发布、验证（v3.0.6）

> 这份文档回答三件事：**装了之后它会怎么做**、**你需要提供什么**、**填完怎么验证**。
> 版本 3.0.6 起自动更新默认开启，且更新包**必须验签**——没有公钥，什么都不会安装。

## 1. 装好之后的行为

| 时机 | 行为 |
|---|---|
| 启动后 10 秒 | 向更新源查一次（失败只在日志里，不弹窗；离线是正常状态） |
| 之后每 `check_hours` 小时 | 再查一次，默认 6 小时，可配 1–168 |
| 发现新版本 | 顶栏出现「可更新 x.y.z」chip，点开有平台、大小、sha 前缀、更新说明 |
| 后台 | 策略允许时预先下载并解压到安装目录同卷的 staging（重启始终要你点） |
| 点「下载并重启」 | 交给脱离主进程的 helper：等旧进程退出 → 备份 `*.backup-<旧版本>` → 换上新目录 → 启动新版本 |
| 新版本 30 秒内没写健康标记 | helper 自动回滚到备份、启动旧版本，写 `failed-<版本>` |
| 同一版本失败 2 次 | 该版本被拉黑，不再自动安装（手动入口仍在）；回滚后 6 小时内不重试 |

更新**只替换应用目录**（macOS 的 `Close Agent.app`、Windows 的 portable 目录、Linux 的 AppImage）。
配置与密钥（`~/.close-code`）、会话库/账本/`runtime.json`（数据根）永不触碰。

## 2. 你必须提供的两样东西

| # | 是什么 | 放在哪 | 格式 / 示例 |
|---|---|---|---|
| 1 | 更新包的分发地址 | `[update] url` 或 `[update] repo` | `https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json` 或 GitHub `dhs98800-droid/close-agent-releases` |
| 2 | 签名**公钥**（私钥在你自己机器上） | `<config>/update/trusted-keys.txt`，或 `[update]` 之外的环境变量 | 64 个十六进制字符的 ed25519 公钥 |

三个等效的填法（存的是同一个值）：

```bash
# 更新源（权威仓库：dhs98800-droid/close-agent-releases）
close settings set update-source dhs98800-droid/close-agent-releases   # GitHub releases
close settings set update-source https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json
# 公钥
close plugin keygen                                # 只做一次：生成 ~/.close-code/plugins/keys/id_ed25519{,.pub}
close settings set update-pubkey <64-hex>
```

GUI：设置 → 通用 → 「自动更新 / 检查间隔 / 更新源 / 签名公钥」。
HTTP：`POST /api/settings {"update_enabled":true,"update_check_hours":6,"update_source":"…","update_pubkey":"…"}`。

> 公钥是公开信息，但面板与 `settings show` 只回显前 12 个字符和数量——回填整把钥匙没有必要。
> 私钥永远不要提交进仓库，也不要在任何 ticke/聊天里贴出来。

## 3. 发布一个可被自动安装的版本（照做即可）

```bash
# 3.1 构建产物
#     macOS: bash build.sh --target macos-aarch64 --with-dmg
#            同时产出 .dmg 与 updater 用的 Close-Agent-<ver>-macos-aarch64.zip
#            （根目录里有 Close Agent.app；由 scripts/package-macos-app-zip.sh 生成）
#     Windows: 只有 NSIS 安装包 .exe（手动安装；暂无 portable-zip 自动更新单元）
#     Linux: build-linux-packages.sh 可校验 AppImage，但 linux 目标当前 verified=false

# 3.2 生成 latest.json（sha256 与 size 由脚本从文件算，不手填；.dmg/.exe 自动跳过）
python3 scripts/release-manifest.py --dist dist --version 4.4.0 --repo dhs98800-droid/close-agent-releases

# 3.3 签名（覆盖 blake3(canonical 文档)，写回 signature 字段）
close update sign dist/latest.json
#   signed dist/latest.json
#     signature : 3f9c…（128 hex）
#     public key: a1b2…（64 hex）
#     trust it  : close settings set update-pubkey a1b2…

# 3.4 上传：latest.json 与各平台包放到同一个静态目录/Release 资产里
#     客户端只需要 latest.json 的地址，包地址写在清单里
```

清单形状（`release-manifest.py` 生成）：

```json
{ "version": "3.0.6", "published_at": "2026-12-13T00:00:00Z",
  "notes_url": "https://…/notes",
  "platforms": {
    "macos-aarch64": { "url": "https://…/Close-Agent-3.0.6-macos-aarch64.zip",
                       "sha256": "<64 hex>", "size": 12345678, "kind": "app-bundle-zip" },
    "windows-x86_64": { "…": "kind: portable-zip" },
    "linux-x86_64":   { "…": "kind: appimage" } },
  "signature": "<128 hex>" }
```

## 4. 验证（每一步都有可判定的输出）

```bash
# 4.1 这一版认哪个平台键
close update check --json | jq -r .platform        # macos-aarch64 / windows-x86_64 / linux-x86_64

# 4.2 更新源与公钥都配好了吗
close settings show | grep -E "auto-update|update-check-hours|update-source|update-pubkey"

# 4.3 真的能拿到新版本（这就是「填完一条命令验证」）
close update check --json
#   { "ok": true, "current": "3.0.5", "state": "available", "version": "3.0.6", … }
```

失败时你应该看到的是**可读的原因**，而不是静默：

| 现象 | `state` / 输出 | 说明 |
|---|---|---|
| 没配更新源 | `not-configured` | `[update]` 的 url / repo 还是空的 |
| 源可用但没公钥 | 退出码非 0，含 `no trusted update key is configured` | 执行第 2 节的 `update-pubkey` |
| 清单没签名 | 退出码非 0，含 `the release manifest is not signed` | 忘了 `close update sign` |
| 签名对不上 | 退出码非 0，含 `signature does not match` | 签名之后又改过清单，或公钥不是这把 |
| 包被换过 | 退出码非 0，含 `sha256 mismatch` | 上传的包与清单里的 sha256 不一致 |

应用内验证同一个结论：顶栏出现「可更新 3.0.6」chip；点开能看到该平台一行的 sha 前缀与大小。

## 5. 关掉自动更新（默认开，但不是不可关）

```bash
close settings set auto-update off        # 存进 config.toml，重启后仍生效
close settings set update-check-hours 24  # 或者只是降低频率
```

同一份值也可以通过 设置 → 通用 → 自动更新，或 `POST /api/settings {"update_enabled":false}` 写。
关掉之后应用不再发起任何检查，已有的 chip 会立即消失。

**不能关的**：验签。3.0.6 删除了 `require_signature` 开关与「允许未签名」的代码路径；
一个能跳过验签的自动更新，等于把安装权限交给链路上的任何人。

## 6. 本机没有验证的部分（不要当成已验证）

- 权威发布仓库已统一为 `dhs98800-droid/close-agent-releases`（`release-format.toml`、
  `release.yml`、`DEFAULT_UPDATE_REPO` / `DEFAULT_MANIFEST_URL`、CLI/设置提示同一口径）；
  但本分支只用 loopback HTTP + 真实 ed25519 密钥跑通「签名 → 清单 → 检查 → 篡改被拒」，
  **没有**对已上线 GitHub Release 跑过「下载 → 换目录 → 新版本启动」的真机全链路。
- macOS DMG 流程现在同时产出 `Close-Agent-<ver>-macos-<arch>.zip`（app-bundle-zip），
  但安装包是 ad-hoc 签名、未公证；Tauri 的 updater 插件没有引入（仓库既有机制是整目录交换 +
  回滚，且不依赖 Apple 代码签名，换用 Tauri updater 会要求 Developer ID 与公证，属于另一个决定）。
- Windows 只产出 NSIS 手动安装包，没有 portable-zip 自动更新资产；Linux 目标
  `verified = false`，当前不发布；两者只有 helper 脚本层的测试，没有真机更新记录。
