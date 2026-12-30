use crate::config::{AgentState, CliAdapter};
use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceOption {
    pub label: String,
    pub selected: bool,
    /// Key sequence to trigger this option in the target tmux pane.
    pub action: ChoiceAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceAction {
    /// Navigate down `down_steps` times from the currently highlighted item (or top) and press Enter.
    SelectIndex { delta_from_selected: i32 },
    /// Send a literal key (e.g. "y", "n") + Enter.
    SendText(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceCard {
    pub question: String,
    pub options: Vec<ChoiceOption>,
}

#[derive(Debug, Clone)]
pub struct PaneAnalysis {
    pub state: AgentState,
    pub choice_card: Option<ChoiceCard>,
    pub limit_notice: Option<String>,
    pub context_pct: Option<u8>,
    pub token_usage: Option<String>,
    pub last_message: String,
}

pub fn analyze_pane(adapter: &CliAdapter, screen: &str) -> PaneAnalysis {
    let region = extract_active_region(adapter, screen);

    let mut state = adapter.default_status;
    for rule in &adapter.rules {
        if rule.regex.is_match(region) {
            state = rule.state;
            break;
        }
    }

    let limit_notice = adapter
        .limit_line
        .as_ref()
        .and_then(|re| re.find(screen))
        .map(|m| {
            // grab the full line containing the match
            screen
                .lines()
                .find(|l| l.contains(m.as_str()))
                .unwrap_or(m.as_str())
                .trim()
                .to_string()
        });

    let mut context_pct = None;
    let mut token_usage = None;
    if let Some(re) = adapter.context_usage.as_ref() {
        if let Some(caps) = re.captures_iter(screen).last() {
            context_pct = caps.get(1).and_then(|m| m.as_str().parse::<u8>().ok());
            token_usage = caps.get(2).map(|m| m.as_str().trim().to_string()).filter(|s| !s.is_empty());
        }
    }

    let choice_card = if state == AgentState::Waiting {
        extract_choice_card(adapter, screen)
    } else {
        None
    };

    let last_message = extract_last_message(adapter, screen);

    PaneAnalysis {
        state,
        choice_card,
        limit_notice,
        context_pct,
        token_usage,
        last_message,
    }
}

fn extract_active_region<'a>(adapter: &CliAdapter, screen: &'a str) -> &'a str {
    if let Some(cutoff) = &adapter.activity_cutoff {
        if let Some(last) = cutoff.find_iter(screen).last() {
            let after = &screen[last.end()..];
            // Include the cutoff line itself if rules inspect the prompt or below
            let line_start = screen[..last.start()].rfind('\n').map(|i| i + 1).unwrap_or(0);
            if !after.trim().is_empty() {
                return &screen[line_start..];
            }
        }
    }
    screen
}

fn extract_choice_card(adapter: &CliAdapter, screen: &str) -> Option<ChoiceCard> {
    let lines: Vec<&str> = screen.lines().collect();

    // 1. Detect arrow-navigated menu (e.g., Kimi's `❯ Trust and continue` / `Exit`)
    let menu_item_re = Regex::new(r"^\s*(❯|›|>|●|○)\s+(.+?)\s*$").ok()?;
    let mut menu_items: Vec<(usize, bool, String)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("│ >")
            || trimmed.starts_with("╭")
            || trimmed.starts_with("╰")
        {
            continue;
        }
        if let Some(caps) = menu_item_re.captures(line) {
            let marker = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let label = caps.get(2).map(|m| m.as_str()).unwrap_or("").trim().to_string();
            // Skip prompt-like bare `>` or `❯`
            if !label.is_empty() && !label.starts_with("─") {
                let selected = marker == "❯" || marker == "›" || marker == "●";
                menu_items.push((idx, selected, label));
            }
        }
    }

    // If we found an active selected item and nearby plain option lines (like `Exit` right below `❯ Trust and continue`)
    if let Some(first_idx) = menu_items.first().map(|(idx, _, _)| *idx) {
        let mut options = Vec::new();
        let selected_pos_in_menu: usize = 0;

        // Scan contiguous block around first_idx for all options (selected + unselected plain lines)
        let start = first_idx;
        let mut end = first_idx;
        for (i, line) in lines.iter().enumerate().skip(first_idx) {
            let t = line.trim();
            if t.is_empty() || t.starts_with('─') || t.starts_with('╰') {
                break;
            }
            end = i;
        }

        let mut selected_idx: i32 = 0;
        for (offset, line) in lines[start..=end].iter().enumerate() {
            if let Some(caps) = menu_item_re.captures(line) {
                let marker = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let label = caps.get(2).map(|m| m.as_str()).unwrap_or("").trim().to_string();
                let is_sel = marker == "❯" || marker == "›" || marker == "●";
                if is_sel {
                    selected_idx = offset as i32;
                }
                options.push((is_sel, label));
            } else {
                let label = line.trim().to_string();
                if !label.is_empty() {
                    options.push((false, label));
                }
            }
        }

        if options.len() >= 2 {
            let question = find_question_above(adapter, &lines, first_idx);
            let _ = selected_pos_in_menu;
            let choice_options = options
                .into_iter()
                .enumerate()
                .map(|(i, (sel, label))| ChoiceOption {
                    label,
                    selected: sel,
                    action: ChoiceAction::SelectIndex {
                        delta_from_selected: i as i32 - selected_idx,
                    },
                })
                .collect();
            return Some(ChoiceCard {
                question,
                options: choice_options,
            });
        }
    }

    // 2. Fallback: [y/N] or [Y/n] prompt
    let yn_re = Regex::new(r"\[(?:y/N|Y/n|y/n)\]").ok()?;
    for (idx, line) in lines.iter().enumerate().rev() {
        if yn_re.is_match(line) {
            return Some(ChoiceCard {
                question: line.trim().to_string(),
                options: vec![
                    ChoiceOption {
                        label: "Yes (y)".to_string(),
                        selected: false,
                        action: ChoiceAction::SendText("y".to_string()),
                    },
                    ChoiceOption {
                        label: "No (n)".to_string(),
                        selected: false,
                        action: ChoiceAction::SendText("n".to_string()),
                    },
                ],
            });
        }
        let _ = idx;
    }

    None
}

fn find_question_above(adapter: &CliAdapter, lines: &[&str], menu_start: usize) -> String {
    if let Some(q_re) = &adapter.dialog_question {
        let block = lines[..menu_start].join("\n");
        if let Some(last) = q_re.captures_iter(&block).last() {
            if let Some(m) = last.get(1) {
                let s = m.as_str().trim();
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    for line in lines[..menu_start].iter().rev() {
        let t = line.trim();
        if !t.is_empty()
            && !t.starts_with('─')
            && !t.contains("navigate · Enter select")
            && !t.starts_with('╭')
        {
            return t.to_string();
        }
    }
    "Action required".to_string()
}

fn extract_last_message(adapter: &CliAdapter, screen: &str) -> String {
    for line in screen.lines().rev() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(chrome) = &adapter.chrome_line {
            if chrome.is_match(line) {
                continue;
            }
        }
        if t.starts_with('─') || t.starts_with('╭') || t.starts_with('╰') {
            continue;
        }
        return t.chars().take(120).collect();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CliRegistry;

    #[test]
    fn detects_kimi_trust_choice_card() {
        let reg = CliRegistry::load_default().unwrap();
        let kimi = reg.get("kimi").unwrap();
        let frame = r#"
 ──────────────────────────────────────────────────────────────────────
  Trust this project?
  ↑↓ navigate · Enter select · Esc exit

  /home/deno/Projects/agent-manager-01

   ❯ Trust and continue
     Exit
 ──────────────────────────────────────────────────────────────────────
"#;
        let analysis = analyze_pane(kimi, frame);
        assert_eq!(analysis.state, AgentState::Waiting);
        let card = analysis.choice_card.expect("expected choice card");
        assert_eq!(card.question, "Trust this project?");
        assert_eq!(card.options.len(), 2);
        assert_eq!(card.options[0].label, "Trust and continue");
        assert!(card.options[0].selected);
        assert_eq!(card.options[1].label, "Exit");
        assert!(!card.options[1].selected);
    }

    #[test]
    fn detects_kimi_idle_and_context_pct() {
        let reg = CliRegistry::load_default().unwrap();
        let kimi = reg.get("kimi").unwrap();
        let frame = r#"
 ╭────────────────────────────────────────────────────────────────────╮
 │ >                                                                  │
 ╰────────────────────────────────────────────────────────────────────╯
 Kimi K3.2 Flash · Kimi Code (China)  ~/Projects/agent-manager-01
                                                 context: 4% (30.8k/1M)
"#;
        let analysis = analyze_pane(kimi, frame);
        assert_eq!(analysis.state, AgentState::Idle);
        assert_eq!(analysis.context_pct, Some(4));
        assert_eq!(analysis.token_usage.as_deref(), Some("30.8k/1M"));
    }
}
