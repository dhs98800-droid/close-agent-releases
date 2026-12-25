# 技能、Hooks 与自进化

Close 通过技能包、用户 hooks 与编译型动态工具在运行时扩展自己。这些机制都不会
绕过记账、工具面或审批策略。

## 技能包

- `close-core/src/skill_pack.rs` 从已安装插件的根目录、`~/.close-code/skills/`
  与 `<workspace>/.close/skills/` 加载第三方 `SKILL.md` 包（工作区层覆盖更早的
  层）。`docs/SKILLS.md` 是契约；`close skill` 列出并安装技能包。

## Hooks

- `close-core/src/hooks.rs` 运行用户脚本，可以观察或否决 agent 的一步；
  `hooks_runtime.rs` 决定 hook 何时触发以及顺序。
- Hook 的结论通过与工具相同的失败通道呈现，因此否决对模型与 transcript 都是可见
  的。

## 自进化

- `compiler.rs` 管理 rustc 编译并解析诊断；`dynamic_tool.rs` 把产出的 cdylib
  加载为活工具；`skill.rs` 用 blake3 键缓存带版本的产物。
- 从 `~/.close-code/tools/` 加载原生 cdylib 的路径不得退化（不变量 I3）；
  `CLOSE_CODE_HOME` 可在测试中移动配置根目录。
- `verify.rs` 是编辑后的语法闸门，`repair.rs` 是 `fix` 使用的有界修复循环。

## 测试

`close-core/tests/tools_integration.rs`、`self_evolve` 集成夹具以及
`close-cli/tests/` 中的 evolve 测试覆盖 编译 → 缓存 → 加载 路径。
`close skill` 与 `close evolve` 验证 CLI 接线。
