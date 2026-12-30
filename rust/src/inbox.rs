use crate::config::AgentState;
use crate::status::{ChoiceCard, PaneAnalysis};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InboxKind {
    ChoiceCard = 0,
    RateLimit = 1,
    ErrorAlert = 2,
    TaskDone = 3,
}

impl InboxKind {
    pub fn badge(&self) -> &'static str {
        match self {
            InboxKind::ChoiceCard => "CHOICE",
            InboxKind::RateLimit => "LIMIT",
            InboxKind::ErrorAlert => "ERROR",
            InboxKind::TaskDone => "DONE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct InboxItem {
    pub fingerprint: String,
    pub session_id: String,
    pub session_name: String,
    pub tool: String,
    pub icon: String,
    pub kind: InboxKind,
    pub title: String,
    pub body: String,
    pub choice_card: Option<ChoiceCard>,
    pub created_at: DateTime<Utc>,
}

/// Collects and maintains Mira-style Inbox cards across all active agent sessions.
#[derive(Default)]
pub struct InboxCollector {
    prev_states: HashMap<String, AgentState>,
    pub items: Vec<InboxItem>,
}

impl InboxCollector {
    pub fn update_session(
        &mut self,
        session_id: &str,
        session_name: &str,
        tool: &str,
        icon: &str,
        analysis: &PaneAnalysis,
        is_dismissed: impl Fn(&str) -> bool,
    ) {
        let prev = self.prev_states.insert(session_id.to_string(), analysis.state);

        // Remove stale live ChoiceCard / Error / Limit items for this session if state changed away
        self.items.retain(|it| {
            if it.session_id != session_id {
                return true;
            }
            match it.kind {
                InboxKind::ChoiceCard => analysis.state == AgentState::Waiting,
                InboxKind::ErrorAlert => analysis.state == AgentState::Errored,
                InboxKind::RateLimit => analysis.limit_notice.is_some(),
                InboxKind::TaskDone => true,
            }
        });

        // 1. Choice Card (highest priority, at most one active card per session)
        if analysis.state == AgentState::Waiting {
            self.items
                .retain(|it| !(it.session_id == session_id && it.kind == InboxKind::ChoiceCard));
            let (title, body) = if let Some(card) = &analysis.choice_card {
                let opts: Vec<String> = card
                    .options
                    .iter()
                    .enumerate()
                    .map(|(i, o)| format!("{}. {}", i + 1, o.label))
                    .collect();
                (card.question.clone(), opts.join("   "))
            } else {
                (
                    "Waiting for your input".to_string(),
                    analysis.last_message.clone(),
                )
            };
            let fp = format!("choice:{session_id}:{title}");
            if !is_dismissed(&fp) {
                self.upsert_item(InboxItem {
                    fingerprint: fp,
                    session_id: session_id.to_string(),
                    session_name: session_name.to_string(),
                    tool: tool.to_string(),
                    icon: icon.to_string(),
                    kind: InboxKind::ChoiceCard,
                    title,
                    body,
                    choice_card: analysis.choice_card.clone(),
                    created_at: Utc::now(),
                });
            }
        }

        // 2. Rate Limit notice
        if let Some(limit) = &analysis.limit_notice {
            let fp = format!("limit:{session_id}:{limit}");
            if !is_dismissed(&fp) {
                self.upsert_item(InboxItem {
                    fingerprint: fp,
                    session_id: session_id.to_string(),
                    session_name: session_name.to_string(),
                    tool: tool.to_string(),
                    icon: icon.to_string(),
                    kind: InboxKind::RateLimit,
                    title: "Subscription / Rate Limit Hit".to_string(),
                    body: limit.clone(),
                    choice_card: None,
                    created_at: Utc::now(),
                });
            }
        }

        // 3. Error alert
        if analysis.state == AgentState::Errored {
            let fp = format!("error:{session_id}:{}", analysis.last_message);
            if !is_dismissed(&fp) {
                self.upsert_item(InboxItem {
                    fingerprint: fp,
                    session_id: session_id.to_string(),
                    session_name: session_name.to_string(),
                    tool: tool.to_string(),
                    icon: icon.to_string(),
                    kind: InboxKind::ErrorAlert,
                    title: "Agent reported an error".to_string(),
                    body: analysis.last_message.clone(),
                    choice_card: None,
                    created_at: Utc::now(),
                });
            }
        }

        // 4. Task completion transition (Working -> Idle)
        if prev == Some(AgentState::Working) && analysis.state == AgentState::Idle {
            let fp = format!(
                "done:{session_id}:{}",
                Utc::now().timestamp() / 5
            );
            if !is_dismissed(&fp) {
                self.upsert_item(InboxItem {
                    fingerprint: fp,
                    session_id: session_id.to_string(),
                    session_name: session_name.to_string(),
                    tool: tool.to_string(),
                    icon: icon.to_string(),
                    kind: InboxKind::TaskDone,
                    title: "Turn completed".to_string(),
                    body: analysis.last_message.clone(),
                    choice_card: None,
                    created_at: Utc::now(),
                });
            }
        }

        self.items
            .sort_by(|a, b| a.kind.cmp(&b.kind).then(b.created_at.cmp(&a.created_at)));
    }

    pub fn remove_by_fingerprint(&mut self, fp: &str) {
        self.items.retain(|i| i.fingerprint != fp);
    }

    pub fn remove_session(&mut self, session_id: &str) {
        self.items.retain(|i| i.session_id != session_id);
        self.prev_states.remove(session_id);
    }

    pub fn rename_session(&mut self, session_id: &str, new_name: &str) {
        for item in &mut self.items {
            if item.session_id == session_id {
                item.session_name = new_name.to_string();
            }
        }
    }

    fn upsert_item(&mut self, item: InboxItem) {
        if let Some(existing) = self
            .items
            .iter_mut()
            .find(|i| i.fingerprint == item.fingerprint)
        {
            existing.body = item.body;
            existing.choice_card = item.choice_card;
        } else {
            self.items.push(item);
        }
    }
}
