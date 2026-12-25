# WASM 插件与签名

插件是通过 wasmtime 加载的 WebAssembly 模块，受能力位约束，并用 ed25519 签名
做认证。

## ABI 与宿主

- `close-abi/src/lib.rs` 定义 ABI v1：导出入口、导入的主机函数名与
  `ABI_VERSION`。它是显式的小型契约，不是 Cap'n Proto。
- `close-plugins/src/host.rs` 构建 wasmtime store，并只链接模块能力集允许的
  主机函数。
- `close-plugins/src/tool.rs` 把插件函数暴露为工具；
  `close-plugins/src/bridges.rs` 把插件调用接到运行时其余部分。
- `close-plugins/src/manager.rs` 把已安装插件存放在数据目录下，管理启用、禁用
  与删除。

## 签名

`close-plugins/src/sign.rs` 在加载或更新插件前校验模块摘要上的 ed25519 签名。
`close plugin keygen` 与 `close plugin sign` 是对应的 CLI 入口。发布更新清单
使用同样的密钥格式，让用户只需要理解一种签名模型。

## 运行时装配

`close-runtime/src/runtime.rs` 与 `bootstrap.rs` 把 `close-microkernel` 与插件
管理器组合起来。`close-runtime` 是装配点，不拥有工具策略或 UI 关注点。

## 测试

- `close-plugins` 的单元测试覆盖清单解析、能力检查、签名与拒绝被篡改的模块。
- `examples/hello_plugin` 是工作区成员，作为最小 WASM 插件构建并用作测试夹具。
