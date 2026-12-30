use anyhow::{Context, Result};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Working,
    Waiting,
    Idle,
    Errored,
    Dead,
}

impl AgentState {
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentState::Working => "working",
            AgentState::Waiting => "waiting",
            AgentState::Idle => "idle",
            AgentState::Errored => "errored",
            AgentState::Dead => "dead",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "working" => AgentState::Working,
            "waiting" => AgentState::Waiting,
            "errored" => AgentState::Errored,
            "dead" => AgentState::Dead,
            _ => AgentState::Idle,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawRule {
    pub state: String,
    pub pattern: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct InstallInfo {
    #[serde(default)]
    pub unix: String,
    #[serde(default)]
    pub windows: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawCliDefinition {
    pub label: String,
    pub command: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub fits_height: bool,
    #[serde(default)]
    pub session_id_flag: String,
    #[serde(default)]
    pub resume_by_id_command: String,
    #[serde(default)]
    pub fork_command: String,
    #[serde(default)]
    pub resume_picker_command: String,
    #[serde(default)]
    pub revive_command: String,
    #[serde(default)]
    pub catalog_command: String,
    #[serde(default)]
    pub model_args: String,
    #[serde(default)]
    pub effort_args: String,
    #[serde(default = "default_idle")]
    pub default_status: String,
    #[serde(default)]
    pub activity_cutoff: String,
    #[serde(default)]
    pub turn_end: String,
    #[serde(default)]
    pub chrome_line: String,
    #[serde(default)]
    pub trailing_note: String,
    #[serde(default)]
    pub user_echo: String,
    #[serde(default)]
    pub dialog_question: String,
    #[serde(default)]
    pub chrome_block: String,
    #[serde(default)]
    pub limit_line: String,
    #[serde(default)]
    pub context_usage: String,
    #[serde(default)]
    pub rules: Vec<RawRule>,
    #[serde(default)]
    pub install: InstallInfo,
}

fn default_idle() -> String {
    "idle".to_string()
}

#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub state: AgentState,
    pub regex: Regex,
}

#[derive(Debug, Clone)]
pub struct CliAdapter {
    pub id: String,
    pub label: String,
    pub command: String,
    pub icon: String,
    pub installed: bool,
    pub default_status: AgentState,
    pub activity_cutoff: Option<Regex>,
    pub turn_end: Option<Regex>,
    pub chrome_line: Option<Regex>,
    pub dialog_question: Option<Regex>,
    pub limit_line: Option<Regex>,
    pub context_usage: Option<Regex>,
    pub rules: Vec<CompiledRule>,
    pub revive_command: String,
    pub install_unix: String,
}

impl CliAdapter {
    pub fn from_toml(id: &str, raw_toml: &str) -> Result<Self> {
        let raw: RawCliDefinition =
            toml::from_str(raw_toml).with_context(|| format!("parsing cli.toml for {id}"))?;
        let compile_opt = |pat: &str| -> Result<Option<Regex>> {
            if pat.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(Regex::new(pat).with_context(|| format!("regex {pat}"))?))
            }
        };

        let mut rules = Vec::with_capacity(raw.rules.len());
        for r in &raw.rules {
            rules.push(CompiledRule {
                state: AgentState::from_str(&r.state),
                regex: Regex::new(&r.pattern)
                    .with_context(|| format!("compiling rule regex for {id}: {}", r.pattern))?,
            });
        }

        let bin = raw.command.split_whitespace().next().unwrap_or(&raw.command);
        let installed = is_binary_available(bin);

        Ok(Self {
            id: id.to_string(),
            label: raw.label,
            command: raw.command,
            icon: if raw.icon.is_empty() {
                "●".to_string()
            } else {
                raw.icon
            },
            installed,
            default_status: AgentState::from_str(&raw.default_status),
            activity_cutoff: compile_opt(&raw.activity_cutoff)?,
            turn_end: compile_opt(&raw.turn_end)?,
            chrome_line: compile_opt(&raw.chrome_line)?,
            dialog_question: compile_opt(&raw.dialog_question)?,
            limit_line: compile_opt(&raw.limit_line)?,
            context_usage: compile_opt(&raw.context_usage)?,
            rules,
            revive_command: raw.revive_command,
            install_unix: raw.install.unix,
        })
    }
}

pub fn is_binary_available(bin: &str) -> bool {
    if bin.is_empty() {
        return false;
    }
    Command::new("which")
        .arg(bin)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub struct CliRegistry {
    pub order: Vec<String>,
    pub adapters: HashMap<String, CliAdapter>,
}

impl CliRegistry {
    pub fn load_default() -> Result<Self> {
        let builtins: Vec<(&str, &str)> = vec![
            ("kimi", include_str!("../clis/kimi/cli.toml")),
            ("antigravity", include_str!("../../clis/antigravity/cli.toml")),
            ("mcode", include_str!("../clis/mcode/cli.toml")),
            ("qwen", include_str!("../clis/qwen/cli.toml")),
            ("claude", include_str!("../../clis/claude/cli.toml")),
            ("codex", include_str!("../../clis/codex/cli.toml")),
            ("opencode", include_str!("../../clis/opencode/cli.toml")),
            ("gemini", include_str!("../../clis/gemini/cli.toml")),
            ("grok", include_str!("../../clis/grok/cli.toml")),
        ];

        let mut order = Vec::new();
        let mut adapters = HashMap::new();

        for (id, raw) in builtins {
            let adapter = CliAdapter::from_toml(id, raw)?;
            order.push(id.to_string());
            adapters.insert(id.to_string(), adapter);
        }

        // Allow user overrides or extra CLIs in config dir
        if let Some(dir) = config_dir().map(|d| d.join("clis")) {
            if dir.is_dir() {
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let path = entry.path().join("cli.toml");
                        if path.is_file() {
                            if let Some(id) = entry.file_name().to_str() {
                                if let Ok(content) = std::fs::read_to_string(&path) {
                                    if let Ok(adapter) = CliAdapter::from_toml(id, &content) {
                                        if !adapters.contains_key(id) {
                                            order.push(id.to_string());
                                        }
                                        adapters.insert(id.to_string(), adapter);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(Self { order, adapters })
    }

    pub fn get(&self, id: &str) -> Option<&CliAdapter> {
        self.adapters.get(id)
    }

    pub fn list(&self) -> Vec<&CliAdapter> {
        self.order
            .iter()
            .filter_map(|id| self.adapters.get(id))
            .collect()
    }
}

pub fn config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("AGENT_MANAGER_CONFIG_DIR") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("agent-manager-rs"));
        }
    }
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config").join("agent-manager-rs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_builtin_chinese_and_upstream_clis() {
        let reg = CliRegistry::load_default().expect("load default registry");
        assert!(reg.get("kimi").is_some());
        assert!(reg.get("antigravity").is_some());
        assert!(reg.get("mcode").is_some());
        assert!(reg.get("qwen").is_some());
        assert!(reg.get("claude").is_some());
        assert_eq!(reg.get("kimi").unwrap().label, "Kimi Code");
        assert_eq!(reg.get("antigravity").unwrap().command, "agy");
        assert_eq!(reg.get("mcode").unwrap().label, "MiniMax Code");
        assert_eq!(reg.get("qwen").unwrap().label, "Qwen Code");
    }
}
