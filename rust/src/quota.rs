use crate::config::CliRegistry;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ProviderQuota {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub plan: String,
    /// 0..=100 percentage of context or quota used
    pub used_pct: u8,
    /// Remaining subscription percentage (0..=100), if known or configured
    pub sub_remaining_pct: Option<u8>,
    /// Reset time / countdown string (e.g. "22:00", "2h 15m", or "--")
    pub reset_time: String,
    pub active_sessions: usize,
    pub status_note: String,
    pub limited: bool,
}

#[derive(Debug, Deserialize, Default)]
struct QuotaConfigFile {
    #[serde(default)]
    providers: HashMap<String, ProviderQuotaEntry>,
}

#[derive(Debug, Deserialize, Default)]
struct ProviderQuotaEntry {
    #[serde(default)]
    plan: String,
    #[serde(default)]
    used_pct: Option<u8>,
    #[serde(default)]
    remaining_pct: Option<u8>,
    #[serde(default)]
    reset_time: String,
    #[serde(default)]
    note: String,
}

pub struct SessionUsageSample {
    pub tool: String,
    pub context_pct: Option<u8>,
    pub token_usage: Option<String>,
    pub limit_hit: bool,
}

/// Paseo-style subscription & usage tracker replacing local CPU/RAM gauges.
pub fn collect_provider_quotas(
    registry: &CliRegistry,
    samples: &[SessionUsageSample],
) -> Vec<ProviderQuota> {
    let user_cfg = load_quota_config();
    let mut out = Vec::new();

    for adapter in registry.list() {
        let matching: Vec<&SessionUsageSample> =
            samples.iter().filter(|s| s.tool == adapter.id).collect();
        // Only show providers that currently exist in Sessions
        if matching.is_empty() {
            continue;
        }

        let active_sessions = matching.len();
        let max_ctx = matching
            .iter()
            .filter_map(|s| s.context_pct)
            .max()
            .unwrap_or(0);
        let latest_tokens = matching
            .iter()
            .rev()
            .find_map(|s| s.token_usage.as_deref());
        let limited = matching.iter().any(|s| s.limit_hit);

        let override_entry = user_cfg.providers.get(&adapter.id);
        let plan = override_entry
            .map(|e| e.plan.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| detect_provider_plan(&adapter.id));

        let used_pct = if limited {
            100
        } else if let Some(pct) = override_entry.and_then(|e| e.used_pct) {
            pct.min(100)
        } else {
            max_ctx.min(100)
        };

        let sub_remaining_pct = if limited {
            Some(0)
        } else if let Some(rem) = override_entry.and_then(|e| e.remaining_pct) {
            Some(rem.min(100))
        } else {
            override_entry.and_then(|e| e.used_pct).map(|u| 100u8.saturating_sub(u.min(100)))
        };

        let reset_time = override_entry
            .map(|e| e.reset_time.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "--".to_string());

        let status_note = if limited {
            "rate limited".to_string()
        } else if let Some(note) = override_entry.map(|e| e.note.as_str()).filter(|n| !n.is_empty()) {
            note.to_string()
        } else if let Some(tok) = latest_tokens {
            format!("{active_sessions}s · {tok}")
        } else {
            format!("{active_sessions}s · ctx {max_ctx}%")
        };

        out.push(ProviderQuota {
            id: adapter.id.clone(),
            label: adapter.label.clone(),
            icon: adapter.icon.clone(),
            plan,
            used_pct,
            sub_remaining_pct,
            reset_time,
            active_sessions,
            status_note,
            limited,
        });
    }

    // Active / higher-usage providers appear at the top
    out.sort_by(|a, b| {
        b.active_sessions
            .cmp(&a.active_sessions)
            .then(b.used_pct.cmp(&a.used_pct))
    });

    out
}

fn load_quota_config() -> QuotaConfigFile {
    let Some(dir) = crate::config::config_dir() else {
        return QuotaConfigFile::default();
    };
    let path: PathBuf = dir.join("quota.toml");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return QuotaConfigFile::default();
    };
    toml::from_str(&raw).unwrap_or_default()
}

fn detect_provider_plan(tool: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match tool {
        "kimi" => {
            let cfg = PathBuf::from(&home).join(".kimi-code").join("config.toml");
            if cfg.is_file() {
                "Kimi Code".to_string()
            } else {
                "local".to_string()
            }
        }
        "antigravity" => "Antigravity".to_string(),
        "mcode" => "MiniMax".to_string(),
        "qwen" => "Qwen".to_string(),
        "claude" => "Claude".to_string(),
        "codex" => "Codex".to_string(),
        _ => "CLI".to_string(),
    }
}
