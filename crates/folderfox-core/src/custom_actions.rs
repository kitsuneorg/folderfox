//! User-defined Custom Actions with typed arguments and zero shell interpolation
//! (`FEN-031.6`).
//!
//! Commands are executed via `Command::new(&program).args(&resolved_args)`,
//! never passed through `cmd /C` or `sh -c`, preventing filename injection.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionScope {
    Any,
    FilesOnly,
    DirsOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArgTemplate {
    Literal(String),
    SelectedPath,
    SelectedName,
    ParentDir,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAction {
    pub id: String,
    pub label: String,
    pub program: String,
    pub args: Vec<ArgTemplate>,
    pub scope: ActionScope,
    #[serde(default = "default_true")]
    pub confirm_before_run: bool,
    /// Optional submenu name used to group actions in the context menu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submenu: Option<String>,
}

fn default_true() -> bool {
    true
}

impl CustomAction {
    /// Checks whether this action applies to a selection of `(path, is_dir)`.
    pub fn applies_to(&self, is_dir: bool) -> bool {
        match self.scope {
            ActionScope::Any => true,
            ActionScope::FilesOnly => !is_dir,
            ActionScope::DirsOnly => is_dir,
        }
    }

    /// Resolves typed argv elements safely without shell quoting/interpolation.
    pub fn resolve_argv(&self, selected: &Path) -> Result<(String, Vec<String>), String> {
        let prog = self.program.trim();
        if prog.is_empty() || prog.contains('\0') {
            return Err("invalid program path".into());
        }
        let mut argv = Vec::with_capacity(self.args.len());
        for a in &self.args {
            match a {
                ArgTemplate::Literal(s) => {
                    if s.contains('\0') {
                        return Err("literal argument contains NUL".into());
                    }
                    argv.push(s.clone());
                }
                ArgTemplate::SelectedPath => argv.push(selected.to_string_lossy().into_owned()),
                ArgTemplate::SelectedName => {
                    let name = selected
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    argv.push(name);
                }
                ArgTemplate::ParentDir => {
                    let parent = selected
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    argv.push(parent);
                }
            }
        }
        Ok((prog.to_string(), argv))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_typed_argv_without_shell_interpolation() {
        let act = CustomAction {
            id: "open-code".into(),
            label: "Open in Editor".into(),
            program: "code".into(),
            args: vec![ArgTemplate::Literal("--reuse-window".into()), ArgTemplate::SelectedPath],
            scope: ActionScope::FilesOnly,
            confirm_before_run: false,
            submenu: None,
        };
        assert!(act.applies_to(false));
        assert!(!act.applies_to(true));
        let evil = Path::new(r"C:\tmp\a & calc.exe");
        let (prog, argv) = act.resolve_argv(evil).unwrap();
        assert_eq!(prog, "code");
        assert_eq!(argv, vec!["--reuse-window", r"C:\tmp\a & calc.exe"]);
    }

    #[test]
    fn submenu_serde_is_backwards_compatible() {
        let legacy = r#"{"id":"a","label":"Open","program":"code","args":["SelectedPath"],"scope":"Any"}"#;
        let parsed: CustomAction = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.submenu, None);
        assert!(parsed.confirm_before_run);

        let json_without = serde_json::to_value(&parsed).unwrap();
        assert!(json_without.get("submenu").is_none());

        let with_submenu = CustomAction {
            submenu: Some("Git".into()),
            ..parsed
        };
        let encoded = serde_json::to_string(&with_submenu).unwrap();
        let roundtrip: CustomAction = serde_json::from_str(&encoded).unwrap();
        assert_eq!(roundtrip.submenu.as_deref(), Some("Git"));
    }
}
