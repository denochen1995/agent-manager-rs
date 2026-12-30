use crate::config::{AgentState, CliAdapter, CliRegistry};
use crate::inbox::{InboxCollector, InboxKind};
use crate::quota::{collect_provider_quotas, ProviderQuota, SessionUsageSample};
use crate::status::{analyze_pane, ChoiceAction, PaneAnalysis};
use crate::store::{ProjectRecord, SessionRecord, Store};
use crate::tmux::{TmuxControlSender, TmuxDriver};
use anyhow::Result;
use chrono::Utc;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Clear, LineGauge, List, ListItem, ListState, Paragraph, Tabs, Wrap,
};
use ratatui::{Frame, Terminal};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainTab {
    Preview = 0,
    Inbox = 1,
}

#[derive(Debug, Clone)]
pub enum Overlay {
    None,
    Spawn {
        cli_index: usize,
        dir_input: String,
        project_id: String,
        project_name: String,
    },
    NewProject {
        create_new_dir: bool,
        active_field: usize,
        dir_input: String,
        name_input: String,
        dir_suggestions: Vec<String>,
        suggestion_idx: usize,
    },
    Reply {
        target_session_id: String,
        target_name: String,
        input: String,
    },
    Rename {
        session_id: String,
        input: String,
    },
    RenameProject {
        project_id: String,
        input: String,
    },
    ContextMenu {
        session_id: String,
        selected: usize,
        x: u16,
        y: u16,
    },
    ProjectMenu {
        project_id: String,
        selected: usize,
        x: u16,
        y: u16,
    },
    Help,
}

#[derive(Debug, Clone)]
pub enum TreeRow {
    Project { project_idx: usize },
    Session { session_idx: usize },
}

pub struct LiveSession {
    pub record: SessionRecord,
    pub screen: String,
    pub styled_screen: String,
    pub analysis: PaneAnalysis,
    pub alive: bool,
}

pub struct App {
    pub registry: CliRegistry,
    pub tmux: TmuxDriver,
    pub store: Store,
    pub projects: Vec<ProjectRecord>,
    pub sessions: Vec<LiveSession>,
    pub tree_rows: Vec<TreeRow>,
    pub selected_tree_row: usize,
    pub selected_session: usize,
    pub active_tab: MainTab,
    pub inbox: InboxCollector,
    pub selected_inbox: usize,
    pub quotas: Vec<ProviderQuota>,
    pub overlay: Overlay,
    pub preview_focused: bool,
    pub status_msg: String,
    pub should_quit: bool,
    // Layout hitboxes for mouse support
    tab_area: Rect,
    sessions_area: Rect,
    preview_area: Rect,
    inbox_list_area: Rect,
    context_menu_area: Rect,
    proj_mode_area: Rect,
    proj_suggestions_area: Rect,
    preview_size: (u16, u16),
    left_split_pct: u16,
    dragging_split: bool,
    split_x: u16,
    total_width: u16,
    last_resized: HashMap<String, (u16, u16)>,
    key_tx: Option<mpsc::Sender<(String, KeyEvent)>>,
}

impl App {
    pub fn new(registry: CliRegistry, tmux: TmuxDriver, store: Store) -> Result<Self> {
        let mut app = Self {
            registry,
            tmux,
            store,
            projects: Vec::new(),
            sessions: Vec::new(),
            tree_rows: Vec::new(),
            selected_tree_row: 0,
            selected_session: 0,
            active_tab: MainTab::Preview,
            inbox: InboxCollector::default(),
            selected_inbox: 0,
            quotas: Vec::new(),
            overlay: Overlay::None,
            preview_focused: false,
            status_msg: "Ready · press [n] to spawn kimi/agent, [2] for Mira Inbox".to_string(),
            should_quit: false,
            tab_area: Rect::default(),
            sessions_area: Rect::default(),
            preview_area: Rect::default(),
            inbox_list_area: Rect::default(),
            context_menu_area: Rect::default(),
            proj_mode_area: Rect::default(),
            proj_suggestions_area: Rect::default(),
            preview_size: (100, 30),
            left_split_pct: 30,
            dragging_split: false,
            split_x: 36,
            total_width: 120,
            last_resized: HashMap::new(),
            key_tx: None,
        };
        app.refresh()?;
        Ok(app)
    }

    pub fn refresh(&mut self) -> Result<()> {
        self.projects = self.store.list_projects()?;
        let records = self.store.list_active_sessions()?;
        let live_tmux: HashMap<String, bool> = self
            .tmux
            .list_sessions()
            .into_iter()
            .map(|s| (s, true))
            .collect();

        let mut new_sessions = Vec::with_capacity(records.len());
        let mut samples = Vec::with_capacity(records.len());

        for rec in records {
            let alive = live_tmux.contains_key(&rec.tmux_session);
            if alive && self.preview_size.0 >= 20 && self.preview_size.1 >= 8 {
                let prev_sz = self.last_resized.get(&rec.tmux_session).copied();
                if prev_sz != Some(self.preview_size) {
                    let _ = self.tmux.resize_window(
                        &rec.tmux_session,
                        self.preview_size.0,
                        self.preview_size.1,
                    );
                    self.last_resized
                        .insert(rec.tmux_session.clone(), self.preview_size);
                }
            }
            let screen = if alive {
                self.tmux
                    .capture_pane(&rec.tmux_session)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let styled_screen = if alive {
                self.tmux
                    .capture_pane_styled(&rec.tmux_session)
                    .unwrap_or_else(|_| screen.clone())
            } else {
                String::new()
            };

            let adapter = self.registry.get(&rec.tool);
            let mut analysis = match (alive, adapter) {
                (true, Some(ad)) => analyze_pane(ad, &screen),
                (false, _) => PaneAnalysis {
                    state: AgentState::Dead,
                    choice_card: None,
                    limit_notice: None,
                    context_pct: None,
                    token_usage: None,
                    last_message: "Session exited".to_string(),
                },
                (true, None) => PaneAnalysis {
                    state: AgentState::Idle,
                    choice_card: None,
                    limit_notice: None,
                    context_pct: None,
                    token_usage: None,
                    last_message: String::new(),
                },
            };

            if !alive {
                analysis.state = AgentState::Dead;
            }

            let icon = adapter.map(|a| a.icon.as_str()).unwrap_or("●");
            self.inbox.update_session(
                &rec.id,
                &rec.name,
                &rec.tool,
                icon,
                &analysis,
                |fp| self.store.is_dismissed(fp),
            );

            samples.push(SessionUsageSample {
                tool: rec.tool.clone(),
                context_pct: analysis.context_pct,
                token_usage: analysis.token_usage.clone(),
                limit_hit: analysis.limit_notice.is_some(),
            });

            new_sessions.push(LiveSession {
                record: rec,
                screen,
                styled_screen,
                analysis,
                alive,
            });
        }

        self.sessions = new_sessions;
        self.rebuild_tree_rows();
        if self.selected_session >= self.sessions.len() && !self.sessions.is_empty() {
            self.selected_session = self.sessions.len() - 1;
        }
        if self.selected_inbox >= self.inbox.items.len() && !self.inbox.items.is_empty() {
            self.selected_inbox = self.inbox.items.len() - 1;
        }
        self.quotas = collect_provider_quotas(&self.registry, &samples);
        Ok(())
    }

    fn rebuild_tree_rows(&mut self) {
        self.tree_rows.clear();
        for (p_idx, proj) in self.projects.iter().enumerate() {
            self.tree_rows.push(TreeRow::Project { project_idx: p_idx });
            if !proj.collapsed {
                for (s_idx, sess) in self.sessions.iter().enumerate() {
                    if sess.record.project_id == proj.id {
                        self.tree_rows.push(TreeRow::Session { session_idx: s_idx });
                    }
                }
            }
        }
        // Unassigned or orphaned sessions
        for (s_idx, sess) in self.sessions.iter().enumerate() {
            let has_project = !sess.record.project_id.is_empty()
                && self.projects.iter().any(|p| p.id == sess.record.project_id);
            if !has_project {
                self.tree_rows.push(TreeRow::Session { session_idx: s_idx });
            }
        }
        if self.selected_tree_row >= self.tree_rows.len() && !self.tree_rows.is_empty() {
            self.selected_tree_row = self.tree_rows.len() - 1;
        }
        if let Some(TreeRow::Session { session_idx }) = self.tree_rows.get(self.selected_tree_row) {
            self.selected_session = *session_idx;
        }
    }

    fn current_project_context(&self) -> (String, String, String) {
        match self.tree_rows.get(self.selected_tree_row) {
            Some(TreeRow::Project { project_idx }) => {
                if let Some(p) = self.projects.get(*project_idx) {
                    return (p.id.clone(), p.name.clone(), p.directory.clone());
                }
            }
            Some(TreeRow::Session { session_idx }) => {
                if let Some(s) = self.sessions.get(*session_idx) {
                    if let Some(p) = self.projects.iter().find(|p| p.id == s.record.project_id) {
                        return (p.id.clone(), p.name.clone(), p.directory.clone());
                    }
                }
            }
            None => {}
        }
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".to_string());
        (String::new(), "Standalone".to_string(), cwd)
    }

    pub fn create_project(
        &mut self,
        dir_input: &str,
        name_input: &str,
        create_new_dir: bool,
    ) -> Result<()> {
        let dir = expand_tilde(dir_input.trim());
        if dir.is_empty() {
            self.status_msg = "Project folder path cannot be empty".to_string();
            return Ok(());
        }
        let path = std::path::Path::new(&dir);
        if create_new_dir {
            std::fs::create_dir_all(path)?;
        } else if !path.is_dir() {
            self.status_msg = format!("Folder does not exist: {dir}");
            return Ok(());
        }
        let name = if name_input.trim().is_empty() {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project")
                .to_string()
        } else {
            name_input.trim().to_string()
        };
        let id = format!("proj-{}", &Uuid::new_v4().to_string()[..8]);
        let proj = ProjectRecord {
            id: id.clone(),
            name: name.clone(),
            directory: dir,
            collapsed: false,
            created_at: Utc::now(),
        };
        self.store.upsert_project(&proj)?;
        self.status_msg = format!("Created project {name}");
        self.refresh()?;
        if let Some(pos) = self.tree_rows.iter().position(|r| {
            matches!(r, TreeRow::Project { project_idx } if self.projects[*project_idx].id == id)
        }) {
            self.selected_tree_row = pos;
        }
        Ok(())
    }

    fn delete_project_by_id(&mut self, project_id: &str) -> Result<()> {
        for sess in &self.sessions {
            if sess.record.project_id == project_id {
                let _ = self.tmux.kill_session(&sess.record.tmux_session);
                self.inbox.remove_session(&sess.record.id);
            }
        }
        self.store.delete_project(project_id)?;
        self.status_msg = "Deleted project".to_string();
        self.refresh()?;
        Ok(())
    }

    fn toggle_project_at_row(&mut self, row_idx: usize) -> Result<()> {
        if let Some(TreeRow::Project { project_idx }) = self.tree_rows.get(row_idx).cloned() {
            if let Some(proj) = self.projects.get(project_idx) {
                let next = !proj.collapsed;
                self.store.set_project_collapsed(&proj.id, next)?;
                self.refresh()?;
            }
        }
        Ok(())
    }

    pub fn spawn_session(&mut self, cli: &CliAdapter, dir: &str, project_id: &str) -> Result<()> {
        if !cli.installed {
            self.status_msg = format!("{} ({}) is not installed in PATH", cli.label, cli.command);
            return Ok(());
        }
        let short_id = &Uuid::new_v4().to_string()[..8];
        let tmux_name = format!("am-{}-{short_id}", cli.id);
        let count = self
            .sessions
            .iter()
            .filter(|s| s.record.tool == cli.id)
            .count()
            + 1;
        let name = format!("{}-{}", cli.id, count);
        let cwd = if dir.trim().is_empty() {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string())
        } else {
            dir.trim().to_string()
        };

        if !project_id.is_empty() {
            let _ = self.store.set_project_collapsed(project_id, false);
        }

        self.tmux.new_session(&tmux_name, &cwd, &cli.command)?;
        let rec = SessionRecord {
            id: short_id.to_string(),
            project_id: project_id.to_string(),
            name: name.clone(),
            tool: cli.id.clone(),
            directory: cwd,
            tmux_session: tmux_name,
            created_at: Utc::now(),
            archived: false,
        };
        self.store.upsert_session(&rec)?;
        if self.preview_size.0 >= 20 && self.preview_size.1 >= 8 {
            let _ = self
                .tmux
                .resize_window(&rec.tmux_session, self.preview_size.0, self.preview_size.1);
        }
        self.status_msg = format!("Spawned {} ({})", name, cli.label);
        self.active_tab = MainTab::Preview;
        self.preview_focused = true;
        self.refresh()?;
        if let Some(pos) = self.tree_rows.iter().position(|r| {
            matches!(r, TreeRow::Session { session_idx } if self.sessions[*session_idx].record.id == rec.id)
        }) {
            self.selected_tree_row = pos;
            if let TreeRow::Session { session_idx } = self.tree_rows[pos] {
                self.selected_session = session_idx;
            }
        }
        Ok(())
    }

    fn remove_session_by_id(&mut self, id: &str) -> Result<()> {
        let Some(sess) = self.sessions.iter().find(|s| s.record.id == id) else {
            return Ok(());
        };
        let name = sess.record.name.clone();
        let tmux_name = sess.record.tmux_session.clone();
        let _ = self.tmux.kill_session(&tmux_name);
        self.store.delete_session(id)?;
        self.inbox.remove_session(id);
        self.status_msg = format!("Removed session {name}");
        self.refresh()?;
        Ok(())
    }

    fn kill_process_only(&mut self, id: &str) -> Result<()> {
        let Some(sess) = self.sessions.iter().find(|s| s.record.id == id) else {
            return Ok(());
        };
        let name = sess.record.name.clone();
        let tmux_name = sess.record.tmux_session.clone();
        let _ = self.tmux.kill_session(&tmux_name);
        self.inbox.remove_session(id);
        self.status_msg = format!("Killed process for {name}");
        self.refresh()?;
        Ok(())
    }

    fn restart_session(&mut self, id: &str) -> Result<()> {
        let Some(sess) = self.sessions.iter().find(|s| s.record.id == id) else {
            return Ok(());
        };
        let rec = sess.record.clone();
        let Some(cli) = self.registry.get(&rec.tool).cloned() else {
            self.status_msg = format!("Unknown tool {}", rec.tool);
            return Ok(());
        };
        if !cli.installed {
            self.status_msg = format!("{} ({}) is not installed", cli.label, cli.command);
            return Ok(());
        }
        let _ = self.tmux.kill_session(&rec.tmux_session);
        self.inbox.remove_session(&rec.id);
        let dir = if std::path::Path::new(&rec.directory).is_dir() {
            rec.directory.as_str()
        } else {
            "."
        };
        self.tmux
            .new_session(&rec.tmux_session, dir, &cli.command)?;
        if self.preview_size.0 >= 20 && self.preview_size.1 >= 8 {
            let _ = self.tmux.resize_window(
                &rec.tmux_session,
                self.preview_size.0,
                self.preview_size.1,
            );
        }
        self.status_msg = format!("Restarted {}", rec.name);
        self.active_tab = MainTab::Preview;
        self.refresh()?;
        Ok(())
    }

    fn execute_context_menu_action(&mut self, session_id: &str, action_idx: usize) -> Result<()> {
        match action_idx {
            0 => {
                if let Some(sess) = self.sessions.iter().find(|s| s.record.id == session_id) {
                    self.overlay = Overlay::Rename {
                        session_id: sess.record.id.clone(),
                        input: sess.record.name.clone(),
                    };
                }
            }
            1 => {
                self.overlay = Overlay::None;
                self.restart_session(session_id)?;
            }
            2 => {
                self.overlay = Overlay::None;
                self.kill_process_only(session_id)?;
            }
            3 => {
                self.overlay = Overlay::None;
                self.remove_session_by_id(session_id)?;
            }
            _ => {
                self.overlay = Overlay::None;
            }
        }
        Ok(())
    }

    fn kill_selected_session(&mut self) -> Result<()> {
        let Some(sess) = self.sessions.get(self.selected_session) else {
            return Ok(());
        };
        let id = sess.record.id.clone();
        self.remove_session_by_id(&id)
    }

    fn trigger_inbox_choice(&mut self, option_idx: usize) -> Result<()> {
        let Some(item) = self.inbox.items.get(self.selected_inbox).cloned() else {
            return Ok(());
        };
        let Some(card) = &item.choice_card else {
            return Ok(());
        };
        let Some(opt) = card.options.get(option_idx) else {
            return Ok(());
        };
        let Some(sess) = self
            .sessions
            .iter()
            .find(|s| s.record.id == item.session_id)
        else {
            return Ok(());
        };
        if !sess.alive {
            self.status_msg = "Target session is not running".to_string();
            return Ok(());
        }

        match &opt.action {
            ChoiceAction::SelectIndex { delta_from_selected } => {
                if *delta_from_selected > 0 {
                    for _ in 0..*delta_from_selected {
                        self.tmux.send_key(&sess.record.tmux_session, "Down")?;
                    }
                } else if *delta_from_selected < 0 {
                    for _ in 0..delta_from_selected.abs() {
                        self.tmux.send_key(&sess.record.tmux_session, "Up")?;
                    }
                }
                self.tmux.send_key(&sess.record.tmux_session, "Enter")?;
            }
            ChoiceAction::SendText(txt) => {
                self.tmux.send_text(&sess.record.tmux_session, txt)?;
            }
        }

        self.status_msg = format!("Sent \"{}\" to {}", opt.label, item.session_name);
        std::thread::sleep(Duration::from_millis(150));
        self.refresh()?;
        Ok(())
    }

    fn dismiss_selected_inbox(&mut self) -> Result<()> {
        if let Some(item) = self.inbox.items.get(self.selected_inbox).cloned() {
            self.store.dismiss_inbox(&item.fingerprint)?;
            self.inbox.remove_by_fingerprint(&item.fingerprint);
            if self.selected_inbox >= self.inbox.items.len() && !self.inbox.items.is_empty() {
                self.selected_inbox = self.inbox.items.len() - 1;
            }
            self.status_msg = format!("Dismissed card from {}", item.session_name);
        }
        Ok(())
    }
}

pub fn run_tui(registry: CliRegistry, tmux: TmuxDriver, store: Store) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(registry, tmux.clone(), store)?;
    let (key_tx, key_rx) = mpsc::channel::<(String, KeyEvent)>();
    let (pane_tx, pane_rx) = mpsc::channel::<(String, String)>();
    app.key_tx = Some(key_tx);

    let focused_target: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let dirty = Arc::new(AtomicBool::new(false));

    // 1. Dedicated Key-Sender thread using persistent tmux -C control-mode pipe (sub-ms per key)
    let sender_tmux = tmux.clone();
    let sender_dirty = Arc::clone(&dirty);
    std::thread::spawn(move || {
        let mut ctrl = TmuxControlSender::new(sender_tmux);
        while let Ok((sess, key)) = key_rx.recv() {
            let _ = forward_key_to_control(&mut ctrl, &sess, key);
            while let Ok((next_sess, next_key)) = key_rx.try_recv() {
                let _ = forward_key_to_control(&mut ctrl, &next_sess, next_key);
            }
            sender_dirty.store(true, Ordering::Relaxed);
        }
    });

    // 2. Dedicated Pane-Capture thread (40ms cadence when Preview is focused, zero UI blocking)
    let poller_tmux = tmux;
    let poller_target = Arc::clone(&focused_target);
    let poller_dirty = Arc::clone(&dirty);
    std::thread::spawn(move || loop {
        let target = poller_target.lock().ok().and_then(|g| g.clone());
        if let Some(sess_name) = target {
            let was_dirty = poller_dirty.swap(false, Ordering::Relaxed);
            if was_dirty {
                std::thread::sleep(Duration::from_millis(8));
            }
            if let Ok(styled) = poller_tmux.capture_pane_styled(&sess_name) {
                let _ = pane_tx.send((sess_name, styled));
            }
            std::thread::sleep(Duration::from_millis(35));
        } else {
            std::thread::sleep(Duration::from_millis(120));
        }
    });

    let mut last_tick = Instant::now();

    loop {
        // Update shared focused target for the background pane-capture thread
        let current_focus = if app.preview_focused && app.active_tab == MainTab::Preview {
            app.sessions
                .get(app.selected_session)
                .filter(|s| s.alive)
                .map(|s| s.record.tmux_session.clone())
        } else {
            None
        };
        if let Ok(mut g) = focused_target.lock() {
            *g = current_focus;
        }

        while let Ok((tmux_sess, styled)) = pane_rx.try_recv() {
            if let Some(sess) = app
                .sessions
                .iter_mut()
                .find(|s| s.record.tmux_session == tmux_sess)
            {
                sess.styled_screen = styled;
            }
        }

        terminal.draw(|f| draw_ui(f, &mut app))?;

        let poll_wait = if app.preview_focused {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(100)
        };

        if event::poll(poll_wait)? {
            loop {
                match event::read()? {
                    Event::Key(key) => {
                        match handle_key(&mut app, key) {
                            Ok(Some(attach_target)) => {
                                // Temporarily leave TUI to attach to tmux pane
                                disable_raw_mode()?;
                                execute!(
                                    terminal.backend_mut(),
                                    LeaveAlternateScreen,
                                    DisableMouseCapture
                                )?;
                                terminal.show_cursor()?;

                                let _ = app.tmux.attach_interactive(&attach_target);

                                enable_raw_mode()?;
                                execute!(
                                    terminal.backend_mut(),
                                    EnterAlternateScreen,
                                    EnableMouseCapture
                                )?;
                                terminal.clear()?;
                                let _ = app.refresh();
                            }
                            Ok(None) => {}
                            Err(err) => {
                                app.status_msg = format!("Error: {err}");
                            }
                        }
                    }
                    Event::Mouse(mouse) => {
                        handle_mouse(&mut app, mouse);
                    }
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }

        let refresh_interval = if app.preview_focused {
            Duration::from_millis(2000)
        } else {
            Duration::from_millis(800)
        };
        if last_tick.elapsed() >= refresh_interval {
            let _ = app.refresh();
            last_tick = Instant::now();
        }

        if app.should_quit {
            break;
        }
    }

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    Ok(())
}

fn handle_key(app: &mut App, key: KeyEvent) -> Result<Option<String>> {
    // Handle active overlays first
    match &mut app.overlay {
        Overlay::Help => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Enter) {
                app.overlay = Overlay::None;
            }
            return Ok(None);
        }
        Overlay::Spawn {
            cli_index,
            dir_input,
            project_id,
            project_name: _,
        } => {
            let clis = app.registry.list();
            match key.code {
                KeyCode::Esc => app.overlay = Overlay::None,
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    if *cli_index > 0 {
                        *cli_index -= 1;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                    if *cli_index + 1 < clis.len() {
                        *cli_index += 1;
                    }
                }
                KeyCode::Tab => {
                    let completed = complete_dirs(dir_input)
                        .first()
                        .cloned();
                    if let Some(c) = completed {
                        *dir_input = c;
                    }
                }
                KeyCode::Backspace => {
                    dir_input.pop();
                }
                KeyCode::Char(c) => {
                    dir_input.push(c);
                }
                KeyCode::Enter => {
                    if let Some(cli) = clis.get(*cli_index).cloned().cloned() {
                        let dir = dir_input.clone();
                        let pid = project_id.clone();
                        app.overlay = Overlay::None;
                        app.spawn_session(&cli, &dir, &pid)?;
                    }
                }
                _ => {}
            }
            return Ok(None);
        }
        Overlay::NewProject {
            create_new_dir,
            active_field,
            dir_input,
            name_input,
            dir_suggestions,
            suggestion_idx,
        } => {
            match key.code {
                KeyCode::Esc => app.overlay = Overlay::None,
                KeyCode::F(2) => *create_new_dir = !*create_new_dir,
                KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    *create_new_dir = !*create_new_dir;
                }
                KeyCode::Tab => {
                    if *active_field == 0 {
                        if let Some(chosen) = dir_suggestions.get(*suggestion_idx).cloned() {
                            *dir_input = chosen;
                            *dir_suggestions = complete_dirs(dir_input);
                            *suggestion_idx = 0;
                        }
                    } else {
                        *active_field = 0;
                    }
                }
                KeyCode::BackTab => {
                    *active_field = if *active_field == 0 { 1 } else { 0 };
                }
                KeyCode::Up => {
                    if *active_field == 0 && !dir_suggestions.is_empty() {
                        if *suggestion_idx > 0 {
                            *suggestion_idx -= 1;
                        }
                    } else {
                        *active_field = 0;
                    }
                }
                KeyCode::Down => {
                    if *active_field == 0 && !dir_suggestions.is_empty() {
                        if *suggestion_idx + 1 < dir_suggestions.len() {
                            *suggestion_idx += 1;
                        } else {
                            *active_field = 1;
                        }
                    } else {
                        *active_field = 1;
                    }
                }
                KeyCode::Backspace => {
                    if *active_field == 0 {
                        dir_input.pop();
                        *dir_suggestions = complete_dirs(dir_input);
                        *suggestion_idx = 0;
                    } else {
                        name_input.pop();
                    }
                }
                KeyCode::Char(c) => {
                    if *active_field == 0 {
                        dir_input.push(c);
                        *dir_suggestions = complete_dirs(dir_input);
                        *suggestion_idx = 0;
                    } else {
                        name_input.push(c);
                    }
                }
                KeyCode::Enter => {
                    let d = dir_input.clone();
                    let n = name_input.clone();
                    let cnew = *create_new_dir;
                    app.overlay = Overlay::None;
                    app.create_project(&d, &n, cnew)?;
                }
                _ => {}
            }
            return Ok(None);
        }
        Overlay::Reply {
            target_session_id,
            target_name: _,
            input,
        } => {
            match key.code {
                KeyCode::Esc => app.overlay = Overlay::None,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => {
                    input.push(c);
                }
                KeyCode::Enter => {
                    let msg = input.clone();
                    let sid = target_session_id.clone();
                    app.overlay = Overlay::None;
                    if !msg.trim().is_empty() {
                        if let Some(sess) = app.sessions.iter().find(|s| s.record.id == sid) {
                            app.tmux.send_text(&sess.record.tmux_session, &msg)?;
                            app.status_msg = format!("Sent reply to {}", sess.record.name);
                            app.refresh()?;
                        }
                    }
                }
                _ => {}
            }
            return Ok(None);
        }
        Overlay::Rename { session_id, input } => {
            match key.code {
                KeyCode::Esc => app.overlay = Overlay::None,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => {
                    input.push(c);
                }
                KeyCode::Enter => {
                    let new_name = input.trim().to_string();
                    let sid = session_id.clone();
                    app.overlay = Overlay::None;
                    if !new_name.is_empty() {
                        app.store.rename_session(&sid, &new_name)?;
                        app.inbox.rename_session(&sid, &new_name);
                        app.status_msg = format!("Renamed session to {new_name}");
                        app.refresh()?;
                    }
                }
                _ => {}
            }
            return Ok(None);
        }
        Overlay::RenameProject { project_id, input } => {
            match key.code {
                KeyCode::Esc => app.overlay = Overlay::None,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => {
                    input.push(c);
                }
                KeyCode::Enter => {
                    let new_name = input.trim().to_string();
                    let pid = project_id.clone();
                    app.overlay = Overlay::None;
                    if !new_name.is_empty() {
                        app.store.rename_project(&pid, &new_name)?;
                        app.status_msg = format!("Renamed project to {new_name}");
                        app.refresh()?;
                    }
                }
                _ => {}
            }
            return Ok(None);
        }
        Overlay::ProjectMenu {
            project_id,
            selected,
            ..
        } => {
            let pid = project_id.clone();
            match key.code {
                KeyCode::Esc => app.overlay = Overlay::None,
                KeyCode::Up | KeyCode::Char('k') => {
                    if *selected > 0 {
                        *selected -= 1;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if *selected < 2 {
                        *selected += 1;
                    }
                }
                KeyCode::Enter => {
                    let idx = *selected;
                    execute_project_menu_action(app, &pid, idx)?;
                }
                KeyCode::Char('1') | KeyCode::Char('n') => {
                    execute_project_menu_action(app, &pid, 0)?;
                }
                KeyCode::Char('2') | KeyCode::Char('e') => {
                    execute_project_menu_action(app, &pid, 1)?;
                }
                KeyCode::Char('3') | KeyCode::Char('x') => {
                    execute_project_menu_action(app, &pid, 2)?;
                }
                _ => {}
            }
            return Ok(None);
        }
        Overlay::ContextMenu {
            session_id,
            selected,
            ..
        } => {
            let sid = session_id.clone();
            match key.code {
                KeyCode::Esc => app.overlay = Overlay::None,
                KeyCode::Up | KeyCode::Char('k') => {
                    if *selected > 0 {
                        *selected -= 1;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if *selected < 3 {
                        *selected += 1;
                    }
                }
                KeyCode::Enter => {
                    let idx = *selected;
                    app.execute_context_menu_action(&sid, idx)?;
                }
                KeyCode::Char('1') | KeyCode::Char('e') => {
                    app.execute_context_menu_action(&sid, 0)?;
                }
                KeyCode::Char('2') | KeyCode::Char('s') => {
                    app.execute_context_menu_action(&sid, 1)?;
                }
                KeyCode::Char('3') => {
                    app.execute_context_menu_action(&sid, 2)?;
                }
                KeyCode::Char('4') | KeyCode::Char('x') => {
                    app.execute_context_menu_action(&sid, 3)?;
                }
                _ => {}
            }
            return Ok(None);
        }
        Overlay::None => {}
    }

    // If Preview box is interactively focused, forward keys directly to the agent's tmux pane
    if app.preview_focused && app.active_tab == MainTab::Preview && matches!(app.overlay, Overlay::None) {
        if matches!(key.code, KeyCode::Char('g') if key.modifiers.contains(KeyModifiers::CONTROL))
            || matches!(key.code, KeyCode::F(10))
        {
            app.preview_focused = false;
            app.status_msg = "Preview unfocused (sidebar active)".to_string();
            return Ok(None);
        }
        if let Some(sess) = app.sessions.get(app.selected_session) {
            if sess.alive {
                if let Some(tx) = &app.key_tx {
                    let _ = tx.send((sess.record.tmux_session.clone(), key));
                } else {
                    forward_key_to_tmux(&app.tmux, &sess.record.tmux_session, key)?;
                }
                return Ok(None);
            }
        }
        app.preview_focused = false;
    }

    // Global shortcuts
    match key.code {
        KeyCode::Char('q') => app.should_quit = true,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.should_quit = true;
        }
        KeyCode::Char('?') => app.overlay = Overlay::Help,
        KeyCode::Char('1') if app.active_tab != MainTab::Inbox => {
            app.active_tab = MainTab::Preview;
            return Ok(None);
        }
        KeyCode::Char('2') if app.active_tab != MainTab::Inbox => {
            app.active_tab = MainTab::Inbox;
            return Ok(None);
        }
        KeyCode::Tab => {
            app.active_tab = match app.active_tab {
                MainTab::Preview => MainTab::Inbox,
                MainTab::Inbox => MainTab::Preview,
            };
        }
        KeyCode::Char('n') => {
            let (pid, pname, dir) = app.current_project_context();
            app.overlay = Overlay::Spawn {
                cli_index: 0,
                dir_input: dir,
                project_id: pid,
                project_name: pname,
            };
        }
        KeyCode::Char('p') => {
            let cwd = std::env::current_dir()
                .map(|p| format!("{}/", p.to_string_lossy()))
                .unwrap_or_else(|_| "./".to_string());
            let suggestions = complete_dirs(&cwd);
            app.overlay = Overlay::NewProject {
                create_new_dir: false,
                active_field: 0,
                dir_input: cwd,
                name_input: String::new(),
                dir_suggestions: suggestions,
                suggestion_idx: 0,
            };
        }
        KeyCode::Char('R') => {
            app.refresh()?;
            app.status_msg = "Refreshed panes".to_string();
        }
        KeyCode::Char('[') => {
            app.left_split_pct = app.left_split_pct.saturating_sub(2).max(18);
            app.status_msg = format!("Split: {}% / {}%", app.left_split_pct, 100 - app.left_split_pct);
        }
        KeyCode::Char(']') => {
            app.left_split_pct = (app.left_split_pct + 2).min(65);
            app.status_msg = format!("Split: {}% / {}%", app.left_split_pct, 100 - app.left_split_pct);
        }
        _ => {}
    }

    match app.active_tab {
        MainTab::Preview => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if app.selected_tree_row > 0 {
                    app.selected_tree_row -= 1;
                    if let Some(TreeRow::Session { session_idx }) =
                        app.tree_rows.get(app.selected_tree_row)
                    {
                        app.selected_session = *session_idx;
                    }
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if app.selected_tree_row + 1 < app.tree_rows.len() {
                    app.selected_tree_row += 1;
                    if let Some(TreeRow::Session { session_idx }) =
                        app.tree_rows.get(app.selected_tree_row)
                    {
                        app.selected_session = *session_idx;
                    }
                }
            }
            KeyCode::Char(' ') => {
                app.toggle_project_at_row(app.selected_tree_row)?;
            }
            KeyCode::Enter | KeyCode::Char('i') => {
                match app.tree_rows.get(app.selected_tree_row).cloned() {
                    Some(TreeRow::Project { .. }) => {
                        app.toggle_project_at_row(app.selected_tree_row)?;
                    }
                    _ => {
                        if let Some(sess) = app.sessions.get(app.selected_session) {
                            if sess.alive {
                                app.preview_focused = true;
                                app.status_msg = format!(
                                    "Interactive in {} · Ctrl+G or click sidebar to unfocus",
                                    sess.record.name
                                );
                            }
                        }
                    }
                }
            }
            KeyCode::Char('a') => {
                if let Some(sess) = app.sessions.get(app.selected_session) {
                    if sess.alive {
                        return Ok(Some(sess.record.tmux_session.clone()));
                    }
                }
            }
            KeyCode::Char('r') => {
                if let Some(sess) = app.sessions.get(app.selected_session) {
                    if sess.alive {
                        app.overlay = Overlay::Reply {
                            target_session_id: sess.record.id.clone(),
                            target_name: sess.record.name.clone(),
                            input: String::new(),
                        };
                    }
                }
            }
            KeyCode::Char('e') | KeyCode::F(2) => {
                if let Some(sess) = app.sessions.get(app.selected_session) {
                    app.overlay = Overlay::Rename {
                        session_id: sess.record.id.clone(),
                        input: sess.record.name.clone(),
                    };
                }
            }
            KeyCode::Char('s') => {
                if let Some(sess) = app.sessions.get(app.selected_session) {
                    let id = sess.record.id.clone();
                    app.restart_session(&id)?;
                }
            }
            KeyCode::Char('K') => {
                if let Some(sess) = app.sessions.get(app.selected_session) {
                    let id = sess.record.id.clone();
                    app.kill_process_only(&id)?;
                }
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                app.kill_selected_session()?;
            }
            _ => {}
        },
        MainTab::Inbox => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if app.selected_inbox > 0 {
                    app.selected_inbox -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if app.selected_inbox + 1 < app.inbox.items.len() {
                    app.selected_inbox += 1;
                }
            }
            KeyCode::Char(c) if ('1'..='9').contains(&c) => {
                let idx = (c as usize) - ('1' as usize);
                app.trigger_inbox_choice(idx)?;
            }
            KeyCode::Enter => {
                app.trigger_inbox_choice(0)?;
            }
            KeyCode::Char('f') | KeyCode::Char('a') => {
                if let Some(item) = app.inbox.items.get(app.selected_inbox) {
                    if let Some(sess) = app
                        .sessions
                        .iter()
                        .find(|s| s.record.id == item.session_id && s.alive)
                    {
                        return Ok(Some(sess.record.tmux_session.clone()));
                    }
                }
            }
            KeyCode::Char('r') => {
                if let Some(item) = app.inbox.items.get(app.selected_inbox) {
                    app.overlay = Overlay::Reply {
                        target_session_id: item.session_id.clone(),
                        target_name: item.session_name.clone(),
                        input: String::new(),
                    };
                }
            }
            KeyCode::Char('d') | KeyCode::Char('x') => {
                app.dismiss_selected_inbox()?;
            }
            _ => {}
        },
    }

    Ok(None)
}

fn handle_mouse(app: &mut App, mouse: MouseEvent) {
    let col = mouse.column;
    let row = mouse.row;

    if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Right)) {
        if contains(app.sessions_area, col, row) {
            let rel_y = row.saturating_sub(app.sessions_area.y + 1) as usize;
            match app.tree_rows.get(rel_y).cloned() {
                Some(TreeRow::Project { project_idx }) => {
                    if let Some(proj) = app.projects.get(project_idx) {
                        app.selected_tree_row = rel_y;
                        app.overlay = Overlay::ProjectMenu {
                            project_id: proj.id.clone(),
                            selected: 0,
                            x: col,
                            y: row,
                        };
                    }
                }
                Some(TreeRow::Session { session_idx }) => {
                    if let Some(sess) = app.sessions.get(session_idx) {
                        app.selected_tree_row = rel_y;
                        app.selected_session = session_idx;
                        app.overlay = Overlay::ContextMenu {
                            session_id: sess.record.id.clone(),
                            selected: 0,
                            x: col,
                            y: row,
                        };
                    }
                }
                None => {}
            }
        }
        return;
    }

    if matches!(mouse.kind, MouseEventKind::Moved) {
        if let Overlay::ContextMenu { selected, .. } = &mut app.overlay {
            if contains(app.context_menu_area, col, row)
                && row > app.context_menu_area.y
                && row < app.context_menu_area.y + 5
            {
                *selected = (row - app.context_menu_area.y - 1) as usize;
            }
        } else if let Overlay::ProjectMenu { selected, .. } = &mut app.overlay {
            if contains(app.context_menu_area, col, row)
                && row > app.context_menu_area.y
                && row < app.context_menu_area.y + 4
            {
                *selected = (row - app.context_menu_area.y - 1) as usize;
            }
        }
        return;
    }

    if matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left)) {
        if app.dragging_split && app.total_width > 0 {
            let pct = ((col as u32 * 100) / (app.total_width as u32)).clamp(18, 65) as u16;
            app.left_split_pct = pct;
            app.status_msg = format!("Split: {}% / {}%", pct, 100 - pct);
        }
        return;
    }

    if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
        if app.dragging_split {
            app.dragging_split = false;
            let _ = app.refresh();
        }
        return;
    }

    if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
        return;
    }

    if matches!(app.overlay, Overlay::None) && col.abs_diff(app.split_x) <= 1 {
        app.dragging_split = true;
        app.preview_focused = false;
        app.status_msg = format!(
            "Dragging split: {}% / {}%",
            app.left_split_pct,
            100 - app.left_split_pct
        );
        return;
    }

    if let Overlay::ContextMenu { session_id, .. } = &app.overlay {
        let sid = session_id.clone();
        if contains(app.context_menu_area, col, row) {
            if row > app.context_menu_area.y && row < app.context_menu_area.y + 5 {
                let rel_y = (row - app.context_menu_area.y - 1) as usize;
                let _ = app.execute_context_menu_action(&sid, rel_y);
            }
        } else {
            app.overlay = Overlay::None;
        }
        return;
    }

    if let Overlay::ProjectMenu { project_id, .. } = &app.overlay {
        let pid = project_id.clone();
        if contains(app.context_menu_area, col, row) {
            if row > app.context_menu_area.y && row < app.context_menu_area.y + 4 {
                let rel_y = (row - app.context_menu_area.y - 1) as usize;
                let _ = execute_project_menu_action(app, &pid, rel_y);
            }
        } else {
            app.overlay = Overlay::None;
        }
        return;
    }

    if let Overlay::NewProject {
        create_new_dir,
        dir_input,
        dir_suggestions,
        suggestion_idx,
        ..
    } = &mut app.overlay
    {
        if contains(app.proj_mode_area, col, row) {
            *create_new_dir = !*create_new_dir;
            return;
        }
        if contains(app.proj_suggestions_area, col, row)
            && row > app.proj_suggestions_area.y
            && row + 1 < app.proj_suggestions_area.y + app.proj_suggestions_area.height
        {
            let rel_y = (row - app.proj_suggestions_area.y - 1) as usize;
            if let Some(chosen) = dir_suggestions.get(rel_y).cloned() {
                *dir_input = chosen;
                *dir_suggestions = complete_dirs(dir_input);
                *suggestion_idx = 0;
            }
        }
        return;
    }

    if contains(app.tab_area, col, row) {
        app.preview_focused = false;
        let mid = app.tab_area.x + 14;
        if col < mid {
            app.active_tab = MainTab::Preview;
        } else {
            app.active_tab = MainTab::Inbox;
        }
        return;
    }

    if contains(app.sessions_area, col, row) {
        app.preview_focused = false;
        let rel_y = row.saturating_sub(app.sessions_area.y + 1) as usize;
        match app.tree_rows.get(rel_y).cloned() {
            Some(TreeRow::Project { .. }) => {
                app.selected_tree_row = rel_y;
                let _ = app.toggle_project_at_row(rel_y);
            }
            Some(TreeRow::Session { session_idx }) => {
                app.selected_tree_row = rel_y;
                app.selected_session = session_idx;
                app.active_tab = MainTab::Preview;
            }
            None => {}
        }
        return;
    }

    if app.active_tab == MainTab::Preview && contains(app.preview_area, col, row) {
        if let Some(sess) = app.sessions.get(app.selected_session) {
            if sess.alive {
                app.preview_focused = true;
                app.status_msg = format!(
                    "Interactive in {} · Ctrl+G or click sidebar to unfocus",
                    sess.record.name
                );
            }
        }
        return;
    }

    if app.active_tab == MainTab::Inbox && contains(app.inbox_list_area, col, row) {
        let rel_y = row.saturating_sub(app.inbox_list_area.y + 1) as usize;
        if rel_y < app.inbox.items.len() {
            app.selected_inbox = rel_y;
        }
    }
}

fn contains(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height
}

fn draw_ui(f: &mut Frame, app: &mut App) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(1)])
        .split(f.area());

    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(app.left_split_pct),
            Constraint::Percentage(100 - app.left_split_pct),
        ])
        .split(root[0]);

    app.total_width = f.area().width;
    app.split_x = body[0].x + body[0].width;

    // Left Rail: Top = Sessions, Bottom = Paseo-style Subscription Usage & Quota
    let left_rail = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
        .split(body[0]);

    app.sessions_area = left_rail[0];
    draw_sessions_panel(f, app, left_rail[0]);
    draw_paseo_quota_panel(f, app, left_rail[1]);

    // Right Main Area: Top Tabs + Content
    let right_main = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(3)])
        .split(body[1]);

    app.tab_area = right_main[0];
    draw_tabs(f, app, right_main[0]);

    match app.active_tab {
        MainTab::Preview => {
            app.preview_area = right_main[1];
            draw_preview_panel(f, app, right_main[1]);
        }
        MainTab::Inbox => draw_inbox_panel(f, app, right_main[1]),
    }

    // Footer
    let footer_text = if app.preview_focused {
        " [INTERACTIVE] Typing directly into Preview · Ctrl+G / F10 or click sidebar to unfocus".to_string()
    } else {
        format!(
            " {}  |  [p] project  [n]ew sess  [i/Enter] focus  [e] rename  [s] restart  [K] kill  [x] remove  [Tab] Inbox",
            app.status_msg
        )
    };
    let footer = Paragraph::new(footer_text).style(Style::default().fg(Color::DarkGray));
    f.render_widget(footer, root[1]);

    // Overlays
    match &app.overlay {
        Overlay::Spawn {
            cli_index,
            dir_input,
            project_name,
            ..
        } => draw_spawn_modal(f, app, *cli_index, dir_input, project_name),
        Overlay::NewProject {
            create_new_dir,
            active_field,
            dir_input,
            name_input,
            dir_suggestions,
            suggestion_idx,
        } => {
            let (mode_rect, sugg_rect) = draw_new_project_modal(
                f,
                *create_new_dir,
                *active_field,
                dir_input,
                name_input,
                dir_suggestions,
                *suggestion_idx,
            );
            app.proj_mode_area = mode_rect;
            app.proj_suggestions_area = sugg_rect;
        }
        Overlay::Reply {
            target_name, input, ..
        } => draw_reply_modal(f, target_name, input),
        Overlay::Rename { input, .. } => draw_rename_modal(f, input),
        Overlay::RenameProject { input, .. } => draw_rename_project_modal(f, input),
        Overlay::ContextMenu {
            selected, x, y, ..
        } => {
            let area = context_menu_rect(*x, *y, 22, 6, f.area());
            app.context_menu_area = area;
            draw_context_menu(f, area, *selected);
        }
        Overlay::ProjectMenu {
            selected, x, y, ..
        } => {
            let area = context_menu_rect(*x, *y, 24, 5, f.area());
            app.context_menu_area = area;
            draw_project_menu(f, area, *selected);
        }
        Overlay::Help => draw_help_modal(f),
        Overlay::None => {}
    }
}

fn execute_project_menu_action(app: &mut App, project_id: &str, action_idx: usize) -> Result<()> {
    match action_idx {
        0 => {
            if let Some(proj) = app.projects.iter().find(|p| p.id == project_id) {
                app.overlay = Overlay::Spawn {
                    cli_index: 0,
                    dir_input: proj.directory.clone(),
                    project_id: proj.id.clone(),
                    project_name: proj.name.clone(),
                };
            } else {
                app.overlay = Overlay::None;
            }
        }
        1 => {
            if let Some(proj) = app.projects.iter().find(|p| p.id == project_id) {
                app.overlay = Overlay::RenameProject {
                    project_id: proj.id.clone(),
                    input: proj.name.clone(),
                };
            } else {
                app.overlay = Overlay::None;
            }
        }
        2 => {
            app.overlay = Overlay::None;
            app.delete_project_by_id(project_id)?;
        }
        _ => {
            app.overlay = Overlay::None;
        }
    }
    Ok(())
}

fn draw_sessions_panel(f: &mut Frame, app: &App, area: Rect) {
    let items: Vec<ListItem> = if app.tree_rows.is_empty() {
        vec![ListItem::new(Span::styled(
            " [p] new project  [n] new session",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        app.tree_rows
            .iter()
            .map(|row| match row {
                TreeRow::Project { project_idx } => {
                    let proj = &app.projects[*project_idx];
                    let arrow = if proj.collapsed { "▸" } else { "▾" };
                    let count = app
                        .sessions
                        .iter()
                        .filter(|s| s.record.project_id == proj.id)
                        .count();
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!(" {arrow} 󰉋 {} ", proj.name),
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("({count})"), Style::default().fg(Color::DarkGray)),
                    ]))
                }
                TreeRow::Session { session_idx } => {
                    let s = &app.sessions[*session_idx];
                    let (glyph, color) = match s.analysis.state {
                        AgentState::Working => ("●", Color::Yellow),
                        AgentState::Waiting => ("◆", Color::Magenta),
                        AgentState::Idle => ("✓", Color::Green),
                        AgentState::Errored => ("✕", Color::Red),
                        AgentState::Dead => ("○", Color::DarkGray),
                    };
                    let icon = app
                        .registry
                        .get(&s.record.tool)
                        .map(|a| a.icon.as_str())
                        .unwrap_or("●");
                    let ctx = s
                        .analysis
                        .context_pct
                        .map(|p| format!(" {p}%"))
                        .unwrap_or_default();
                    let indent = if s.record.project_id.is_empty() {
                        " "
                    } else {
                        "   "
                    };

                    ListItem::new(Line::from(vec![
                        Span::styled(format!("{indent}{glyph} "), Style::default().fg(color)),
                        Span::raw(format!("{icon} {} ", s.record.name)),
                        Span::styled(
                            format!("[{}]{ctx}", s.record.tool),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]))
                }
            })
            .collect()
    };

    let mut state = ListState::default();
    if !app.tree_rows.is_empty() {
        state.select(Some(app.selected_tree_row));
    }

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Projects & Sessions "),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(40, 48, 68))
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(list, area, &mut state);
}

fn draw_paseo_quota_panel(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Subscriptions & Quota (Paseo) ");
    let inner = block.inner(area);
    f.render_widget(block, area);

    if app.quotas.is_empty() {
        let p = Paragraph::new(" No active agent sessions")
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(p, inner);
        return;
    }

    let rows = app.quotas.len().min((inner.height as usize / 3).max(1));
    let constraints: Vec<Constraint> = (0..rows).map(|_| Constraint::Length(3)).collect();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);

    for (i, q) in app.quotas.iter().take(rows).enumerate() {
        let bar_color = if q.limited || q.used_pct >= 90 {
            Color::Red
        } else if q.used_pct >= 70 {
            Color::Yellow
        } else {
            Color::Cyan
        };

        let row_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(chunks[i]);

        let label = Line::from(vec![
            Span::styled(
                format!("{} {} ", q.icon, q.label),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                q.status_note.clone(),
                Style::default().fg(if q.limited { Color::Red } else { Color::Cyan }),
            ),
        ]);
        f.render_widget(Paragraph::new(label), row_chunks[0]);

        let rem_str = match q.sub_remaining_pct {
            Some(rem) => format!("{rem}%"),
            None => "active".to_string(),
        };
        let sub_line = Line::from(vec![
            Span::styled("  Sub: ", Style::default().fg(Color::DarkGray)),
            Span::styled(
                rem_str,
                Style::default().fg(if q.limited { Color::Red } else { Color::Green }),
            ),
            Span::styled(" · Reset: ", Style::default().fg(Color::DarkGray)),
            Span::raw(&q.reset_time),
        ]);
        f.render_widget(Paragraph::new(sub_line), row_chunks[1]);

        let gauge = LineGauge::default()
            .filled_style(Style::default().fg(bar_color))
            .unfilled_style(Style::default().fg(Color::Rgb(50, 56, 70)))
            .ratio((q.used_pct as f64) / 100.0)
            .label(format!("{:>3}%", q.used_pct));
        f.render_widget(gauge, row_chunks[2]);
    }
}

fn draw_tabs(f: &mut Frame, app: &App, area: Rect) {
    let inbox_count = app.inbox.items.len();
    let titles = vec![
        Line::from(" 1: Preview "),
        Line::from(vec![
            Span::raw(" 2: Mira Inbox "),
            if inbox_count > 0 {
                Span::styled(
                    format!("[{inbox_count}] "),
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled("[0] ", Style::default().fg(Color::DarkGray))
            },
        ]),
    ];

    let tabs = Tabs::new(titles)
        .block(Block::default().borders(Borders::ALL))
        .select(app.active_tab as usize)
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    f.render_widget(tabs, area);
}

fn draw_preview_panel(f: &mut Frame, app: &mut App, area: Rect) {
    let inner_w = area.width.saturating_sub(2);
    let inner_h = area.height.saturating_sub(2);
    if inner_w >= 20 && inner_h >= 8 {
        app.preview_size = (inner_w, inner_h);
    }

    let Some(sess) = app.sessions.get(app.selected_session) else {
        let p = Paragraph::new(
            "\n  Welcome to agent-manager-rs!\n\n  Press [n] to spawn Kimi Code (kimi), MiniMax Code (mcode), or Qwen Code (qwen).\n  Press [2] or [Tab] to open the Mira-style Integrated Inbox.",
        )
        .block(Block::default().borders(Borders::ALL).title(" Preview "));
        f.render_widget(p, area);
        return;
    };

    let focus_tag = if app.preview_focused {
        " [INTERACTIVE · Ctrl+G unfocus]"
    } else {
        ""
    };
    let title = format!(
        " {} · {} · {} · [{}]{} ",
        sess.record.name,
        sess.record.tool,
        sess.record.directory,
        sess.analysis.state.as_str(),
        focus_tag
    );
    let border_style = if app.preview_focused {
        Style::default().fg(Color::Green)
    } else {
        Style::default()
    };
    let p = if sess.alive {
        let raw = sess.styled_screen.trim_end_matches('\n');
        let line_count = raw.lines().count() as u16;
        let scroll_y = line_count.saturating_sub(inner_h);
        let styled_text = crate::ansi::parse_ansi_text(raw);
        Paragraph::new(styled_text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style)
                    .title(title),
            )
            .scroll((scroll_y, 0))
            .wrap(Wrap { trim: false })
    } else {
        Paragraph::new("Session has exited. Press [s] to restart or [x] to remove.")
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border_style)
                    .title(title),
            )
            .wrap(Wrap { trim: false })
    };
    f.render_widget(p, area);
}

fn forward_key_to_control(
    ctrl: &mut TmuxControlSender,
    session_name: &str,
    key: KeyEvent,
) -> Result<()> {
    let key_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                ctrl.send_key(session_name, "S-Enter")?;
            } else {
                ctrl.send_key(session_name, "Enter")?;
            }
        }
        KeyCode::Backspace => ctrl.send_key(session_name, "BSpace")?,
        KeyCode::Tab => ctrl.send_key(session_name, "Tab")?,
        KeyCode::BackTab => ctrl.send_key(session_name, "BTab")?,
        KeyCode::Esc => ctrl.send_key(session_name, "Escape")?,
        KeyCode::Up => ctrl.send_key(session_name, "Up")?,
        KeyCode::Down => ctrl.send_key(session_name, "Down")?,
        KeyCode::Left => ctrl.send_key(session_name, "Left")?,
        KeyCode::Right => ctrl.send_key(session_name, "Right")?,
        KeyCode::Home => ctrl.send_key(session_name, "Home")?,
        KeyCode::End => ctrl.send_key(session_name, "End")?,
        KeyCode::PageUp => ctrl.send_key(session_name, "PageUp")?,
        KeyCode::PageDown => ctrl.send_key(session_name, "PageDown")?,
        KeyCode::Delete => ctrl.send_key(session_name, "DC")?,
        KeyCode::Char(c) if key_ctrl => {
            let combo = format!("C-{}", c.to_ascii_lowercase());
            ctrl.send_key(session_name, &combo)?;
        }
        KeyCode::Char(c) => ctrl.send_literal_char(session_name, c)?,
        _ => {}
    }
    Ok(())
}

fn forward_key_to_tmux(tmux: &TmuxDriver, session_name: &str, key: KeyEvent) -> Result<()> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                tmux.send_key(session_name, "S-Enter")?;
            } else {
                tmux.send_key(session_name, "Enter")?;
            }
        }
        KeyCode::Backspace => tmux.send_key(session_name, "BSpace")?,
        KeyCode::Tab => tmux.send_key(session_name, "Tab")?,
        KeyCode::BackTab => tmux.send_key(session_name, "BTab")?,
        KeyCode::Esc => tmux.send_key(session_name, "Escape")?,
        KeyCode::Up => tmux.send_key(session_name, "Up")?,
        KeyCode::Down => tmux.send_key(session_name, "Down")?,
        KeyCode::Left => tmux.send_key(session_name, "Left")?,
        KeyCode::Right => tmux.send_key(session_name, "Right")?,
        KeyCode::Home => tmux.send_key(session_name, "Home")?,
        KeyCode::End => tmux.send_key(session_name, "End")?,
        KeyCode::PageUp => tmux.send_key(session_name, "PageUp")?,
        KeyCode::PageDown => tmux.send_key(session_name, "PageDown")?,
        KeyCode::Delete => tmux.send_key(session_name, "DC")?,
        KeyCode::Char(c) if ctrl => {
            let combo = format!("C-{}", c.to_ascii_lowercase());
            tmux.send_key(session_name, &combo)?;
        }
        KeyCode::Char(c) => tmux.send_literal_char(session_name, c)?,
        _ => {}
    }
    Ok(())
}

fn draw_inbox_panel(f: &mut Frame, app: &mut App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);

    app.inbox_list_area = chunks[0];

    let items: Vec<ListItem> = if app.inbox.items.is_empty() {
        vec![ListItem::new(Span::styled(
            " Inbox is clear — no agents waiting on decisions.",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        app.inbox
            .items
            .iter()
            .map(|it| {
                let badge_color = match it.kind {
                    InboxKind::ChoiceCard => Color::Magenta,
                    InboxKind::RateLimit => Color::Red,
                    InboxKind::ErrorAlert => Color::Red,
                    InboxKind::TaskDone => Color::Green,
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        format!(" [{}] ", it.kind.badge()),
                        Style::default().fg(badge_color).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("{} {} — {}", it.icon, it.session_name, it.title)),
                ]))
            })
            .collect()
    };

    let mut state = ListState::default();
    if !app.inbox.items.is_empty() {
        state.select(Some(app.selected_inbox));
    }

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Mira Inbox — Collected Agent Events "),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(48, 36, 62))
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(list, chunks[0], &mut state);

    // Detail Choice Card panel
    if let Some(item) = app.inbox.items.get(app.selected_inbox) {
        let mut lines = vec![
            Line::from(vec![
                Span::styled("Agent: ", Style::default().fg(Color::DarkGray)),
                Span::styled(
                    format!("{} {} ({})", item.icon, item.session_name, item.tool),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled("Title: ", Style::default().fg(Color::DarkGray)),
                Span::raw(&item.title),
            ]),
            Line::from(""),
        ];

        if let Some(card) = &item.choice_card {
            lines.push(Span::styled(
                "Choice Card (press 1..9 or Enter to respond):",
                Style::default().fg(Color::Cyan),
            ).into());
            for (idx, opt) in card.options.iter().enumerate() {
                let prefix = if opt.selected { "❯" } else { " " };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  [{}] {prefix} ", idx + 1),
                        Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(&opt.label),
                ]));
            }
        } else if !item.body.is_empty() {
            lines.push(Line::from(item.body.clone()));
        }

        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Actions: [1-9] choose  [r] reply  [f] focus/attach  [d] dismiss",
            Style::default().fg(Color::DarkGray),
        )));

        let detail = Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title(" Choice Card "))
            .wrap(Wrap { trim: false });
        f.render_widget(detail, chunks[1]);
    } else {
        let empty = Paragraph::new(" Select an inbox card to inspect or act.")
            .block(Block::default().borders(Borders::ALL).title(" Choice Card "))
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(empty, chunks[1]);
    }
}

fn draw_spawn_modal(
    f: &mut Frame,
    app: &App,
    cli_index: usize,
    dir_input: &str,
    project_name: &str,
) {
    let area = centered_rect(60, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default().borders(Borders::ALL).title(format!(
        " Spawn Agent in [{project_name}] (Enter to launch, Esc to cancel) "
    ));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(3)])
        .split(inner);

    let clis = app.registry.list();
    let items: Vec<ListItem> = clis
        .iter()
        .map(|c| {
            let avail = if c.installed {
                Span::styled("installed", Style::default().fg(Color::Green))
            } else {
                Span::styled("not found", Style::default().fg(Color::DarkGray))
            };
            ListItem::new(Line::from(vec![
                Span::raw(format!(" {} {} ({}) — ", c.icon, c.label, c.command)),
                avail,
            ]))
        })
        .collect();

    let mut state = ListState::default();
    state.select(Some(cli_index));
    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(40, 48, 68))
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(list, chunks[0], &mut state);

    let dir_box = Paragraph::new(dir_input)
        .block(Block::default().borders(Borders::ALL).title(" Working Directory "));
    f.render_widget(dir_box, chunks[1]);
}

fn draw_new_project_modal(
    f: &mut Frame,
    create_new_dir: bool,
    active_field: usize,
    dir_input: &str,
    name_input: &str,
    dir_suggestions: &[String],
    suggestion_idx: usize,
) -> (Rect, Rect) {
    let area = centered_rect(66, 68, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" New Project (Tab: complete dir, Ctrl+T/click: toggle mode, Enter: create) ");
    let inner = block.inner(area);
    f.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(inner);

    let mode_text = if create_new_dir {
        " Mode: [Create New Folder]  (Ctrl+T or click here to switch)"
    } else {
        " Mode: [Existing Folder]    (Ctrl+T or click here to switch)"
    };
    let mode_box = Paragraph::new(mode_text)
        .style(Style::default().fg(Color::Cyan))
        .block(Block::default().borders(Borders::ALL).title(" Folder Mode "));
    f.render_widget(mode_box, chunks[0]);

    let dir_style = if active_field == 0 {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    let dir_box = Paragraph::new(dir_input).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(dir_style)
            .title(" Folder Path (supports ~ and Tab autocomplete) "),
    );
    f.render_widget(dir_box, chunks[1]);

    // Matching folders dropdown list
    let sugg_items: Vec<ListItem> = if dir_suggestions.is_empty() {
        vec![ListItem::new(Span::styled(
            " (no matching subdirectories)",
            Style::default().fg(Color::DarkGray),
        ))]
    } else {
        dir_suggestions
            .iter()
            .map(|s| ListItem::new(format!(" 󰉋 {s}")))
            .collect()
    };
    let mut sugg_state = ListState::default();
    if !dir_suggestions.is_empty() {
        sugg_state.select(Some(suggestion_idx.min(dir_suggestions.len() - 1)));
    }
    let sugg_list = List::new(sugg_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Matching Folders (↑↓ select, Tab/click fill) "),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(40, 48, 68))
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(sugg_list, chunks[2], &mut sugg_state);

    let name_style = if active_field == 1 {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    let name_display = if name_input.is_empty() {
        "(auto from folder name)"
    } else {
        name_input
    };
    let name_box = Paragraph::new(name_display).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(name_style)
            .title(" Project Name "),
    );
    f.render_widget(name_box, chunks[3]);

    (chunks[0], chunks[2])
}

fn expand_tilde(input: &str) -> String {
    if input == "~" || input.starts_with("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return if input == "~" {
                home
            } else {
                format!("{home}{}", &input[1..])
            };
        }
    }
    input.to_string()
}

fn complete_dirs(raw_input: &str) -> Vec<String> {
    let expanded = expand_tilde(raw_input.trim());
    if expanded.is_empty() {
        return Vec::new();
    }
    let (parent_str, prefix) = if expanded.ends_with('/') {
        (expanded.as_str(), "")
    } else if let Some(idx) = expanded.rfind('/') {
        (&expanded[..=idx], &expanded[idx + 1..])
    } else {
        (".", expanded.as_str())
    };

    let parent = std::path::Path::new(parent_str);
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let prefix_lower = prefix.to_lowercase();
    let show_hidden = prefix.starts_with('.');

    let mut matches: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let file_type = e.file_type().ok()?;
            if !file_type.is_dir() {
                return None;
            }
            let name = e.file_name().to_str()?.to_string();
            if !show_hidden && name.starts_with('.') {
                return None;
            }
            if !name.to_lowercase().starts_with(&prefix_lower) {
                return None;
            }
            let full = if parent_str == "." && !raw_input.contains('/') {
                format!("{name}/")
            } else if parent_str.ends_with('/') {
                format!("{parent_str}{name}/")
            } else {
                format!("{parent_str}/{name}/")
            };
            Some(full)
        })
        .collect();

    matches.sort();
    matches.truncate(12);
    matches
}

fn draw_reply_modal(f: &mut Frame, target_name: &str, input: &str) {
    let area = centered_rect(60, 22, f.area());
    f.render_widget(Clear, area);
    let p = Paragraph::new(input)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" Quick Reply to {target_name} (Enter to send, Esc to cancel) ")),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(p, area);
}

fn context_menu_rect(x: u16, y: u16, w: u16, h: u16, bounds: Rect) -> Rect {
    let w = w.min(bounds.width);
    let h = h.min(bounds.height);
    let clamped_x = x.min(bounds.width.saturating_sub(w));
    let clamped_y = y.min(bounds.height.saturating_sub(h));
    Rect::new(clamped_x, clamped_y, w, h)
}

fn draw_project_menu(f: &mut Frame, area: Rect, selected: usize) {
    f.render_widget(Clear, area);
    let items = vec![
        ListItem::new(" 1. New Session"),
        ListItem::new(" 2. Rename Project"),
        ListItem::new(" 3. Delete Project"),
    ];
    let mut state = ListState::default();
    state.select(Some(selected));
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Project ")
                .border_style(Style::default().fg(Color::Yellow)),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(48, 60, 88))
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(list, area, &mut state);
}

fn draw_rename_project_modal(f: &mut Frame, input: &str) {
    let area = centered_rect(50, 18, f.area());
    f.render_widget(Clear, area);
    let p = Paragraph::new(input).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Rename Project (Enter to save, Esc to cancel) "),
    );
    f.render_widget(p, area);
}

fn draw_context_menu(f: &mut Frame, area: Rect, selected: usize) {
    f.render_widget(Clear, area);
    let items = vec![
        ListItem::new(" 1. Rename"),
        ListItem::new(" 2. Restart"),
        ListItem::new(" 3. Kill"),
        ListItem::new(" 4. Remove"),
    ];
    let mut state = ListState::default();
    state.select(Some(selected));
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Session ")
                .border_style(Style::default().fg(Color::Cyan)),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(48, 60, 88))
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(list, area, &mut state);
}

fn draw_rename_modal(f: &mut Frame, input: &str) {
    let area = centered_rect(50, 18, f.area());
    f.render_widget(Clear, area);
    let p = Paragraph::new(input).block(
        Block::default()
            .borders(Borders::ALL)
            .title(" Rename Session (Enter to save, Esc to cancel) "),
    );
    f.render_widget(p, area);
}

fn draw_help_modal(f: &mut Frame) {
    let area = centered_rect(62, 55, f.area());
    f.render_widget(Clear, area);
    let text = vec![
        Line::from("Keybindings:"),
        Line::from("  p            New Project (from existing or new folder)"),
        Line::from("  n            Spawn new agent session (inside selected project)"),
        Line::from("  Space        Expand / collapse project"),
        Line::from("  e / F2       Rename selected session"),
        Line::from("  s            Restart selected session (works on dead sessions too)"),
        Line::from("  K            Kill agent process (keeps session row)"),
        Line::from("  x / Del      Remove session completely"),
        Line::from("  Right-Click  Open session/project context menu"),
        Line::from("  [ / ]        Resize left/right split (or drag divider with mouse)"),
        Line::from("  Tab / 1 / 2  Switch between Preview and Mira Inbox"),
        Line::from("  j / k / ↑ / ↓Navigate sessions or inbox cards"),
        Line::from("  Enter / a / fAttach to selected agent's tmux pane (Ctrl-b d to return)"),
        Line::from("  1..9         Trigger Choice Card option directly from Mira Inbox"),
        Line::from("  r            Quick reply to selected agent"),
        Line::from("  d / x        Dismiss inbox card or remove session"),
        Line::from("  q            Quit"),
    ];
    let p = Paragraph::new(text).block(Block::default().borders(Borders::ALL).title(" Help "));
    f.render_widget(p, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_existing_subdirectories() {
        let base = std::env::temp_dir().join("amrs_dir_complete_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("alpha")).unwrap();
        std::fs::create_dir_all(base.join("alpine")).unwrap();
        std::fs::create_dir_all(base.join("beta")).unwrap();

        let prefix = format!("{}/al", base.to_string_lossy());
        let matches = complete_dirs(&prefix);
        assert_eq!(matches.len(), 2);
        assert!(matches[0].ends_with("alpha/"));
        assert!(matches[1].ends_with("alpine/"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
