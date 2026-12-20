use std::collections::HashMap;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fc_core::{
    Anchor, ArchivedTurn, EntryKind, EntryStatus, Layer, SessionMetadata, SessionSearchHit,
    redact_secrets,
};
use serde::Serialize;

use crate::runtime::{AppRuntime, CliError};
use crate::ui::model::{
    DependentEdge, EntryNode, EntryTaskRef, FrontierBucket, InspectorData, InspectorSource,
    InspectorTab, JumpTarget, RuntimeInspectorSource, TaskEdge, TaskNode, redact_archived_turn,
    redact_entry, redact_session_meta, redact_task,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Search,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatusFilter {
    ActiveOnly,
    AllStatuses,
}

impl EntryStatusFilter {
    pub const fn toggle(self) -> Self {
        match self {
            Self::ActiveOnly => Self::AllStatuses,
            Self::AllStatuses => Self::ActiveOnly,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ActiveOnly => "active",
            Self::AllStatuses => "all(+superseded/withdrawn)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKindFilter {
    All,
    Fact,
    Decision,
    Rule,
}

impl EntryKindFilter {
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Fact,
            Self::Fact => Self::Decision,
            Self::Decision => Self::Rule,
            Self::Rule => Self::All,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Fact => "fact",
            Self::Decision => "decision",
            Self::Rule => "rule",
        }
    }

    pub fn matches(self, kind: EntryKind) -> bool {
        match self {
            Self::All => true,
            Self::Fact => kind == EntryKind::Fact,
            Self::Decision => kind == EntryKind::Decision,
            Self::Rule => kind == EntryKind::Rule,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryAttentionFilter {
    All,
    DriftedOrOpen,
    DriftedOnly,
    OpenDecisionOnly,
}

impl EntryAttentionFilter {
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::DriftedOrOpen,
            Self::DriftedOrOpen => Self::DriftedOnly,
            Self::DriftedOnly => Self::OpenDecisionOnly,
            Self::OpenDecisionOnly => Self::All,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::DriftedOrOpen => "drifted|open_decision",
            Self::DriftedOnly => "drifted",
            Self::OpenDecisionOnly => "open_decision",
        }
    }

    pub const fn matches(self, node: &EntryNode) -> bool {
        match self {
            Self::All => true,
            Self::DriftedOrOpen => node.has_drifted_anchor || node.entry.open_decision,
            Self::DriftedOnly => node.has_drifted_anchor,
            Self::OpenDecisionOnly => node.entry.open_decision,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatusFilter {
    All,
    Actionable,
    Stale,
    Blocked,
    Ready,
    InProgress,
    Done,
}

impl TaskStatusFilter {
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Actionable,
            Self::Actionable => Self::Stale,
            Self::Stale => Self::Blocked,
            Self::Blocked => Self::Ready,
            Self::Ready => Self::InProgress,
            Self::InProgress => Self::Done,
            Self::Done => Self::All,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Actionable => "actionable",
            Self::Stale => "stale",
            Self::Blocked => "blocked",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::Done => "done",
        }
    }

    pub const fn matches(self, bucket: FrontierBucket) -> bool {
        match self {
            Self::All => true,
            Self::Actionable => bucket.is_actionable(),
            Self::Stale => matches!(bucket, FrontierBucket::Stale),
            Self::Blocked => bucket.is_blocked_any(),
            Self::Ready => matches!(bucket, FrontierBucket::Ready),
            Self::InProgress => matches!(bucket, FrontierBucket::InProgress),
            Self::Done => matches!(bucket, FrontierBucket::Done),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionRow {
    Session(SessionMetadata),
    SearchHit {
        hit: SessionSearchHit,
        meta: Option<SessionMetadata>,
    },
}

impl SessionRow {
    pub fn session_id(&self) -> &str {
        match self {
            Self::Session(m) => &m.session_id,
            Self::SearchHit { hit, .. } => &hit.session_id,
        }
    }

    pub fn matched_turn(&self) -> Option<usize> {
        match self {
            Self::Session(_) => None,
            Self::SearchHit { hit, .. } => Some(hit.turn_index),
        }
    }

    pub fn metadata(&self) -> Option<&SessionMetadata> {
        match self {
            Self::Session(m) => Some(m),
            Self::SearchHit { meta, .. } => meta.as_ref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Breadcrumb {
    Entry(String),
    Task(String),
}

pub struct InspectorApp {
    source: Box<dyn InspectorSource>,
    pub data: InspectorData,
    pub active_tab: InspectorTab,
    pub input_mode: InputMode,
    pub search_query: String,

    pub entry_status_filter: EntryStatusFilter,
    pub entry_kind_filter: EntryKindFilter,
    pub entry_attention_filter: EntryAttentionFilter,
    pub task_status_filter: TaskStatusFilter,
    pub session_harness_filter: Option<String>,

    pub entry_selected: usize,
    pub task_selected: usize,
    pub task_selected_edge: usize,
    pub session_selected: usize,

    pub detail_scroll: u16,
    pub should_quit: bool,
    pub status_notice: Option<String>,

    session_rows: Vec<SessionRow>,
    loaded_turns_session_id: Option<String>,
    pub loaded_turns: Vec<ArchivedTurn>,
    pub highlighted_turn: Option<usize>,
    jump_history: Vec<Breadcrumb>,
}

impl InspectorApp {
    pub fn open(
        cwd: PathBuf,
        initial_tab: Option<InspectorTab>,
        initial_filter: Option<String>,
    ) -> Result<Self, CliError> {
        let rt = AppRuntime::open(&cwd)?;
        Self::from_runtime(cwd, rt, initial_tab, initial_filter)
    }

    pub fn from_runtime(
        cwd: PathBuf,
        rt: AppRuntime,
        initial_tab: Option<InspectorTab>,
        initial_filter: Option<String>,
    ) -> Result<Self, CliError> {
        let data = InspectorData::load(&rt)?;
        let source = Box::new(RuntimeInspectorSource::new(cwd, rt));
        Self::with_source(source, data, initial_tab, initial_filter)
    }

    pub fn with_source(
        source: Box<dyn InspectorSource>,
        data: InspectorData,
        initial_tab: Option<InspectorTab>,
        initial_filter: Option<String>,
    ) -> Result<Self, CliError> {
        let default_tab = if data.enabled_layers.contains(&Layer::Tasks) {
            InspectorTab::Tasks
        } else {
            InspectorTab::Entries
        };
        let active_tab = initial_tab.unwrap_or(default_tab);
        let search_query = initial_filter
            .map_or_default(|s| s.trim().to_string());

        let mut app = Self {
            source,
            data,
            active_tab,
            input_mode: InputMode::Normal,
            search_query,
            entry_status_filter: EntryStatusFilter::ActiveOnly,
            entry_kind_filter: EntryKindFilter::All,
            entry_attention_filter: EntryAttentionFilter::All,
            task_status_filter: TaskStatusFilter::All,
            session_harness_filter: None,
            entry_selected: 0,
            task_selected: 0,
            task_selected_edge: 0,
            session_selected: 0,
            detail_scroll: 0,
            should_quit: false,
            status_notice: None,
            session_rows: Vec::new(),
            loaded_turns_session_id: None,
            loaded_turns: Vec::new(),
            highlighted_turn: None,
            jump_history: Vec::new(),
        };

        app.clamp_selections();
        app.sync_task_default_edge();
        app.refresh_sessions_view()?;
        Ok(app)
    }

    pub fn filtered_entry_indices(&self) -> Vec<usize> {
        let tokens = query_tokens(&self.search_query);
        self.data
            .entries
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                if self.entry_status_filter == EntryStatusFilter::ActiveOnly
                    && node.entry.status != EntryStatus::Active
                {
                    return false;
                }
                if !self.entry_kind_filter.matches(node.entry.kind) {
                    return false;
                }
                if !self.entry_attention_filter.matches(node) {
                    return false;
                }
                tokens.iter().all(|tok| entry_matches_token(node, tok))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    pub fn filtered_task_indices(&self) -> Vec<usize> {
        let tokens = query_tokens(&self.search_query);
        self.data
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                if !self.task_status_filter.matches(node.bucket) {
                    return false;
                }
                tokens.iter().all(|tok| task_matches_token(node, tok))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    pub fn session_rows(&self) -> &[SessionRow] {
        &self.session_rows
    }

    pub fn selected_entry(&self) -> Option<&EntryNode> {
        let indices = self.filtered_entry_indices();
        let data_idx = *indices.get(self.entry_selected)?;
        self.data.entries.get(data_idx)
    }

    pub fn selected_task(&self) -> Option<&TaskNode> {
        let indices = self.filtered_task_indices();
        let data_idx = *indices.get(self.task_selected)?;
        self.data.tasks.get(data_idx)
    }

    pub fn selected_session_row(&self) -> Option<&SessionRow> {
        self.session_rows.get(self.session_selected)
    }

    pub fn selected_session_meta(&self) -> Option<SessionMetadata> {
        let row = self.selected_session_row()?;
        if let Some(meta) = row.metadata() {
            return Some(meta.clone());
        }
        let sid = row.session_id();
        self.data
            .sessions
            .iter()
            .find(|m| m.session_id == sid)
            .cloned()
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Result<(), CliError> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            #[allow(clippy::wildcard_enum_match_arm)]
            match key.code {
                KeyCode::Char('c') => {
                    self.should_quit = true;
                    return Ok(());
                }
                KeyCode::Char('d') => {
                    self.scroll_detail_down(8);
                    return Ok(());
                }
                KeyCode::Char('u') => {
                    self.scroll_detail_up(8);
                    return Ok(());
                }
                _ => {}
            }
        }

        match self.input_mode {
            InputMode::Search => self.handle_search_key(key),
            InputMode::Normal => self.handle_normal_key(key),
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Result<(), CliError> {
        #[allow(clippy::wildcard_enum_match_arm)]
        match key.code {
            KeyCode::Esc => {
                self.search_query.clear();
                self.input_mode = InputMode::Normal;
                self.on_filter_changed()?;
            }
            KeyCode::Enter => {
                self.input_mode = InputMode::Normal;
            }
            KeyCode::Backspace => {
                self.search_query.pop();
                self.on_filter_changed()?;
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_query.clear();
                self.on_filter_changed()?;
            }
            KeyCode::Char(ch)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.search_query.push(ch);
                self.on_filter_changed()?;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_normal_key(&mut self, key: KeyEvent) -> Result<(), CliError> {
        self.status_notice = None;

        #[allow(clippy::wildcard_enum_match_arm)]
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
            }
            KeyCode::Char('1') => {
                self.switch_tab(InspectorTab::Entries)?;
            }
            KeyCode::Char('2') => {
                self.switch_tab(InspectorTab::Tasks)?;
            }
            KeyCode::Char('3') => {
                self.switch_tab(InspectorTab::Sessions)?;
            }
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.switch_tab(self.active_tab.next())?;
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.switch_tab(self.active_tab.prev())?;
            }
            KeyCode::Char('/') => {
                self.input_mode = InputMode::Search;
            }
            KeyCode::Esc => {
                if !self.search_query.is_empty() {
                    self.search_query.clear();
                    self.on_filter_changed()?;
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.move_selection_down()?;
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.move_selection_up()?;
            }
            KeyCode::Home => {
                self.move_selection_home()?;
            }
            KeyCode::End => {
                self.move_selection_end()?;
            }
            KeyCode::PageDown | KeyCode::Char('J') => {
                self.scroll_detail_down(8);
            }
            KeyCode::PageUp | KeyCode::Char('K' | 'u') => {
                self.scroll_detail_up(8);
            }
            KeyCode::Char('f') => {
                self.cycle_primary_facet()?;
            }
            KeyCode::Char('s') => {
                self.cycle_status_facet()?;
            }
            KeyCode::Char('a') => {
                if self.active_tab == InspectorTab::Entries {
                    self.entry_status_filter = self.entry_status_filter.toggle();
                    self.entry_selected = 0;
                    self.detail_scroll = 0;
                }
            }
            KeyCode::Char('d') => {
                if self.active_tab == InspectorTab::Entries {
                    self.entry_attention_filter = self.entry_attention_filter.next();
                    self.entry_selected = 0;
                    self.detail_scroll = 0;
                } else {
                    self.scroll_detail_down(8);
                }
            }
            KeyCode::Char('e' | ']') => {
                self.cycle_selected_edge(true);
            }
            KeyCode::Char('[') => {
                self.cycle_selected_edge(false);
            }
            KeyCode::Enter | KeyCode::Char('g') => {
                self.jump_active_edge()?;
            }
            KeyCode::Backspace => {
                self.jump_back()?;
            }
            KeyCode::Char('r') => {
                self.reload()?;
            }
            _ => {}
        }
        Ok(())
    }

    pub fn reload(&mut self) -> Result<(), CliError> {
        let prev_entry_id = self.selected_entry().map(|e| e.entry.id.clone());
        let prev_task_id = self.selected_task().map(|t| t.record.id.clone());
        let prev_session_id = self
            .selected_session_row()
            .map(|r| r.session_id().to_string());

        self.data = self.source.reload()?;
        self.loaded_turns_session_id = None;

        if let Some(ref h) = self.session_harness_filter
            && !self.data.harnesses.contains(h)
        {
            self.session_harness_filter = None;
        }

        if let Some(eid) = prev_entry_id {
            let filtered = self.filtered_entry_indices();
            if let Some(pos) = filtered.iter().position(|&idx| {
                self.data
                    .entries
                    .get(idx)
                    .is_some_and(|e| e.entry.id == eid)
            }) {
                self.entry_selected = pos;
            }
        }
        if let Some(tid) = prev_task_id {
            let filtered = self.filtered_task_indices();
            if let Some(pos) = filtered
                .iter()
                .position(|&idx| self.data.tasks.get(idx).is_some_and(|t| t.record.id == tid))
            {
                self.task_selected = pos;
            }
        }

        self.clamp_selections();
        self.sync_task_default_edge();
        self.refresh_sessions_view()?;

        if let Some(sid) = prev_session_id
            && let Some(pos) = self.session_rows.iter().position(|r| r.session_id() == sid)
        {
            self.session_selected = pos;
            self.ensure_selected_session_turns()?;
        }

        self.status_notice = Some("Reloaded store and session archive".to_string());
        Ok(())
    }

    fn switch_tab(&mut self, tab: InspectorTab) -> Result<(), CliError> {
        if self.active_tab != tab {
            self.active_tab = tab;
            self.detail_scroll = 0;
            self.clamp_selections();
            if tab == InspectorTab::Sessions {
                self.ensure_selected_session_turns()?;
            }
        }
        Ok(())
    }

    fn on_filter_changed(&mut self) -> Result<(), CliError> {
        self.entry_selected = 0;
        self.task_selected = 0;
        self.session_selected = 0;
        self.detail_scroll = 0;
        self.clamp_selections();
        self.sync_task_default_edge();
        self.refresh_sessions_view()?;
        Ok(())
    }

    fn move_selection_down(&mut self) -> Result<(), CliError> {
        match self.active_tab {
            InspectorTab::Entries => {
                let len = self.filtered_entry_indices().len();
                if len > 0 && self.entry_selected + 1 < len {
                    self.entry_selected += 1;
                    self.detail_scroll = 0;
                }
            }
            InspectorTab::Tasks => {
                let len = self.filtered_task_indices().len();
                if len > 0 && self.task_selected + 1 < len {
                    self.task_selected += 1;
                    self.detail_scroll = 0;
                    self.sync_task_default_edge();
                }
            }
            InspectorTab::Sessions => {
                let len = self.session_rows.len();
                if len > 0 && self.session_selected + 1 < len {
                    self.session_selected += 1;
                    self.detail_scroll = 0;
                    self.highlighted_turn = self
                        .selected_session_row()
                        .and_then(SessionRow::matched_turn);
                    self.ensure_selected_session_turns()?;
                }
            }
        }
        Ok(())
    }

    fn move_selection_up(&mut self) -> Result<(), CliError> {
        match self.active_tab {
            InspectorTab::Entries => {
                if self.entry_selected > 0 {
                    self.entry_selected -= 1;
                    self.detail_scroll = 0;
                }
            }
            InspectorTab::Tasks => {
                if self.task_selected > 0 {
                    self.task_selected -= 1;
                    self.detail_scroll = 0;
                    self.sync_task_default_edge();
                }
            }
            InspectorTab::Sessions => {
                if self.session_selected > 0 {
                    self.session_selected -= 1;
                    self.detail_scroll = 0;
                    self.highlighted_turn = self
                        .selected_session_row()
                        .and_then(SessionRow::matched_turn);
                    self.ensure_selected_session_turns()?;
                }
            }
        }
        Ok(())
    }

    fn move_selection_home(&mut self) -> Result<(), CliError> {
        self.detail_scroll = 0;
        match self.active_tab {
            InspectorTab::Entries => self.entry_selected = 0,
            InspectorTab::Tasks => {
                self.task_selected = 0;
                self.sync_task_default_edge();
            }
            InspectorTab::Sessions => {
                self.session_selected = 0;
                self.highlighted_turn = self
                    .selected_session_row()
                    .and_then(SessionRow::matched_turn);
                self.ensure_selected_session_turns()?;
            }
        }
        Ok(())
    }

    fn move_selection_end(&mut self) -> Result<(), CliError> {
        self.detail_scroll = 0;
        match self.active_tab {
            InspectorTab::Entries => {
                let len = self.filtered_entry_indices().len();
                self.entry_selected = len.saturating_sub(1);
            }
            InspectorTab::Tasks => {
                let len = self.filtered_task_indices().len();
                self.task_selected = len.saturating_sub(1);
                self.sync_task_default_edge();
            }
            InspectorTab::Sessions => {
                let len = self.session_rows.len();
                self.session_selected = len.saturating_sub(1);
                self.highlighted_turn = self
                    .selected_session_row()
                    .and_then(SessionRow::matched_turn);
                self.ensure_selected_session_turns()?;
            }
        }
        Ok(())
    }

    fn scroll_detail_down(&mut self, delta: u16) {
        self.detail_scroll = self.detail_scroll.saturating_add(delta);
    }

    fn scroll_detail_up(&mut self, delta: u16) {
        self.detail_scroll = self.detail_scroll.saturating_sub(delta);
    }

    fn cycle_primary_facet(&mut self) -> Result<(), CliError> {
        self.detail_scroll = 0;
        match self.active_tab {
            InspectorTab::Entries => {
                self.entry_kind_filter = self.entry_kind_filter.next();
                self.entry_selected = 0;
            }
            InspectorTab::Tasks => {
                self.task_status_filter = self.task_status_filter.next();
                self.task_selected = 0;
                self.sync_task_default_edge();
            }
            InspectorTab::Sessions => {
                self.cycle_session_harness()?;
            }
        }
        Ok(())
    }

    fn cycle_status_facet(&mut self) -> Result<(), CliError> {
        self.detail_scroll = 0;
        match self.active_tab {
            InspectorTab::Entries => {
                self.entry_status_filter = self.entry_status_filter.toggle();
                self.entry_selected = 0;
            }
            InspectorTab::Tasks => {
                self.task_status_filter = self.task_status_filter.next();
                self.task_selected = 0;
                self.sync_task_default_edge();
            }
            InspectorTab::Sessions => {
                self.cycle_session_harness()?;
            }
        }
        Ok(())
    }

    fn cycle_session_harness(&mut self) -> Result<(), CliError> {
        if self.data.harnesses.is_empty() {
            self.session_harness_filter = None;
            return Ok(());
        }
        self.session_harness_filter = match self.session_harness_filter.as_deref() {
            None => self.data.harnesses.first().cloned(),
            Some(curr) => {
                let next_idx = self
                    .data
                    .harnesses
                    .iter()
                    .position(|h| h == curr)
                    .map_or(0, |i| i + 1);
                self.data.harnesses.get(next_idx).cloned()
            }
        };
        self.session_selected = 0;
        self.refresh_sessions_view()
    }

    fn cycle_selected_edge(&mut self, forward: bool) {
        if self.active_tab != InspectorTab::Tasks {
            return;
        }
        let Some(task) = self.selected_task() else {
            return;
        };
        let count = task.navigable_targets().len();
        if count == 0 {
            self.task_selected_edge = 0;
            return;
        }
        if forward {
            self.task_selected_edge = (self.task_selected_edge + 1) % count;
        } else if self.task_selected_edge == 0 {
            self.task_selected_edge = count - 1;
        } else {
            self.task_selected_edge -= 1;
        }
    }

    fn jump_active_edge(&mut self) -> Result<(), CliError> {
        match self.active_tab {
            InspectorTab::Tasks => {
                let Some(task) = self.selected_task() else {
                    return Ok(());
                };
                let targets = task.navigable_targets();
                if targets.is_empty() {
                    self.status_notice = Some("Selected task has no linked DAG edges".to_string());
                    return Ok(());
                }
                let idx = self.task_selected_edge.min(targets.len() - 1);
                let Some((_, _, target)) = targets.get(idx).cloned() else {
                    return Ok(());
                };
                let from_id = task.record.id.clone();
                self.jump_history.push(Breadcrumb::Task(from_id));
                self.navigate_to_target(target)?;
            }
            InspectorTab::Entries => {
                let Some(entry_node) = self.selected_entry() else {
                    return Ok(());
                };
                let from_id = entry_node.entry.id.clone();
                if let Some(first_task) = entry_node.referenced_by_tasks.first() {
                    let target_task_id = first_task.task_id.clone();
                    self.jump_history.push(Breadcrumb::Entry(from_id));
                    self.navigate_to_target(JumpTarget::Task { id: target_task_id })?;
                } else if let Some(ref sup_id) = entry_node.entry.supersedes_id {
                    let target_entry_id = sup_id.clone();
                    self.jump_history.push(Breadcrumb::Entry(from_id));
                    self.navigate_to_target(JumpTarget::Entry {
                        id: target_entry_id,
                    })?;
                }
            }
            InspectorTab::Sessions => {}
        }
        Ok(())
    }

    fn jump_back(&mut self) -> Result<(), CliError> {
        let Some(crumb) = self.jump_history.pop() else {
            return Ok(());
        };
        match crumb {
            Breadcrumb::Entry(id) => self.navigate_to_target(JumpTarget::Entry { id }),
            Breadcrumb::Task(id) => self.navigate_to_target(JumpTarget::Task { id }),
        }
    }

    fn navigate_to_target(&mut self, target: JumpTarget) -> Result<(), CliError> {
        match target {
            JumpTarget::Entry { id } => {
                let Some(global_idx) = self.data.entries.iter().position(|e| e.entry.id == id)
                else {
                    self.status_notice = Some(format!("Entry '{id}' not found in store"));
                    return Ok(());
                };

                if !self.filtered_entry_indices().contains(&global_idx) {
                    if let Some(node) = self.data.entries.get(global_idx)
                        && node.entry.status != EntryStatus::Active
                    {
                        self.entry_status_filter = EntryStatusFilter::AllStatuses;
                    }
                    if !self.filtered_entry_indices().contains(&global_idx) {
                        self.entry_kind_filter = EntryKindFilter::All;
                        self.entry_attention_filter = EntryAttentionFilter::All;
                    }
                    if !self.filtered_entry_indices().contains(&global_idx) {
                        self.search_query.clear();
                        self.refresh_sessions_view()?;
                    }
                }

                self.active_tab = InspectorTab::Entries;
                self.detail_scroll = 0;
                if let Some(pos) = self
                    .filtered_entry_indices()
                    .iter()
                    .position(|&i| i == global_idx)
                {
                    self.entry_selected = pos;
                }
                self.status_notice =
                    Some(format!("Jumped to L1 entry '{id}' (Backspace to return)"));
            }
            JumpTarget::Task { id } => {
                let Some(global_idx) = self.data.tasks.iter().position(|t| t.record.id == id)
                else {
                    self.status_notice = Some(format!("Task '{id}' not found in store"));
                    return Ok(());
                };

                if !self.filtered_task_indices().contains(&global_idx) {
                    self.task_status_filter = TaskStatusFilter::All;
                    if !self.filtered_task_indices().contains(&global_idx) {
                        self.search_query.clear();
                        self.refresh_sessions_view()?;
                    }
                }

                self.active_tab = InspectorTab::Tasks;
                self.detail_scroll = 0;
                if let Some(pos) = self
                    .filtered_task_indices()
                    .iter()
                    .position(|&i| i == global_idx)
                {
                    self.task_selected = pos;
                    self.sync_task_default_edge();
                }
                self.status_notice = Some(format!("Jumped to task '{id}' (Backspace to return)"));
            }
            JumpTarget::Session {
                session_id,
                turn_index,
            } => {
                self.active_tab = InspectorTab::Sessions;
                self.detail_scroll = 0;
                if !self
                    .session_rows
                    .iter()
                    .any(|r| r.session_id() == session_id)
                {
                    self.session_harness_filter = None;
                    self.search_query.clear();
                    self.refresh_sessions_view()?;
                }
                if let Some(pos) = self
                    .session_rows
                    .iter()
                    .position(|r| r.session_id() == session_id)
                {
                    self.session_selected = pos;
                    self.highlighted_turn = turn_index;
                    self.ensure_selected_session_turns()?;
                    self.status_notice = Some(format!(
                        "Jumped to L2 session '{session_id}' (Backspace to return)"
                    ));
                } else {
                    self.status_notice =
                        Some(format!("Session '{session_id}' not found in archive"));
                }
            }
        }
        Ok(())
    }

    fn clamp_selections(&mut self) {
        let entry_len = self.filtered_entry_indices().len();
        if entry_len == 0 {
            self.entry_selected = 0;
        } else if self.entry_selected >= entry_len {
            self.entry_selected = entry_len - 1;
        }

        let task_len = self.filtered_task_indices().len();
        if task_len == 0 {
            self.task_selected = 0;
        } else if self.task_selected >= task_len {
            self.task_selected = task_len - 1;
        }

        let sess_len = self.session_rows.len();
        if sess_len == 0 {
            self.session_selected = 0;
        } else if self.session_selected >= sess_len {
            self.session_selected = sess_len - 1;
        }
    }

    fn sync_task_default_edge(&mut self) {
        self.task_selected_edge = self.selected_task().map_or(0, TaskNode::default_edge_index);
    }

    fn refresh_sessions_view(&mut self) -> Result<(), CliError> {
        let meta_by_id: HashMap<&str, &SessionMetadata> = self
            .data
            .sessions
            .iter()
            .map(|m| (m.session_id.as_str(), m))
            .collect();

        let trimmed_query = self.search_query.trim();
        let mut rows = Vec::new();

        if trimmed_query.is_empty() {
            for meta in &self.data.sessions {
                if let Some(ref hf) = self.session_harness_filter
                    && !meta.harness.eq_ignore_ascii_case(hf)
                {
                    continue;
                }
                rows.push(SessionRow::Session(meta.clone()));
            }
        } else {
            let hits = self.source.search_sessions(trimmed_query, 50)?;
            for hit in hits {
                let meta = meta_by_id.get(hit.session_id.as_str()).copied().cloned();
                if let Some(ref hf) = self.session_harness_filter
                    && !meta
                        .as_ref()
                        .is_some_and(|m| m.harness.eq_ignore_ascii_case(hf))
                {
                    continue;
                }
                rows.push(SessionRow::SearchHit { hit, meta });
            }

            if rows.is_empty() {
                let tokens = query_tokens(trimmed_query);
                for meta in &self.data.sessions {
                    if let Some(ref hf) = self.session_harness_filter
                        && !meta.harness.eq_ignore_ascii_case(hf)
                    {
                        continue;
                    }
                    if tokens.iter().all(|tok| session_meta_matches(meta, tok)) {
                        rows.push(SessionRow::Session(meta.clone()));
                    }
                }
            }
        }

        self.session_rows = rows;
        if self.session_rows.is_empty() {
            self.session_selected = 0;
            self.loaded_turns_session_id = None;
            self.loaded_turns.clear();
            self.highlighted_turn = None;
        } else {
            if self.session_selected >= self.session_rows.len() {
                self.session_selected = self.session_rows.len() - 1;
            }
            self.highlighted_turn = self
                .selected_session_row()
                .and_then(SessionRow::matched_turn);
            self.ensure_selected_session_turns()?;
        }
        Ok(())
    }

    fn ensure_selected_session_turns(&mut self) -> Result<(), CliError> {
        let Some(row) = self.selected_session_row() else {
            self.loaded_turns_session_id = None;
            self.loaded_turns.clear();
            return Ok(());
        };
        let sid = row.session_id().to_string();
        let max_turns = row
            .metadata()
            .map_or(500, |m| m.turn_count.saturating_add(16));

        if self.loaded_turns_session_id.as_deref() != Some(sid.as_str()) {
            let turns = self.source.read_session_turns(&sid, max_turns)?;
            self.loaded_turns = turns.into_iter().map(redact_archived_turn).collect();
            self.loaded_turns_session_id = Some(sid);
        }
        Ok(())
    }

    pub fn active_filter_chips(&self) -> Vec<String> {
        let mut chips = Vec::new();
        if !self.search_query.is_empty() {
            chips.push(format!("/\"{}\"", redact_secrets(&self.search_query)));
        }
        match self.active_tab {
            InspectorTab::Entries => {
                if self.entry_status_filter != EntryStatusFilter::ActiveOnly {
                    chips.push(format!("status={}", self.entry_status_filter.label()));
                }
                if self.entry_kind_filter != EntryKindFilter::All {
                    chips.push(format!("kind={}", self.entry_kind_filter.label()));
                }
                if self.entry_attention_filter != EntryAttentionFilter::All {
                    chips.push(format!("attn={}", self.entry_attention_filter.label()));
                }
            }
            InspectorTab::Tasks => {
                if self.task_status_filter != TaskStatusFilter::All {
                    chips.push(format!("status={}", self.task_status_filter.label()));
                }
            }
            InspectorTab::Sessions => {
                if let Some(ref h) = self.session_harness_filter {
                    chips.push(format!("harness={h}"));
                }
            }
        }
        chips
    }

    pub fn snapshot_json(&self) -> InspectorSnapshot {
        let entry_indices = self.filtered_entry_indices();
        let task_indices = self.filtered_task_indices();

        let entries: Vec<EntrySummarySnapshot> = entry_indices
            .iter()
            .filter_map(|&idx| self.data.entries.get(idx))
            .map(|n| EntrySummarySnapshot {
                id: n.entry.id.clone(),
                kind: n.entry.kind,
                status: n.entry.status,
                authority: n.entry.authority.as_str().to_string(),
                rule_effect: n.entry.rule_effect.as_str().to_string(),
                title: redact_secrets(&n.entry.title),
                drifted: n.has_drifted_anchor,
                open_decision: n.entry.open_decision,
                tags: n.entry.tags.clone(),
                anchors: n.entry.anchors.iter().map(Anchor::display_spec).collect(),
            })
            .collect();

        let selected_entry = self.selected_entry().map(|n| EntryDetailSnapshot {
            entry: redact_entry(&n.entry),
            drifted: n.has_drifted_anchor,
            referenced_by_tasks: n.referenced_by_tasks.clone(),
        });

        let tasks: Vec<TaskSummarySnapshot> = task_indices
            .iter()
            .filter_map(|&idx| self.data.tasks.get(idx))
            .map(|t| TaskSummarySnapshot {
                id: t.record.id.clone(),
                title: redact_secrets(&t.record.title),
                stored_status: t.stored_status,
                effective_status: t.effective_status,
                bucket: t.bucket,
                badge: t.bucket.badge().to_string(),
                owner: t.record.owner.clone(),
                upstream_requires: t.upstream_requires.clone(),
                upstream_uses: t.upstream_uses.clone(),
                downstream_dependents: t.downstream_dependents.clone(),
            })
            .collect();

        let selected_task = self.selected_task().map(|t| {
            let mut clean = t.clone();
            clean.record = redact_task(&clean.record);
            clean
        });

        let sessions: Vec<SessionRowSnapshot> = self
            .session_rows
            .iter()
            .map(|row| match row {
                SessionRow::Session(m) => SessionRowSnapshot {
                    session_id: m.session_id.clone(),
                    harness: redact_secrets(&m.harness),
                    title: m.title.as_deref().map(redact_secrets),
                    turn_count: m.turn_count,
                    updated_at: m.updated_at.clone(),
                    matched_turn_index: None,
                    snippet: None,
                },
                SessionRow::SearchHit { hit, meta } => SessionRowSnapshot {
                    session_id: hit.session_id.clone(),
                    harness: meta
                        .as_ref()
                        .map_or_else(|| "unknown".to_string(), |m| redact_secrets(&m.harness)),
                    title: meta
                        .as_ref()
                        .and_then(|m| m.title.as_deref())
                        .map(redact_secrets),
                    turn_count: meta.as_ref().map_or(0, |m| m.turn_count),
                    updated_at: meta
                        .as_ref()
                        .map_or_else(String::new, |m| m.updated_at.clone()),
                    matched_turn_index: Some(hit.turn_index),
                    snippet: Some(redact_secrets(&hit.snippet)),
                },
            })
            .collect();

        let selected_session = self
            .selected_session_row()
            .map(|row| SessionDetailSnapshot {
                session_id: row.session_id().to_string(),
                metadata: self.selected_session_meta().map(redact_session_meta),
                highlighted_turn: self.highlighted_turn,
                turns: self
                    .loaded_turns
                    .iter()
                    .cloned()
                    .map(redact_archived_turn)
                    .collect(),
            });

        let mut done_tasks = 0usize;
        let mut canceled_tasks = 0usize;
        for t in &self.data.tasks {
            match t.bucket {
                FrontierBucket::Done => done_tasks += 1,
                FrontierBucket::Canceled => canceled_tasks += 1,
                FrontierBucket::NeedsYou
                | FrontierBucket::Stale
                | FrontierBucket::InProgress
                | FrontierBucket::Ready
                | FrontierBucket::Blocked => {}
            }
        }

        InspectorSnapshot {
            project_id: self.data.project_id.clone(),
            active_tab: self.active_tab,
            filter: redact_secrets(&self.search_query),
            counts: SnapshotCounts {
                entries: self.data.active_entry_count,
                total_entries: self.data.entries.len(),
                drifted_entries: self.data.drifted_entry_count,
                needs_you: self.data.frontier.needs_you.len(),
                stale: self.data.frontier.stale.len(),
                in_progress: self.data.frontier.in_progress.len(),
                ready: self.data.frontier.ready.len(),
                blocked: self.data.frontier.blocked.len(),
                done: done_tasks,
                canceled: canceled_tasks,
                sessions: self.data.sessions.len(),
            },
            active_filters: SnapshotActiveFilters {
                entry_status: self.entry_status_filter,
                entry_kind: self.entry_kind_filter,
                entry_attention: self.entry_attention_filter,
                task_status: self.task_status_filter,
                session_harness: self.session_harness_filter.clone(),
            },
            entries,
            selected_entry,
            tasks,
            selected_task,
            sessions,
            selected_session,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InspectorSnapshot {
    pub project_id: String,
    pub active_tab: InspectorTab,
    pub filter: String,
    pub counts: SnapshotCounts,
    pub active_filters: SnapshotActiveFilters,
    pub entries: Vec<EntrySummarySnapshot>,
    pub selected_entry: Option<EntryDetailSnapshot>,
    pub tasks: Vec<TaskSummarySnapshot>,
    pub selected_task: Option<TaskNode>,
    pub sessions: Vec<SessionRowSnapshot>,
    pub selected_session: Option<SessionDetailSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotCounts {
    pub entries: usize,
    pub total_entries: usize,
    pub drifted_entries: usize,
    pub needs_you: usize,
    pub stale: usize,
    pub in_progress: usize,
    pub ready: usize,
    pub blocked: usize,
    pub done: usize,
    pub canceled: usize,
    pub sessions: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotActiveFilters {
    pub entry_status: EntryStatusFilter,
    pub entry_kind: EntryKindFilter,
    pub entry_attention: EntryAttentionFilter,
    pub task_status: TaskStatusFilter,
    pub session_harness: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EntrySummarySnapshot {
    pub id: String,
    pub kind: EntryKind,
    pub status: EntryStatus,
    pub authority: String,
    pub rule_effect: String,
    pub title: String,
    pub drifted: bool,
    pub open_decision: bool,
    pub tags: Vec<String>,
    pub anchors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EntryDetailSnapshot {
    pub entry: fc_core::Entry,
    pub drifted: bool,
    pub referenced_by_tasks: Vec<EntryTaskRef>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskSummarySnapshot {
    pub id: String,
    pub title: String,
    pub stored_status: fc_core::TaskStatus,
    pub effective_status: fc_core::TaskStatus,
    pub bucket: FrontierBucket,
    pub badge: String,
    pub owner: Option<String>,
    pub upstream_requires: Vec<TaskEdge>,
    pub upstream_uses: Vec<TaskEdge>,
    pub downstream_dependents: Vec<DependentEdge>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionRowSnapshot {
    pub session_id: String,
    pub harness: String,
    pub title: Option<String>,
    pub turn_count: usize,
    pub updated_at: String,
    pub matched_turn_index: Option<usize>,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionDetailSnapshot {
    pub session_id: String,
    pub metadata: Option<SessionMetadata>,
    pub highlighted_turn: Option<usize>,
    pub turns: Vec<ArchivedTurn>,
}

fn query_tokens(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_ascii_lowercase().contains(needle_lower)
}

fn entry_matches_token(node: &EntryNode, token_lower: &str) -> bool {
    let e = &node.entry;
    contains_ci(&e.id, token_lower)
        || contains_ci(&e.title, token_lower)
        || contains_ci(&e.body, token_lower)
        || contains_ci(e.kind.as_str(), token_lower)
        || contains_ci(e.status.as_str(), token_lower)
        || contains_ci(e.authority.as_str(), token_lower)
        || e.source_quote
            .as_deref()
            .is_some_and(|q| contains_ci(q, token_lower))
        || e.tags.iter().any(|t| contains_ci(t, token_lower))
        || e.anchors
            .iter()
            .any(|a| contains_ci(&a.display_spec(), token_lower))
        || (node.has_drifted_anchor && "drifted".contains(token_lower))
        || (e.open_decision && "open_decision".contains(token_lower))
}

fn task_matches_token(node: &TaskNode, token_lower: &str) -> bool {
    let t = &node.record;
    contains_ci(&t.id, token_lower)
        || contains_ci(&t.title, token_lower)
        || contains_ci(&t.spec, token_lower)
        || contains_ci(&t.done_when, token_lower)
        || contains_ci(node.bucket.badge(), token_lower)
        || contains_ci(node.bucket.label(), token_lower)
        || contains_ci(node.effective_status.as_str(), token_lower)
        || t.owner
            .as_deref()
            .is_some_and(|o| contains_ci(o, token_lower))
        || t.waiting_on
            .as_deref()
            .is_some_and(|w| contains_ci(w, token_lower))
        || t.recheck_note
            .as_deref()
            .is_some_and(|r| contains_ci(r, token_lower))
        || t.soft_claim_paths
            .iter()
            .any(|p| contains_ci(p, token_lower))
        || node.upstream_requires.iter().any(|e| {
            contains_ci(&e.target_ref, token_lower)
                || contains_ci(&e.badge, token_lower)
                || e.target_title
                    .as_deref()
                    .is_some_and(|tt| contains_ci(tt, token_lower))
        })
        || node.upstream_uses.iter().any(|e| {
            contains_ci(&e.target_ref, token_lower)
                || contains_ci(&e.badge, token_lower)
                || e.target_title
                    .as_deref()
                    .is_some_and(|tt| contains_ci(tt, token_lower))
        })
}

fn session_meta_matches(meta: &SessionMetadata, token_lower: &str) -> bool {
    contains_ci(&meta.session_id, token_lower)
        || contains_ci(&meta.harness, token_lower)
        || meta
            .title
            .as_deref()
            .is_some_and(|t| contains_ci(t, token_lower))
}
