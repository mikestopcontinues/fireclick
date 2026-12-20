pub mod model;
pub mod render;
pub mod state;

use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::Duration;

use clap::Args;
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::runtime::{CliError, resolve_effective_cwd};
pub use model::{FrontierBucket, InspectorData, InspectorSource, InspectorTab, JumpTarget};
pub use render::{draw_inspector, render_once_text};
pub use state::{
    EntryAttentionFilter, EntryKindFilter, EntryStatusFilter, InputMode, InspectorApp,
    InspectorSnapshot, TaskStatusFilter,
};

pub const NON_TTY_USAGE_MSG: &str = "interactive TUI requires a TTY (pass `--once` for a non-interactive snapshot or `--json` for structured output)";

#[derive(Debug, Clone, Args)]
pub struct UiArgs {
    /// Initial inspector tab (`entries`, `tasks`, or `sessions`).
    #[arg(long, value_enum)]
    pub tab: Option<InspectorTab>,

    /// Initial live search filter applied to the inspector.
    #[arg(long)]
    pub filter: Option<String>,

    /// Render a single deterministic frame to stdout and exit without opening a TTY session.
    #[arg(long)]
    pub once: bool,

    /// Frame width in columns when rendering with `--once`.
    #[arg(long, default_value_t = 120)]
    pub width: u16,

    /// Frame height in rows when rendering with `--once`.
    #[arg(long, default_value_t = 36)]
    pub height: u16,
}

/// RAII terminal guard ensuring raw mode and the alternate screen are always restored on drop.
pub struct TerminalSession {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

impl TerminalSession {
    pub fn enter() -> Result<Self, CliError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(CliError::Io(err));
        }

        let backend = CrosstermBackend::new(stdout);
        let mut terminal = match Terminal::new(backend) {
            Ok(t) => t,
            Err(err) => {
                let mut out = io::stdout();
                let _ = execute!(out, LeaveAlternateScreen);
                let _ = disable_raw_mode();
                return Err(CliError::Io(err));
            }
        };

        if let Err(err) = terminal.clear() {
            let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
            let _ = disable_raw_mode();
            return Err(CliError::Io(err));
        }

        Ok(Self { terminal })
    }

    pub fn terminal_mut(&mut self) -> &mut Terminal<CrosstermBackend<io::Stdout>> {
        &mut self.terminal
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

pub fn run_ui_command(
    args: UiArgs,
    explicit_cwd: Option<&Path>,
    as_json: bool,
) -> Result<(), CliError> {
    run_ui_command_with_overrides(
        args,
        explicit_cwd,
        &crate::backend::BackendSelectionOverrides::default(),
        as_json,
    )
}

pub fn run_ui_command_with_overrides(
    args: UiArgs,
    explicit_cwd: Option<&Path>,
    overrides: &crate::backend::BackendSelectionOverrides,
    as_json: bool,
) -> Result<(), CliError> {
    if !as_json && !args.once && (!io::stdin().is_terminal() || !io::stdout().is_terminal()) {
        return Err(CliError::Usage(NON_TTY_USAGE_MSG.to_string()));
    }

    let cwd = resolve_effective_cwd(explicit_cwd, None);
    let backend = crate::backend::open_backend(&cwd, overrides, Duration::from_secs(15))?;
    let mut app = match backend {
        crate::backend::AnyBackend::Local(lb) => {
            InspectorApp::from_runtime(cwd, lb.runtime, args.tab, args.filter)?
        }
        crate::backend::AnyBackend::Remote(rb) => {
            let mut src = model::RemoteInspectorSource::new(rb);
            let data = src.reload()?;
            InspectorApp::with_source(Box::new(src), data, args.tab, args.filter)?
        }
    };

    if as_json {
        let snap = app.snapshot_json();
        let out = serde_json::to_string_pretty(&snap)?;
        println!("{out}");
        return Ok(());
    }

    if args.once {
        let frame = render_once_text(&app, args.width, args.height)?;
        println!("{frame}");
        return Ok(());
    }

    let mut session = TerminalSession::enter()?;
    while !app.should_quit {
        session
            .terminal_mut()
            .draw(|frame| draw_inspector(frame, &app))?;

        if event::poll(Duration::from_millis(200))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            app.handle_key(key)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use fc_core::{
        Anchor, ArchivedTurn, Authority, EntryKind, EntryStatus, KnowledgeStore, Layer, Link,
        LinkRelation, NewEntry, NewSession, NewTask, OpenDecisionInput, RuleEffect, ScopeRef,
        SessionArchive, SessionQueryContext, SessionSearchHit, SupersedeEntry, TargetKind,
        TurnInput,
    };

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct InMemoryInspectorSource {
        project_id: String,
        store: KnowledgeStore,
        sessions: SessionArchive,
    }

    impl InMemoryInspectorSource {
        fn new(project_id: impl Into<String>) -> Result<Self, Box<dyn std::error::Error>> {
            Ok(Self {
                project_id: project_id.into(),
                store: KnowledgeStore::open_in_memory()?,
                sessions: SessionArchive::open_in_memory()?,
            })
        }

        fn build_data(&self) -> Result<InspectorData, CliError> {
            let _ = self.store.materialize_stale_tasks();
            let raw_entries = self.store.list_all_entries()?;
            let raw_tasks = self.store.list_all_tasks()?;
            let frontier = self.store.frontier_summary()?;
            let ctx = SessionQueryContext::same_project(self.project_id.clone());
            let sessions: Vec<_> = self
                .sessions
                .list_sessions(&ctx)?
                .into_iter()
                .map(model::redact_session_meta)
                .collect();

            let mut harnesses: Vec<String> = sessions.iter().map(|s| s.harness.clone()).collect();
            harnesses.sort();
            harnesses.dedup();

            let entries_by_id: std::collections::HashMap<String, _> = raw_entries
                .iter()
                .map(|e| (e.id.clone(), model::redact_entry(e)))
                .collect();

            let mut eff_map = std::collections::HashMap::new();
            for t in &raw_tasks {
                eff_map.insert(
                    t.id.clone(),
                    self.store.effective_task_status(t).unwrap_or(t.status),
                );
            }

            let mut tasks = Vec::new();
            for t in raw_tasks {
                let stored = t.status;
                let eff = eff_map.get(&t.id).copied().unwrap_or(stored);
                let mut upstream_requires = Vec::new();
                let mut upstream_uses = Vec::new();
                let mut has_open_dec = false;
                let mut has_other_block = eff == fc_core::TaskStatus::Blocked;

                for l in &t.links {
                    if l.relation == LinkRelation::Requires {
                        if let Some(ent) = entries_by_id.get(&l.target_ref) {
                            let is_open = ent.open_decision;
                            if is_open {
                                has_open_dec = true;
                            }
                            upstream_requires.push(model::TaskEdge {
                                relation: l.relation,
                                target_kind: l.target_kind,
                                target_ref: l.target_ref.clone(),
                                target_title: Some(ent.title.clone()),
                                badge: if is_open {
                                    "[BLOCKING: open decision] [BLOCKED]".to_string()
                                } else {
                                    "[RESOLVED: answered]".to_string()
                                },
                                detail_note: None,
                                is_problem: is_open,
                                jump_target: Some(JumpTarget::Entry { id: ent.id.clone() }),
                            });
                        } else {
                            has_other_block = true;
                            upstream_requires.push(model::TaskEdge {
                                relation: l.relation,
                                target_kind: l.target_kind,
                                target_ref: l.target_ref.clone(),
                                target_title: None,
                                badge: "[BLOCKING: task open] [BLOCKED]".to_string(),
                                detail_note: None,
                                is_problem: true,
                                jump_target: Some(JumpTarget::Task {
                                    id: l.target_ref.clone(),
                                }),
                            });
                        }
                    } else if let Some(ent) = entries_by_id.get(&l.target_ref) {
                        let drifted = ent.anchors.iter().any(|a| a.drifted);
                        let is_prob = drifted || ent.status != EntryStatus::Active;
                        let badge = if ent.status == EntryStatus::Superseded {
                            "[STALE: superseded]".to_string()
                        } else if drifted {
                            "[STALE: anchor drifted] [DRIFTED]".to_string()
                        } else {
                            "[OK: active]".to_string()
                        };
                        upstream_uses.push(model::TaskEdge {
                            relation: l.relation,
                            target_kind: l.target_kind,
                            target_ref: l.target_ref.clone(),
                            target_title: Some(ent.title.clone()),
                            badge,
                            detail_note: None,
                            is_problem: is_prob,
                            jump_target: Some(JumpTarget::Entry { id: ent.id.clone() }),
                        });
                    }
                }

                let bucket = match eff {
                    fc_core::TaskStatus::Stale => FrontierBucket::Stale,
                    fc_core::TaskStatus::Done => FrontierBucket::Done,
                    fc_core::TaskStatus::Canceled => FrontierBucket::Canceled,
                    fc_core::TaskStatus::InProgress => FrontierBucket::InProgress,
                    fc_core::TaskStatus::Open | fc_core::TaskStatus::Blocked if has_open_dec => {
                        FrontierBucket::NeedsYou
                    }
                    fc_core::TaskStatus::Open | fc_core::TaskStatus::Blocked
                        if has_other_block =>
                    {
                        FrontierBucket::Blocked
                    }
                    fc_core::TaskStatus::Open | fc_core::TaskStatus::Blocked => {
                        FrontierBucket::Ready
                    }
                };

                tasks.push(model::TaskNode {
                    record: model::redact_task(&t),
                    stored_status: stored,
                    effective_status: eff,
                    bucket,
                    upstream_requires,
                    upstream_uses,
                    downstream_dependents: Vec::new(),
                });
            }
            tasks.sort_by(|a, b| {
                a.bucket
                    .cmp(&b.bucket)
                    .then_with(|| a.record.id.cmp(&b.record.id))
            });

            let mut active_entry_count = 0usize;
            let mut drifted_entry_count = 0usize;
            let mut entries = Vec::new();
            for e in raw_entries {
                let has_drifted_anchor = e.anchors.iter().any(|a| a.drifted);
                if e.status == EntryStatus::Active {
                    active_entry_count += 1;
                    if has_drifted_anchor {
                        drifted_entry_count += 1;
                    }
                }
                entries.push(model::EntryNode {
                    entry: model::redact_entry(&e),
                    has_drifted_anchor,
                    referenced_by_tasks: Vec::new(),
                });
            }

            Ok(InspectorData {
                project_id: self.project_id.clone(),
                enabled_layers: vec![Layer::Knowledge, Layer::Tasks, Layer::Workflow],
                entries,
                tasks,
                sessions,
                harnesses,
                frontier,
                active_entry_count,
                drifted_entry_count,
            })
        }
    }

    impl InspectorSource for InMemoryInspectorSource {
        fn reload(&mut self) -> Result<InspectorData, CliError> {
            self.build_data()
        }

        fn search_sessions(
            &self,
            query: &str,
            limit: usize,
        ) -> Result<Vec<SessionSearchHit>, CliError> {
            let ctx = SessionQueryContext::same_project(self.project_id.clone());
            Ok(self
                .sessions
                .search_sessions(&ctx, query, limit)?
                .into_iter()
                .map(model::redact_search_hit)
                .collect())
        }

        fn read_session_turns(
            &self,
            session_id: &str,
            max_turns: usize,
        ) -> Result<Vec<ArchivedTurn>, CliError> {
            let ctx = SessionQueryContext::same_project(self.project_id.clone());
            Ok(self
                .sessions
                .read_session_turns(&ctx, session_id, 0, max_turns.max(100))?
                .into_iter()
                .map(model::redact_archived_turn)
                .collect())
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn seed_fixture() -> Result<InMemoryInspectorSource, Box<dyn std::error::Error>> {
        let src = InMemoryInspectorSource::new("proj-inspector-unit")?;
        let scope = ScopeRef::project("proj-inspector-unit");

        // 1. Drifted rule
        let mut drifted_anchor = Anchor {
            kind: fc_core::AnchorKind::Symbol,
            path: "src/server.rs".to_string(),
            symbol: Some("bind_listener".to_string()),
            commit_sha: Some("deadbeef12345678".to_string()),
            drifted: true,
        };
        let mut rule_entry = NewEntry::new(
            scope.clone(),
            EntryKind::Rule,
            Authority::HumanDecided,
            "Bind loopback only",
            "Internal HTTP listeners must bind 127.0.0.1.",
        );
        rule_entry.id = Some("rule-loopback".to_string());
        rule_entry.source_quote = Some("Always bind 127.0.0.1".to_string());
        rule_entry.rule_effect = RuleEffect::Block;
        rule_entry.tags = vec!["networking".to_string()];
        drifted_anchor.drifted = true;
        rule_entry.anchors = vec![drifted_anchor];
        src.store.record_entry(rule_entry)?;

        // 2. Fact -> Superseded by updated fact
        let mut old_fact = NewEntry::new(
            scope.clone(),
            EntryKind::Fact,
            Authority::AgentObserved,
            "SQLite cache path v1",
            "Old path note.",
        );
        old_fact.id = Some("fact-cache-v1".to_string());
        src.store.record_entry(old_fact)?;
        src.store.supersede_entry(
            "fact-cache-v1",
            SupersedeEntry {
                id: Some("fact-cache-v2".to_string()),
                title: "SQLite cache path v2".to_string(),
                body: "Central WAL store keyed by git-common-dir.".to_string(),
                ..SupersedeEntry::default()
            },
        )?;

        // 3. Open decision
        let mut open_dec = OpenDecisionInput::new(
            scope.clone(),
            "Choose release signing backend",
            "Options: cosign keyless vs minisign.",
        );
        open_dec.id = Some("dec-signing".to_string());
        src.store.open_decision(open_dec)?;

        // 4. Tasks: one blocked on open decision, one stale via drifted rule, one ready
        let mut blocked_task = NewTask::new(
            scope.clone(),
            "Publish signed binaries",
            "Sign release artifacts.",
            "Signatures verify cleanly.",
        );
        blocked_task.id = Some("task-publish".to_string());
        blocked_task.links = vec![Link {
            relation: LinkRelation::Requires,
            target_kind: TargetKind::Entry,
            target_ref: "dec-signing".to_string(),
        }];
        src.store.create_task(blocked_task)?;

        let mut stale_task = NewTask::new(
            scope.clone(),
            "Audit loopback listener",
            "Verify server bind address.",
            "All listeners bound to loopback.",
        );
        stale_task.id = Some("task-audit".to_string());
        stale_task.links = vec![Link {
            relation: LinkRelation::Uses,
            target_kind: TargetKind::Entry,
            target_ref: "rule-loopback".to_string(),
        }];
        src.store.create_task(stale_task)?;

        let mut ready_task = NewTask::new(
            scope,
            "Document CLI flags",
            "Write help examples for ui.",
            "README updated.",
        );
        ready_task.id = Some("task-docs".to_string());
        src.store.create_task(ready_task)?;

        // 5. Archived L2 session with fake secret + marker phrase
        let mut sess = NewSession::work("sess-alpha", "proj-inspector-unit", "claude-code");
        sess.title = Some("Investigate listener drift".to_string());
        let planted_secret = format!("{}{}", "sk-proj-", "AbCdEfGhIjKlMnOpQrStUvWxYz123456");
        let turns = vec![
            TurnInput::new(
                "user",
                format!("Check marker_nebula_42 with key {planted_secret} please."),
            ),
            TurnInput::new(
                "assistant",
                "Verified marker_nebula_42 without leaking credentials.",
            ),
        ];
        src.sessions.ingest_session(sess, &turns)?;

        Ok(src)
    }

    #[test]
    fn keyboard_navigation_filtering_facets_edge_jump_reload_and_quit() -> TestResult {
        let src = seed_fixture()?;
        let initial_data = src.build_data()?;
        let mut app = InspectorApp::with_source(Box::new(src), initial_data, None, None)?;

        // Default tab is Tasks when Tasks layer is active.
        assert_eq!(app.active_tab, InspectorTab::Tasks);
        let frame_tasks = render_once_text(&app, 120, 36)?;
        assert!(frame_tasks.contains("Task Frontier"));
        assert!(frame_tasks.contains("[NEEDS YOU / BLOCKED]"));
        assert!(frame_tasks.contains("[STALE]"));
        assert!(frame_tasks.contains("task-publish"));
        assert!(frame_tasks.contains("task-audit"));

        // Tab -> Sessions, Tab -> Entries, BackTab -> Sessions, BackTab -> Tasks.
        app.handle_key(key(KeyCode::Tab))?;
        assert_eq!(app.active_tab, InspectorTab::Sessions);
        app.handle_key(key(KeyCode::Tab))?;
        assert_eq!(app.active_tab, InspectorTab::Entries);
        app.handle_key(key(KeyCode::BackTab))?;
        assert_eq!(app.active_tab, InspectorTab::Sessions);
        app.handle_key(key(KeyCode::BackTab))?;
        assert_eq!(app.active_tab, InspectorTab::Tasks);

        // Move j/k on Tasks: index 0 is NeedsYou (`task-publish`), index 1 is Stale (`task-audit`).
        assert_eq!(
            app.selected_task().map(|t| t.record.id.as_str()),
            Some("task-publish")
        );
        app.handle_key(key(KeyCode::Char('j')))?;
        assert_eq!(
            app.selected_task().map(|t| t.record.id.as_str()),
            Some("task-audit")
        );
        let stale_frame = render_once_text(&app, 120, 36)?;
        assert!(stale_frame.contains("[STALE: anchor drifted] [DRIFTED]"));
        assert!(stale_frame.contains("rule-loopback"));

        // Press Enter on stale task -> jumps in one keystroke to drifted L1 entry `rule-loopback`!
        app.handle_key(key(KeyCode::Enter))?;
        assert_eq!(app.active_tab, InspectorTab::Entries);
        assert_eq!(
            app.selected_entry().map(|e| e.entry.id.as_str()),
            Some("rule-loopback")
        );
        let jumped_frame = render_once_text(&app, 120, 36)?;
        assert!(jumped_frame.contains("rule-loopback"));
        assert!(jumped_frame.contains("[DRIFTED]"));
        assert!(jumped_frame.contains("symbol:src/server.rs#bind_listener"));

        // Backspace returns to `task-audit` on Tasks tab, then k moves back to `task-publish` and `g` jumps to `dec-signing`.
        app.handle_key(key(KeyCode::Backspace))?;
        assert_eq!(app.active_tab, InspectorTab::Tasks);
        assert_eq!(
            app.selected_task().map(|t| t.record.id.as_str()),
            Some("task-audit")
        );
        app.handle_key(key(KeyCode::Char('k')))?;
        app.handle_key(key(KeyCode::Char('g')))?;
        assert_eq!(app.active_tab, InspectorTab::Entries);
        assert_eq!(
            app.selected_entry().map(|e| e.entry.id.as_str()),
            Some("dec-signing")
        );

        // Live `/` filter typing on Entries tab + Esc clear.
        app.handle_key(key(KeyCode::Char('/')))?;
        assert_eq!(app.input_mode, InputMode::Search);
        for ch in "loopback".chars() {
            app.handle_key(key(KeyCode::Char(ch)))?;
        }
        assert_eq!(app.filtered_entry_indices().len(), 1);
        assert_eq!(
            app.selected_entry().map(|e| e.entry.id.as_str()),
            Some("rule-loopback")
        );
        app.handle_key(key(KeyCode::Esc))?;
        assert_eq!(app.input_mode, InputMode::Normal);
        assert!(app.search_query.is_empty());
        assert_eq!(app.filtered_entry_indices().len(), 3); // 3 active entries by default

        // Facet cycling on Entries: `s` toggles superseded/withdrawn inclusion (3 -> 4), `f` cycles kind, `d` cycles drift/open_decision.
        app.handle_key(key(KeyCode::Char('s')))?;
        assert_eq!(app.entry_status_filter, EntryStatusFilter::AllStatuses);
        assert_eq!(app.filtered_entry_indices().len(), 4);
        app.handle_key(key(KeyCode::Char('s')))?;
        assert_eq!(app.entry_status_filter, EntryStatusFilter::ActiveOnly);

        app.handle_key(key(KeyCode::Char('f')))?; // Fact
        assert_eq!(app.entry_kind_filter, EntryKindFilter::Fact);
        assert_eq!(app.filtered_entry_indices().len(), 1);
        app.handle_key(key(KeyCode::Char('f')))?; // Decision
        assert_eq!(app.entry_kind_filter, EntryKindFilter::Decision);
        app.handle_key(key(KeyCode::Char('f')))?; // Rule
        assert_eq!(app.entry_kind_filter, EntryKindFilter::Rule);
        app.handle_key(key(KeyCode::Char('f')))?; // All
        assert_eq!(app.entry_kind_filter, EntryKindFilter::All);

        app.handle_key(key(KeyCode::Char('d')))?; // DriftedOrOpen -> rule-loopback + dec-signing
        assert_eq!(app.filtered_entry_indices().len(), 2);
        app.handle_key(key(KeyCode::Char('d')))?; // DriftedOnly -> rule-loopback
        assert_eq!(app.filtered_entry_indices().len(), 1);
        app.handle_key(key(KeyCode::Char('d')))?; // OpenDecisionOnly -> dec-signing
        assert_eq!(app.filtered_entry_indices().len(), 1);
        app.handle_key(key(KeyCode::Char('d')))?; // All
        assert_eq!(app.filtered_entry_indices().len(), 3);

        // Switch to Tasks (`2`) and cycle `s` status filter + scroll detail pane (`Ctrl+d`, `Ctrl+u`).
        app.handle_key(key(KeyCode::Char('2')))?;
        assert_eq!(app.active_tab, InspectorTab::Tasks);
        app.handle_key(key(KeyCode::Char('s')))?; // Actionable
        assert_eq!(app.task_status_filter, TaskStatusFilter::Actionable);
        app.handle_key(key(KeyCode::Char('s')))?; // Stale
        assert_eq!(app.task_status_filter, TaskStatusFilter::Stale);
        assert_eq!(app.filtered_task_indices().len(), 1);
        app.handle_key(ctrl('d'))?;
        assert!(app.detail_scroll > 0);
        app.handle_key(ctrl('u'))?;
        assert_eq!(app.detail_scroll, 0);

        // Switch to Sessions (`3`), verify secret redaction & FTS5 `/` search, reload (`r`), and quit (`q`).
        app.handle_key(key(KeyCode::Char('3')))?;
        assert_eq!(app.active_tab, InspectorTab::Sessions);
        let sess_frame = render_once_text(&app, 120, 36)?;
        assert!(sess_frame.contains("marker_nebula_42"));
        assert!(sess_frame.contains("[REDACTED:"));
        assert!(!sess_frame.contains("AbCdEfGhIjKlMnOpQrStUvWxYz123456"));

        app.handle_key(key(KeyCode::Char('/')))?;
        for ch in "marker_nebula_42".chars() {
            app.handle_key(key(KeyCode::Char(ch)))?;
        }
        app.handle_key(key(KeyCode::Enter))?;
        assert_eq!(app.input_mode, InputMode::Normal);
        assert!(!app.session_rows().is_empty());
        assert!(matches!(
            app.selected_session_row(),
            Some(state::SessionRow::SearchHit { .. })
        ));

        app.handle_key(key(KeyCode::Char('r')))?;
        assert!(
            app.status_notice
                .as_deref()
                .is_some_and(|m| m.contains("Reloaded"))
        );

        assert!(!app.should_quit);
        app.handle_key(key(KeyCode::Char('q')))?;
        assert!(app.should_quit);

        // Verify RuntimeInspectorSource constructor compiles and errors cleanly on invalid width=0.
        assert!(render_once_text(&app, 0, 36).is_err());
        let _ = PathBuf::from(".");
        Ok(())
    }

    #[test]
    fn edge_jump_reveals_superseded_entry_and_cycles_multiple_dag_edges() -> TestResult {
        let src = seed_fixture()?;
        let scope = ScopeRef::project("proj-inspector-unit");

        // Create a task that both `requires` task-docs AND `uses` superseded fact-cache-v1.
        let mut multi_edge_task = NewTask::new(
            scope,
            "Migrate cache consumer",
            "Update cache consumer after path change.",
            "All cache readers migrated.",
        );
        multi_edge_task.id = Some("task-migrate-cache".to_string());
        multi_edge_task.links = vec![
            Link {
                relation: LinkRelation::Requires,
                target_kind: TargetKind::Task,
                target_ref: "task-docs".to_string(),
            },
            Link {
                relation: LinkRelation::Uses,
                target_kind: TargetKind::Entry,
                target_ref: "fact-cache-v1".to_string(),
            },
        ];
        src.store.create_task(multi_edge_task)?;

        let initial_data = src.build_data()?;
        let mut app = InspectorApp::with_source(
            Box::new(src),
            initial_data,
            Some(InspectorTab::Tasks),
            Some("task-migrate-cache".to_string()),
        )?;

        assert_eq!(
            app.selected_task().map(|t| t.record.id.as_str()),
            Some("task-migrate-cache")
        );
        // Because `task-migrate-cache` is Stale, default_edge_index targets the stale `uses` premise (`fact-cache-v1`)!
        assert_eq!(app.entry_status_filter, EntryStatusFilter::ActiveOnly);
        app.handle_key(key(KeyCode::Enter))?;
        assert_eq!(app.active_tab, InspectorTab::Entries);
        assert_eq!(app.entry_status_filter, EntryStatusFilter::AllStatuses);
        assert_eq!(
            app.selected_entry().map(|e| e.entry.id.as_str()),
            Some("fact-cache-v1")
        );

        // Return with Backspace, cycle edge with `e` to the `requires` task edge (`task-docs`), and jump!
        app.handle_key(key(KeyCode::Backspace))?;
        assert_eq!(app.active_tab, InspectorTab::Tasks);
        assert_eq!(
            app.selected_task().map(|t| t.record.id.as_str()),
            Some("task-migrate-cache")
        );
        app.handle_key(key(KeyCode::Char('e')))?;
        app.handle_key(key(KeyCode::Enter))?;
        assert_eq!(app.active_tab, InspectorTab::Tasks);
        assert_eq!(
            app.selected_task().map(|t| t.record.id.as_str()),
            Some("task-docs")
        );

        Ok(())
    }

    #[test]
    fn defensive_display_redaction_and_session_harness_facets() -> TestResult {
        struct UnredactedTurnSource {
            raw_secret: String,
        }

        impl InspectorSource for UnredactedTurnSource {
            fn reload(&mut self) -> Result<InspectorData, CliError> {
                Ok(InspectorData::default())
            }

            fn search_sessions(
                &self,
                _query: &str,
                _limit: usize,
            ) -> Result<Vec<SessionSearchHit>, CliError> {
                Ok(vec![SessionSearchHit {
                    session_id: "sess-raw".to_string(),
                    turn_index: 0,
                    role: "user".to_string(),
                    snippet: format!("leaked {}", self.raw_secret),
                    tool_name: None,
                    file_paths: Vec::new(),
                    score: 1.0,
                    timestamp: None,
                }])
            }

            fn read_session_turns(
                &self,
                session_id: &str,
                _max_turns: usize,
            ) -> Result<Vec<ArchivedTurn>, CliError> {
                Ok(vec![ArchivedTurn {
                    session_id: session_id.to_string(),
                    turn_index: 0,
                    role: "user".to_string(),
                    content: format!("marker_safe_99 with raw {}", self.raw_secret),
                    tool_name: None,
                    file_paths: Vec::new(),
                    stored_in_cas: false,
                    blob_sha256: None,
                    created_at: "2026-12-06T00:00:00Z".to_string(),
                }])
            }
        }

        let secret_tail = "1234567890abcdefghijklmnopqrstuvwxyzABCD";
        let full_secret = format!("ghp_{secret_tail}");
        let data = InspectorData {
            project_id: "proj-redact".to_string(),
            enabled_layers: vec![Layer::Knowledge],
            entries: Vec::new(),
            tasks: Vec::new(),
            sessions: vec![
                fc_core::SessionMetadata {
                    session_id: "sess-raw".to_string(),
                    project_id: "proj-redact".to_string(),
                    org_id: None,
                    harness: "claude-code".to_string(),
                    parent_session_id: None,
                    lineage_root_id: "sess-raw".to_string(),
                    signal_class: "work".to_string(),
                    title: Some(format!("title {full_secret}")),
                    started_at: "2026-12-06T00:00:00Z".to_string(),
                    updated_at: "2026-12-06T00:00:00Z".to_string(),
                    turn_count: 1,
                },
                fc_core::SessionMetadata {
                    session_id: "sess-codex".to_string(),
                    project_id: "proj-redact".to_string(),
                    org_id: None,
                    harness: "codex".to_string(),
                    parent_session_id: None,
                    lineage_root_id: "sess-codex".to_string(),
                    signal_class: "work".to_string(),
                    title: Some("Clean codex run".to_string()),
                    started_at: "2026-12-06T00:01:00Z".to_string(),
                    updated_at: "2026-12-06T00:01:00Z".to_string(),
                    turn_count: 1,
                },
            ],
            harnesses: vec!["claude-code".to_string(), "codex".to_string()],
            frontier: fc_core::FrontierSummary::default(),
            active_entry_count: 0,
            drifted_entry_count: 0,
        };

        let mut app = InspectorApp::with_source(
            Box::new(UnredactedTurnSource {
                raw_secret: full_secret.clone(),
            }),
            data,
            Some(InspectorTab::Sessions),
            None,
        )?;

        let rendered = render_once_text(&app, 120, 36)?;
        assert!(rendered.contains("marker_safe_99"));
        assert!(rendered.contains("[REDACTED:GITHUB_TOKEN]"));
        assert!(!rendered.contains(secret_tail));
        assert!(!rendered.contains(&full_secret));

        let snap_str = serde_json::to_string(&app.snapshot_json())?;
        assert!(snap_str.contains("[REDACTED:GITHUB_TOKEN]"));
        assert!(!snap_str.contains(secret_tail));

        // Cycle harness facet `f` on Sessions tab: None -> claude-code -> codex -> None.
        assert_eq!(app.session_rows().len(), 2);
        app.handle_key(key(KeyCode::Char('f')))?;
        assert_eq!(app.session_harness_filter.as_deref(), Some("claude-code"));
        assert_eq!(app.session_rows().len(), 1);
        app.handle_key(key(KeyCode::Char('f')))?;
        assert_eq!(app.session_harness_filter.as_deref(), Some("codex"));
        assert_eq!(app.session_rows().len(), 1);
        app.handle_key(key(KeyCode::Char('f')))?;
        assert_eq!(app.session_harness_filter, None);
        assert_eq!(app.session_rows().len(), 2);

        // End / Home / PageDown / PageUp
        app.handle_key(key(KeyCode::End))?;
        assert_eq!(app.session_selected, 1);
        app.handle_key(key(KeyCode::Home))?;
        assert_eq!(app.session_selected, 0);
        app.handle_key(key(KeyCode::PageDown))?;
        assert!(app.detail_scroll > 0);
        app.handle_key(key(KeyCode::PageUp))?;
        assert_eq!(app.detail_scroll, 0);

        Ok(())
    }
}
