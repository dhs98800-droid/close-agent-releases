# RELEASE FORMAT — 冻结契约（改这个文件等于改协议）

本文件随**源码包**一起分发，是所有维护者发布新版本时的唯一格式依据。
任何实现、脚本、文档与本文件冲突，**以本文件为准**。

## 仓库与地址

- 仓库：`dhs98800-droid/close-agent-releases`（public，只放 Release，不放源码）
- 客户端唯一清单地址（不调用 API、不消耗配额、不需要 token）：
  ```text
  https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json
  ```
- 同一地址写在 `docs/release-format.toml` 的 `[repo]`、`close-core/src/update` 的
  `DEFAULT_UPDATE_REPO` / `DEFAULT_MANIFEST_URL` 与 `release.yml` 的 `--repo`；四处必须一致
  （`scripts/check-release-config.py` 会检查）。
- Telegram 只做存档，**更新器不得引用 Telegram**。

## Tag

- 格式：`v<MAJOR>.<MINOR>.<PATCH>`，例如 `v1.3.5`；不带 build metadata。
- `latest` 按**发布时间**算，不按版本号。补发旧版时必须标 **Pre-release**。

## 资产命名（固定，不允许别名）

两张表，两个用途。**可以手动安装的产物不一定是更新单元**——更新器只吃
`kind` 在 `close-core/src/update/manifest.rs KINDS` 里的三种（`app-bundle-zip` /
`portable-zip` / `appimage`），`scripts/release-manifest.py` 对 `.dmg` /
`.exe` / `.deb` 是**故意跳过**的。

手动安装包（bundler 真的会产出的，见 `build/targets.toml` 的 `bundle_output`）：

| 平台键 | 文件名 |
|---|---|
| `macos-aarch64` | `Close-Agent-<version>-macos-aarch64.dmg` |
| `macos-x86_64` | `Close-Agent-<version>-macos-x86_64.dmg` |
| `windows-x86_64` | `Close-Agent-<version>-windows-x64-setup.exe` |
| `linux-x86_64` | `Close-Agent-<version>-linux-x86_64.AppImage` |

自动更新单元：

| 平台键 | 文件名 | kind | 现在谁产出 |
|---|---|---|---|
| `macos-aarch64` | `Close-Agent-<version>-macos-aarch64.zip`（根目录包住 `Close Agent.app`） | `app-bundle-zip` | `scripts/build-macos-dmg.sh` → `scripts/package-macos-app-zip.sh`（`build.sh --with-dmg` 与 DMG 一起产出） |
| `macos-x86_64` | `Close-Agent-<version>-macos-x86_64.zip` | `app-bundle-zip` | 同上（x86_64 构建时） |
| `windows-x86_64` | `Close-Agent-<version>-windows-x64.zip`（便携目录） | `portable-zip` | **尚无**：`build.ps1` 只产出 NSIS `.exe`（手动安装包），没有 portable 目录打包步骤 |
| `linux-x86_64` | `Close-Agent-<version>-linux-x86_64.AppImage` | `appimage` | `scripts/build-linux-packages.sh` 校验 AppImage；linux 目标在 `build/targets.toml` 中 `verified = false`，当前不发布 |

v4.4.0 更正：macOS 现在由 DMG 流程同时产出 app-bundle ZIP（与 DMG 并列，不打包 DMG）；
`.dmg` 仍是手动安装包，`scripts/release-manifest.py` 仍故意跳过 `.dmg` / `.exe` / `.deb`。
Windows 只有手动安装的 NSIS `.exe`，因此没有 Windows 自动更新单元。

另有固定资产：`latest.json`。**必须**与安装包在同一个 release 里。

## latest.json 结构

```json
{
  "version": "1.3.5",
  "published_at": "2026-12-09T12:00:00Z",
  "notes_url": "https://github.com/dhs98800-droid/close-agent-releases/releases/tag/v1.3.5",
  "platforms": {
    "linux-x86_64": {
      "url": "https://github.com/dhs98800-droid/close-agent-releases/releases/download/v1.3.5/Close-Agent-1.3.5-linux-x86_64.AppImage",
      "sha256": "64位小写十六进制",
      "size": 66000000,
      "kind": "appimage"
    }
  }
}
```

硬性规则：

1. `version` 必须与 tag 去掉 `v` 后完全一致；
2. `sha256` 必须与同 release 的文件逐字节一致（发布脚本现算，不抄旧值）；
3. `url` 必须是该 release 的绝对 https 地址，不能指向 `latest` 重定向；
4. `size` 是字节数；
5. `kind` 只能是上表「自动更新单元」里的取值（`dmg` / `exe` / `deb` 不是 kind）；
6. 客户端只认 `platforms` 里存在的键；缺平台就是“该平台不支持自动更新”，不是回退到别的包。

## 发布顺序（不许颠倒）

1. 构建产物（macOS 用 `bash build.sh --target macos-aarch64 --with-dmg`，同时得到 DMG 与 `Close-Agent-X.Y.Z-macos-aarch64.zip`），跑 `python3 scripts/release-manifest.py --dist dist --version X.Y.Z --repo dhs98800-droid/close-agent-releases` 生成 `latest.json`；
2. 创建 release + tag；
3. 上传四个平台包；
4. **最后**上传 `latest.json`；
5. 用下面三条命令自证：
   ```bash
   curl -sSL -o /dev/null -w '%{http_code}\n' https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json
   curl -sSL .../latest.json | python3 -c 'import json,sys;d=json.load(sys.stdin);print(d["version"],len(d["platforms"]))'
   # 对每个平台：下载 url，sha256 必须等于 manifest 里的值
   ```
6. 旧版本 release 标 Pre-release 或删除（存档在 Telegram）。

## 禁止

- 禁止手动改名上传（客户端按表匹配，别名一律不认）；
- 禁止把源码打进这个仓库；
- 禁止在文件里写死 token；
- 禁止编辑已发布 release 的资产后不更新 `latest.json`（哈希会对不上，客户端会拒绝且不回滚）。
