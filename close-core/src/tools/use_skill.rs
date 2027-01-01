//! use_skill — load a third-party SKILL.md pack by name.
//!
//! The system prompt carries only the index (one line per pack). This tool
//! returns the body, which is what "progressive disclosure" means in practice:
//! the agent pays for the procedure only when it decides to follow it.

use std::cell::RefCell;
use std::path::PathBuf;

use crate::skill_pack::SkillIndex;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

thread_local! {
    static TOOL_CWD: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Set the workspace for the duration of ONE tool call. The process-global
/// sandbox workspace is shared by every session, so with two conversations open
/// the prompt index (built from the agent's cwd) and this lookup could disagree.
pub struct ToolCwdGuard {
    old: Option<PathBuf>,
}

impl ToolCwdGuard {
    pub fn install(cwd: PathBuf) -> Self {
        let old = TOOL_CWD.with(|slot| slot.replace(Some(cwd)));
        Self { old }
    }
}

impl Drop for ToolCwdGuard {
    fn drop(&mut self) {
        TOOL_CWD.with(|slot| {
            *slot.borrow_mut() = self.old.take();
        });
    }
}

/// This run's workspace, falling back to the sandbox policy when no guard is
/// installed (unit tests, direct tool calls).
pub fn current_workspace() -> PathBuf {
    TOOL_CWD
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| crate::sandbox::Policy::current().workspace().to_path_buf())
}

pub struct UseSkillTool;

impl Tool for UseSkillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "use_skill".into(),
            description: "Read the full instructions of an installed skill pack. The AVAILABLE SKILLS catalog lists each pack with the situations it covers and its trigger words; use_skill returns the full instructions and supporting files of the pack you pick, or lists the installed packs when the name is omitted."
                .into(),
            parameters: crate::tool::object_schema(
                Vec::<&str>::new(),
                serde_json::json!({
                    "name": {
                        "type": "string",
                        "description": "Exact skill name from the AVAILABLE SKILLS catalog, e.g. code-review or office. Omit to list all installed skills."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let ws = current_workspace();
        let idx = SkillIndex::load(&ws);
        let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        if name.is_empty() {
            if idx.is_empty() {
                return Ok(format!(
                    "use_skill: no skill packs installed.\n\
                     Install one by creating {}/<name>/SKILL.md (or <workspace>/.close/skills/<name>/SKILL.md).",
                    crate::paths::config_root().join("skills").display()
                ));
            }
            return Ok(installed_list(&idx));
        }
        match idx.load_body(name) {
            Some(body) => Ok(body),
            None => {
                let mut out = format!(
                    "use_skill: no skill named {name:?}. The name must match one of the installed skills below exactly.\n"
                );
                if idx.is_empty() {
                    out.push_str("No skill packs are installed at all.\n");
                } else {
                    out.push_str(&installed_list(&idx));
                }
                Ok(out)
            }
        }
    }
}

/// List installed skills with one-line purpose, when_to_use and model-safe
/// (ASCII) trigger words. Used for the "list" and "unknown name" answers so a
/// parameter mistake always shows the valid names and how they are matched.
pub fn installed_list(idx: &SkillIndex) -> String {
    let mut out = format!("use_skill: {} skill(s) installed\n", idx.len());
    for p in idx.packs() {
        out.push_str(&format!("- {}: {}\n", p.name, p.description));
        if !p.when_to_use.trim().is_empty() {
            out.push_str(&format!("    use when: {}\n", p.when_to_use.trim()));
        }
        let trig = crate::skill_pack::ascii_triggers(&p.triggers);
        if !trig.is_empty() {
            out.push_str(&format!("    triggers: {}\n", trig.join(", ")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_has_an_optional_name() {
        let s = UseSkillTool.spec();
        assert_eq!(s.name, "use_skill");
        assert!(s.parameters.get("required").is_none() || s.parameters["required"].as_array().map(|a| a.is_empty()).unwrap_or(true));
    }

    #[test]
    fn listing_never_errors() {
        let out = UseSkillTool.run(serde_json::json!({})).unwrap();
        assert!(out.contains("use_skill"));
    }

    #[test]
    fn description_points_at_the_catalog_without_ordering_the_model() {
        let s = UseSkillTool.spec();
        assert!(s.description.contains("AVAILABLE SKILLS"));
        // B-07 (5.3.0): the tool description names the catalog as a resource and
        // drops the "BEFORE planning or acting" / "never guess its steps" orders.
        let lower = s.description.to_lowercase();
        assert!(!lower.contains("before planning or acting"), "{}", s.description);
        assert!(!lower.contains("never guess"), "{}", s.description);
        assert!(!lower.contains("first action"), "{}", s.description);
        assert!(s.description.is_ascii(), "description must be pure ASCII: {}", s.description);
        let first = crate::tool_docs::first_sentence(&s.description);
        assert!(first.chars().count() <= 96, "first sentence over index budget: {first}");
        assert!(first.ends_with('.'), "first sentence must be complete: {first}");
        let param = serde_json::to_string(&s.parameters).unwrap();
        assert!(param.contains("Omit to list"));
    }

    #[test]
    fn unknown_and_missing_names_show_the_installed_list_with_triggers() {
        let ws = std::env::temp_dir().join(format!(
            "close_use_skill_tool_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let d = ws.join(".close").join("skills").join("friendly");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            "---\nname: friendly\ndescription: Say hello.\nwhen_to_use: greeting\ntriggers: hello, \u{4f60}\u{597d}\n---\n\n# Body\nSay hi.\n",
        )
        .unwrap();
        let _guard = ToolCwdGuard::install(ws.clone());
        let old_home = std::env::var_os("CLOSE_CODE_HOME");
        std::env::set_var("CLOSE_CODE_HOME", &ws);
        let bad = UseSkillTool.run(serde_json::json!({"name": "missing-pack"})).unwrap();
        assert!(bad.contains("no skill named"), "{bad}");
        assert!(bad.contains("friendly"), "unknown name must list available packs: {bad}");
        assert!(bad.contains("Say hello."), "{bad}");
        assert!(bad.contains("triggers: hello"), "{bad}");
        assert!(
            !bad.chars().any(|c| (0x4E00..=0x9FFF).contains(&(c as u32))),
            "model-visible error must stay English: {bad}"
        );
        let listed = UseSkillTool.run(serde_json::json!({})).unwrap();
        assert!(listed.contains("friendly"));
        assert!(listed.contains("use when: greeting"));
        match old_home {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        std::fs::remove_dir_all(&ws).ok();
    }
}
