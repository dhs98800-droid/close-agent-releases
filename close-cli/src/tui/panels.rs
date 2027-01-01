//! Overlays the app has and the terminal did not: the session list and the
//! settings sheet. Pure state — `app.rs` owns the keys and the side effects, so
//! every rule here can be tested without a terminal.

use close_gui::db::SessionRow;

/// The session list, ordered exactly like the app's sidebar
/// (`pinned DESC, updated_at DESC` — the ordering comes from `Db::list_sessions`).
pub struct Picker {
    pub rows: Vec<SessionRow>,
    pub sel: usize,
    /// `d` arms the delete; a second `d` performs it. Without this, one stray
    /// keystroke in a list you opened to *read* would destroy a conversation.
    pub confirms_delete: bool,
}

impl Picker {
    pub fn new(rows: Vec<SessionRow>) -> Self {
        Self { rows, sel: 0, confirms_delete: false }
    }

    pub fn move_up(&mut self) {
        if self.sel > 0 {
            self.sel -= 1;
        }
        self.confirms_delete = false;
    }

    pub fn move_down(&mut self) {
        if self.sel + 1 < self.rows.len() {
            self.sel += 1;
        }
        self.confirms_delete = false;
    }

    pub fn selected(&self) -> Option<&SessionRow> {
        self.rows.get(self.sel)
    }
}

/// One row of a generic overlay list.
#[derive(Debug, Clone, PartialEq)]
pub struct ListRow {
    /// What the row stands for (a command id, a session id, a panel name).
    pub id: String,
    /// The short line the user reads.
    pub label: String,
    /// The longer line under it.
    pub detail: String,
}

/// A generic overlay list: walk it with j/k, pick with Enter.
///
/// v5.3.1: the terminal had exactly one list overlay, and it was welded to
/// `SessionRow`. The panel map (`/panels`) and the search results need the
/// same walk-and-pick behaviour, so the list became generic instead of being
/// copied twice.
pub struct ListPicker {
    pub rows: Vec<ListRow>,
    pub sel: usize,
}

impl ListPicker {
    pub fn new(rows: Vec<ListRow>) -> Self {
        Self { rows, sel: 0 }
    }

    pub fn move_up(&mut self) {
        if self.sel > 0 {
            self.sel -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if self.sel + 1 < self.rows.len() {
            self.sel += 1;
        }
    }

    pub fn selected(&self) -> Option<&ListRow> {
        self.rows.get(self.sel)
    }
}

/// What can be changed from the terminal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingKind {
    /// Shown, not editable: the terminal never rewrites `config.toml`.
    ReadOnly,
    /// Cycles through the providers/models the config already defines.
    Model,
    /// Cycles danger → workspace → read-only, applies to this process.
    Sandbox,
    /// Plan (read-only) / Build.
    PlanMode,
    /// Deep-thinking on / off / auto, persisted to the active model profile.
    Reasoning,
    /// Reasoning depth low → medium → high → max, same place.
    Effort,
}

pub struct SettingRow {
    pub key: String,
    pub value: String,
    pub kind: SettingKind,
}

pub struct SettingsPanel {
    pub rows: Vec<SettingRow>,
    pub sel: usize,
}

impl SettingsPanel {
    pub fn new(rows: Vec<SettingRow>) -> Self {
        Self { rows, sel: 0 }
    }

    pub fn move_up(&mut self) {
        if self.sel > 0 {
            self.sel -= 1;
        }
    }

    pub fn move_down(&mut self) {
        if self.sel + 1 < self.rows.len() {
            self.sel += 1;
        }
    }

    pub fn selected(&self) -> Option<&SettingRow> {
        self.rows.get(self.sel)
    }

    /// Rebuild the value column after something changed underneath.
    pub fn set_value(&mut self, key: &str, value: String) {
        if let Some(r) = self.rows.iter_mut().find(|r| r.key == key) {
            r.value = value;
        }
    }
}


/// One row in the TUI automation panel (schedules, goals, team tasks, workflows, webhooks).
#[derive(Debug, Clone)]
pub struct AutomationRow {
    pub kind: String,
    pub id: String,
    pub label: String,
    pub detail: String,
    pub revision: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, title: &str) -> SessionRow {
        SessionRow {
            id: id.to_string(),
            title: title.to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            category: "Other".to_string(),
            pinned: false,
            archived: false,
            kind: "chat".to_string(),
            folder_id: "default".to_string(),
        }
    }

    #[test]
    fn the_picker_stops_at_both_ends() {
        let mut p = Picker::new(vec![s("a", "A"), s("b", "B")]);
        p.move_up();
        assert_eq!(p.sel, 0, "already at the top");
        p.move_down();
        assert_eq!(p.sel, 1);
        p.move_down();
        assert_eq!(p.sel, 1, "already at the bottom");
        assert_eq!(p.selected().map(|r| r.id.as_str()), Some("b"));
    }

    /// The reported hazard this guards: a list opened only to read must not
    /// lose a conversation to one keystroke.
    #[test]
    fn delete_needs_two_presses_and_moving_disarms_it() {
        let mut p = Picker::new(vec![s("a", "A"), s("b", "B")]);
        p.confirms_delete = true;
        p.move_down();
        assert!(!p.confirms_delete, "moving must disarm a pending delete");
    }

    #[test]
    fn an_empty_picker_has_no_selection() {
        let p = Picker::new(Vec::new());
        assert!(p.selected().is_none());
    }

    /// The settings sheet is a list too: walking off either end must stop, not
    /// wrap and not index past the rows.
    #[test]
    fn the_settings_sheet_stops_at_both_ends() {
        let mut sp = SettingsPanel::new(vec![
            SettingRow { key: "model".into(), value: "a".into(), kind: SettingKind::Model },
            SettingRow { key: "sandbox".into(), value: "danger".into(), kind: SettingKind::Sandbox },
        ]);
        sp.move_up();
        assert_eq!(sp.sel, 0, "already at the top");
        sp.move_down();
        sp.move_down();
        assert_eq!(sp.sel, 1, "already at the bottom");
        sp.move_up();
        assert_eq!(sp.selected().map(|r| r.key.as_str()), Some("model"));
    }

    #[test]
    fn settings_navigation_and_value_updates() {
        let mut sp = SettingsPanel::new(vec![
            SettingRow { key: "model".into(), value: "a".into(), kind: SettingKind::Model },
            SettingRow { key: "sandbox".into(), value: "danger".into(), kind: SettingKind::Sandbox },
        ]);
        sp.move_down();
        assert_eq!(sp.selected().map(|r| r.key.as_str()), Some("sandbox"));
        sp.set_value("sandbox", "workspace".into());
        assert_eq!(sp.rows[1].value, "workspace");
    }
}
