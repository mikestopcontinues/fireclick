use fc_core::{EntryKind, EntryStatus, redact_secrets};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs, Wrap};

use crate::runtime::CliError;
use crate::ui::model::{EntryNode, FrontierBucket, InspectorTab, TaskNode};
use crate::ui::state::{InputMode, InspectorApp, SessionRow};

pub fn render_once_text(app: &InspectorApp, width: u16, height: u16) -> Result<String, CliError> {
    if width == 0 || height == 0 {
        return Err(CliError::Usage(
            "`--width` and `--height` must both be greater than 0".to_string(),
        ));
    }
    let backend = TestBackend::new(width, height);
    let mut terminal = match Terminal::new(backend) {
        Ok(t) => t,
        Err(e) => match e {},
    };
    match terminal.draw(|frame| draw_inspector(frame, app)) {
        Ok(_) => {}
        Err(e) => match e {},
    }

    let buf = terminal.backend().buffer();
    let area = buf.area;
    let mut lines = Vec::with_capacity(usize::from(area.height));
    for y in area.top()..area.bottom() {
        let mut line = String::with_capacity(usize::from(area.width));
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                line.push_str(cell.symbol());
            }
        }
        lines.push(line.trim_end().to_string());
    }
    Ok(lines.join("\n"))
}

pub fn draw_inspector(frame: &mut Frame<'_>, app: &InspectorApp) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(2),
        ])
        .split(frame.area());

    if let Some(&header_area) = outer.first() {
        draw_header(frame, header_area, app);
    }
    if let Some(&body_area) = outer.get(1) {
        draw_body(frame, body_area, app);
    }
    if let Some(&footer_area) = outer.get(2) {
        draw_footer(frame, footer_area, app);
    }
}

fn draw_header(frame: &mut Frame<'_>, area: Rect, app: &InspectorApp) {
    let entry_vis = app.filtered_entry_indices().len();
    let task_vis = app.filtered_task_indices().len();
    let sess_vis = app.session_rows().len();

    let titles = vec![
        Line::from(format!(
            " [1] L1 Entries ({entry_vis}/{}) ",
            app.data.entries.len()
        )),
        Line::from(format!(
            " [2] Task Frontier & DAG ({task_vis}/{}) ",
            app.data.tasks.len()
        )),
        Line::from(format!(" [3] L2 Sessions ({sess_vis}) ")),
    ];

    let tabs = Tabs::new(titles)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" fireclick ui · {} ", app.data.project_id)),
        )
        .select(app.active_tab.index())
        .style(Style::default().fg(Color::Gray))
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        )
        .divider("│");

    frame.render_widget(tabs, area);
}

fn draw_body(frame: &mut Frame<'_>, area: Rect, app: &InspectorApp) {
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(43), Constraint::Percentage(57)])
        .split(area);

    let Some(&left_area) = panes.first() else {
        return;
    };
    let Some(&right_area) = panes.get(1) else {
        return;
    };

    match app.active_tab {
        InspectorTab::Entries => draw_entries_tab(frame, left_area, right_area, app),
        InspectorTab::Tasks => draw_tasks_tab(frame, left_area, right_area, app),
        InspectorTab::Sessions => draw_sessions_tab(frame, left_area, right_area, app),
    }
}

fn draw_entries_tab(frame: &mut Frame<'_>, left: Rect, right: Rect, app: &InspectorApp) {
    let indices = app.filtered_entry_indices();
    let items: Vec<ListItem<'_>> = if indices.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "  (no matching L1 entries)",
            Style::default().fg(Color::DarkGray),
        )))]
    } else {
        indices
            .iter()
            .filter_map(|&idx| app.data.entries.get(idx))
            .map(format_entry_list_item)
            .collect()
    };

    let list_title = format!(
        " L1 Entries [status:{} · kind:{} · attn:{}] ",
        app.entry_status_filter.label(),
        app.entry_kind_filter.label(),
        app.entry_attention_filter.label()
    );

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(list_title))
        .highlight_symbol("▸ ")
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );

    let mut state = ListState::default();
    if !indices.is_empty() {
        state.select(Some(app.entry_selected));
    }
    frame.render_stateful_widget(list, left, &mut state);

    let detail_lines = match app.selected_entry() {
        Some(node) => build_entry_detail_lines(node),
        None => vec![Line::from(Span::styled(
            "No L1 entry selected.",
            Style::default().fg(Color::DarkGray),
        ))],
    };

    let detail_title = if app.detail_scroll > 0 {
        format!(" Entry Detail (+{}) ", app.detail_scroll)
    } else {
        " Entry Detail ".to_string()
    };

    let detail = Paragraph::new(detail_lines)
        .block(Block::default().borders(Borders::ALL).title(detail_title))
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));

    frame.render_widget(detail, right);
}

fn format_entry_list_item(node: &EntryNode) -> ListItem<'static> {
    let e = &node.entry;
    let mut spans = Vec::new();

    if e.open_decision {
        spans.push(Span::styled(
            "[OPEN DECISION] ",
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if node.has_drifted_anchor {
        spans.push(Span::styled(
            "[DRIFTED] ",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    if e.status != EntryStatus::Active {
        spans.push(Span::styled(
            format!("[{}] ", e.status.as_str().to_ascii_uppercase()),
            Style::default().fg(Color::DarkGray),
        ));
    }

    let (kind_label, kind_color) = match e.kind {
        EntryKind::Rule => (format!("[RULE:{}] ", e.rule_effect.as_str()), Color::Yellow),
        EntryKind::Decision => ("[DECISION] ".to_string(), Color::Blue),
        EntryKind::Fact => ("[FACT] ".to_string(), Color::Green),
    };
    spans.push(Span::styled(kind_label, Style::default().fg(kind_color)));
    spans.push(Span::styled(
        format!("{} ", e.id),
        Style::default().add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw(format!("— {}", redact_secrets(&e.title))));

    ListItem::new(Line::from(spans))
}

fn build_entry_detail_lines(node: &EntryNode) -> Vec<Line<'static>> {
    let e = &node.entry;
    let mut lines = Vec::new();

    lines.push(kv_line("ID", &e.id));
    lines.push(kv_line("Title", &redact_secrets(&e.title)));
    lines.push(kv_line(
        "Kind / Status / Authority",
        &format!(
            "{} · {} · {}",
            e.kind.as_str(),
            e.status.as_str(),
            e.authority.as_str()
        ),
    ));

    let open_dec_str = if e.open_decision {
        "[OPEN DECISION — NEEDS YOU]"
    } else if e.kind == EntryKind::Decision {
        "resolved"
    } else {
        "false"
    };
    lines.push(kv_line(
        "Rule Effect / Open Decision",
        &format!(
            "{} (always_include={}) · {}",
            e.rule_effect.as_str(),
            e.always_include,
            open_dec_str
        ),
    ));
    lines.push(kv_line(
        "Scope",
        &format!("{}:{}", e.scope.kind.as_str(), e.scope.id),
    ));

    if let Some(ref sup) = e.supersedes_id {
        lines.push(kv_line("Supersedes", sup));
    }

    let tags_str = if e.tags.is_empty() {
        "(none)".to_string()
    } else {
        e.tags
            .iter()
            .map(|t| redact_secrets(t))
            .collect::<Vec<_>>()
            .join(", ")
    };
    lines.push(kv_line("Tags", &tags_str));

    lines.push(Line::from(""));
    lines.push(section_heading("Code Anchors:"));
    if e.anchors.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (none)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for anchor in &e.anchors {
            let (badge, color) = if anchor.drifted {
                ("[DRIFTED]", Color::Red)
            } else {
                ("[OK]", Color::Green)
            };
            let sha_short = anchor
                .commit_sha
                .as_deref()
                .map_or("none", |sha| truncate_str(sha, 12));
            lines.push(Line::from(vec![
                Span::raw("  - "),
                Span::styled(
                    format!("{badge} "),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("{} (commit: {sha_short})", anchor.display_spec())),
            ]));
        }
    }

    if let Some(ref quote) = e.source_quote {
        lines.push(Line::from(""));
        lines.push(section_heading("Source Quote:"));
        lines.push(Line::from(format!("  \"{}\"", redact_secrets(quote))));
    }

    if !e.links.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_heading("Links:"));
        for link in &e.links {
            lines.push(Line::from(format!("  - {}", link.display_spec())));
        }
    }

    if !node.referenced_by_tasks.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_heading("Referenced by Tasks (Enter/g to jump):"));
        for r in &node.referenced_by_tasks {
            lines.push(Line::from(format!(
                "  - {} ({}) task:{} — {}",
                r.badge,
                r.relation.as_str(),
                r.task_id,
                redact_secrets(&r.title)
            )));
        }
    }

    lines.push(Line::from(""));
    lines.push(section_heading("Body:"));
    let clean_body = redact_secrets(&e.body);
    if clean_body.trim().is_empty() {
        lines.push(Line::from(Span::styled(
            "  (empty)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for bl in clean_body.lines() {
            lines.push(Line::from(format!("  {bl}")));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        format!("Updated: {} · Created: {}", e.updated_at, e.created_at),
        Style::default().fg(Color::DarkGray),
    )));

    lines
}

fn draw_tasks_tab(frame: &mut Frame<'_>, left: Rect, right: Rect, app: &InspectorApp) {
    let indices = app.filtered_task_indices();
    let items: Vec<ListItem<'_>> = if indices.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "  (no matching tasks)",
            Style::default().fg(Color::DarkGray),
        )))]
    } else {
        indices
            .iter()
            .filter_map(|&idx| app.data.tasks.get(idx))
            .map(format_task_list_item)
            .collect()
    };

    let list_title = format!(
        " Task Frontier [status:{} · needs_you:{}] ",
        app.task_status_filter.label(),
        app.data.frontier.needs_you.len()
    );

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(list_title))
        .highlight_symbol("▸ ")
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );

    let mut state = ListState::default();
    if !indices.is_empty() {
        state.select(Some(app.task_selected));
    }
    frame.render_stateful_widget(list, left, &mut state);

    let detail_lines = match app.selected_task() {
        Some(node) => build_task_detail_lines(node, app.task_selected_edge),
        None => vec![Line::from(Span::styled(
            "No task selected.",
            Style::default().fg(Color::DarkGray),
        ))],
    };

    let detail_title = if app.detail_scroll > 0 {
        format!(
            " Task & DAG Edges [Enter/g: jump · e: edge] (+{}) ",
            app.detail_scroll
        )
    } else {
        " Task & DAG Edges [Enter/g: jump · e: edge] ".to_string()
    };

    let detail = Paragraph::new(detail_lines)
        .block(Block::default().borders(Borders::ALL).title(detail_title))
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));

    frame.render_widget(detail, right);
}

fn format_task_list_item(node: &TaskNode) -> ListItem<'static> {
    let badge_color = bucket_color(node.bucket);
    let spans = vec![
        Span::styled(
            format!("{} ", node.bucket.badge()),
            Style::default()
                .fg(badge_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", node.record.id),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("— {}", redact_secrets(&node.record.title))),
    ];
    ListItem::new(Line::from(spans))
}

fn build_task_detail_lines(node: &TaskNode, selected_edge: usize) -> Vec<Line<'static>> {
    let t = &node.record;
    let mut lines = Vec::new();

    lines.push(kv_line("ID", &t.id));
    lines.push(kv_line("Title", &redact_secrets(&t.title)));
    lines.push(Line::from(vec![
        Span::styled("Status: ", Style::default().fg(Color::Cyan)),
        Span::styled(
            format!("{} ", node.bucket.badge()),
            Style::default()
                .fg(bucket_color(node.bucket))
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "(effective: {}, stored: {})",
            node.effective_status.as_str(),
            node.stored_status.as_str()
        )),
    ]));
    lines.push(kv_line("Owner", t.owner.as_deref().unwrap_or("unassigned")));

    if let Some(ref waiting) = t.waiting_on {
        lines.push(kv_line("Waiting On", &redact_secrets(waiting)));
    }
    if let Some(ref recheck) = t.recheck_note {
        lines.push(kv_line("Recheck Note", &redact_secrets(recheck)));
    }
    if let Some(ref verified) = t.verified_by {
        lines.push(kv_line("Verified By", &redact_secrets(verified)));
    }

    let claims = if t.soft_claim_paths.is_empty() {
        "(none)".to_string()
    } else {
        t.soft_claim_paths.join(", ")
    };
    lines.push(kv_line("Soft Claim Paths", &claims));

    let total_nav = node.navigable_targets().len();
    let clamped_sel = if total_nav == 0 {
        0
    } else {
        selected_edge.min(total_nav - 1)
    };
    let mut nav_idx = 0usize;

    lines.push(Line::from(""));
    lines.push(section_heading("DAG Edges:"));

    lines.push(Line::from(Span::styled(
        "  Upstream requires (blockers):",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    if node.upstream_requires.is_empty() {
        lines.push(Line::from(Span::styled(
            "    (none)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for edge in &node.upstream_requires {
            let marker = if edge.jump_target.is_some() {
                let is_sel = nav_idx == clamped_sel;
                nav_idx += 1;
                if is_sel { "  ▸ " } else { "    " }
            } else {
                "    "
            };
            let edge_color = if edge.is_problem {
                Color::Red
            } else {
                Color::Green
            };
            let mut desc = format!("{}:{}", edge.target_kind.as_str(), edge.target_ref);
            if let Some(ref tt) = edge.target_title {
                desc.push_str(&format!(" — {}", redact_secrets(tt)));
            }
            if let Some(ref note) = edge.detail_note {
                desc.push_str(&format!(" ({})", redact_secrets(note)));
            }
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(Color::Cyan)),
                Span::styled(
                    format!("{} ", edge.badge),
                    Style::default().fg(edge_color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(desc),
            ]));
        }
    }

    lines.push(Line::from(Span::styled(
        "  Upstream uses (premises/evidence):",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    if node.upstream_uses.is_empty() {
        lines.push(Line::from(Span::styled(
            "    (none)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for edge in &node.upstream_uses {
            let marker = if edge.jump_target.is_some() {
                let is_sel = nav_idx == clamped_sel;
                nav_idx += 1;
                if is_sel { "  ▸ " } else { "    " }
            } else {
                "    "
            };
            let edge_color = if edge.is_problem {
                Color::Red
            } else {
                Color::Green
            };
            let mut desc = format!("{}:{}", edge.target_kind.as_str(), edge.target_ref);
            if let Some(ref tt) = edge.target_title {
                desc.push_str(&format!(" — {}", redact_secrets(tt)));
            }
            if let Some(ref note) = edge.detail_note {
                desc.push_str(&format!(" ({})", redact_secrets(note)));
            }
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(Color::Cyan)),
                Span::styled(
                    format!("{} ", edge.badge),
                    Style::default().fg(edge_color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(desc),
            ]));
        }
    }

    lines.push(Line::from(Span::styled(
        "  Downstream dependents:",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    if node.downstream_dependents.is_empty() {
        lines.push(Line::from(Span::styled(
            "    (none)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for dep in &node.downstream_dependents {
            let is_sel = nav_idx == clamped_sel;
            nav_idx += 1;
            let marker = if is_sel { "  ▸ " } else { "    " };
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(Color::Cyan)),
                Span::styled(
                    format!("{} ", dep.badge),
                    Style::default()
                        .fg(bucket_color(dep.bucket))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "({}) task:{} — {}",
                    dep.relation.as_str(),
                    dep.task_id,
                    redact_secrets(&dep.title)
                )),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(section_heading("Spec:"));
    let clean_spec = redact_secrets(&t.spec);
    if clean_spec.trim().is_empty() {
        lines.push(Line::from(Span::styled(
            "  (empty)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for sl in clean_spec.lines() {
            lines.push(Line::from(format!("  {sl}")));
        }
    }

    lines.push(Line::from(""));
    lines.push(section_heading("Done When:"));
    let clean_dw = redact_secrets(&t.done_when);
    if clean_dw.trim().is_empty() {
        lines.push(Line::from(Span::styled(
            "  (empty)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for dl in clean_dw.lines() {
            lines.push(Line::from(format!("  {dl}")));
        }
    }

    lines
}

fn draw_sessions_tab(frame: &mut Frame<'_>, left: Rect, right: Rect, app: &InspectorApp) {
    let rows = app.session_rows();
    let items: Vec<ListItem<'_>> = if rows.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "  (no archived L2 sessions match)",
            Style::default().fg(Color::DarkGray),
        )))]
    } else {
        rows.iter().map(format_session_list_item).collect()
    };

    let harness_label = app.session_harness_filter.as_deref().unwrap_or("all");
    let list_title = if app.search_query.trim().is_empty() {
        format!(" L2 Sessions [harness:{harness_label}] ")
    } else {
        format!(
            " L2 Session Search (\"{}\") [harness:{harness_label}] ",
            redact_secrets(&app.search_query)
        )
    };

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(list_title))
        .highlight_symbol("▸ ")
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );

    let mut state = ListState::default();
    if !rows.is_empty() {
        state.select(Some(app.session_selected));
    }
    frame.render_stateful_widget(list, left, &mut state);

    let detail_lines = build_session_detail_lines(app);
    let detail_title = if app.detail_scroll > 0 {
        format!(" Redacted L2 Transcript (+{}) ", app.detail_scroll)
    } else {
        " Redacted L2 Transcript ".to_string()
    };

    let detail = Paragraph::new(detail_lines)
        .block(Block::default().borders(Borders::ALL).title(detail_title))
        .wrap(Wrap { trim: false })
        .scroll((app.detail_scroll, 0));

    frame.render_widget(detail, right);
}

fn format_session_list_item(row: &SessionRow) -> ListItem<'static> {
    match row {
        SessionRow::Session(meta) => {
            let title = meta
                .title
                .as_deref()
                .map_or_else(|| "(untitled)".to_string(), redact_secrets);
            let ts = short_timestamp(&meta.updated_at);
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("[{}] ", redact_secrets(&meta.harness)),
                    Style::default().fg(Color::Blue),
                ),
                Span::styled(
                    format!("{} ", meta.session_id),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("— {title} ({}t · {ts})", meta.turn_count)),
            ]))
        }
        SessionRow::SearchHit { hit, meta } => {
            let harness = meta
                .as_ref()
                .map_or_else(|| "session".to_string(), |m| redact_secrets(&m.harness));
            let clean_snip: String = redact_secrets(&hit.snippet)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("[{harness}#{}] ", hit.turn_index),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{} ", hit.session_id),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "[{}] {}",
                    redact_secrets(&hit.role),
                    truncate_str(&clean_snip, 64)
                )),
            ]))
        }
    }
}

fn build_session_detail_lines(app: &InspectorApp) -> Vec<Line<'static>> {
    let Some(row) = app.selected_session_row() else {
        return vec![Line::from(Span::styled(
            "No archived L2 session selected.",
            Style::default().fg(Color::DarkGray),
        ))];
    };

    let mut lines = Vec::new();
    let sid = row.session_id();
    if let Some(meta) = app.selected_session_meta() {
        let title = meta
            .title
            .as_deref()
            .map_or_else(|| "(untitled)".to_string(), redact_secrets);
        lines.push(kv_line(
            "Session",
            &format!(
                "{} · harness={} · {title}",
                meta.session_id,
                redact_secrets(&meta.harness)
            ),
        ));
        lines.push(kv_line(
            "Turns / Updated",
            &format!("{} turns · {}", meta.turn_count, meta.updated_at),
        ));
    } else {
        lines.push(kv_line("Session", sid));
    }

    if let Some(matched) = app.highlighted_turn {
        lines.push(kv_line("Matched Turn", &format!("#{matched}")));
    }

    lines.push(Line::from(""));

    if app.loaded_turns.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no turns recorded in session)",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        for turn in &app.loaded_turns {
            let safe_role = redact_secrets(&turn.role).to_ascii_uppercase();
            let is_match = app.highlighted_turn == Some(turn.turn_index);
            let role_color = match safe_role.as_str() {
                "USER" => Color::Green,
                "ASSISTANT" => Color::Cyan,
                "TOOL" => Color::Yellow,
                _ => Color::Magenta,
            };
            let match_tag = if is_match { " [MATCH]" } else { "" };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("── #{} ", turn.turn_index),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("[{safe_role}]"),
                    Style::default().fg(role_color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" {}{match_tag} ──", turn.created_at),
                    Style::default().fg(if is_match {
                        Color::Yellow
                    } else {
                        Color::DarkGray
                    }),
                ),
            ]));

            if let Some(ref tool) = turn.tool_name {
                lines.push(Line::from(Span::styled(
                    format!("  tool: {}", redact_secrets(tool)),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            if !turn.file_paths.is_empty() {
                let safe_paths: Vec<String> =
                    turn.file_paths.iter().map(|p| redact_secrets(p)).collect();
                lines.push(Line::from(Span::styled(
                    format!("  files: {}", safe_paths.join(", ")),
                    Style::default().fg(Color::DarkGray),
                )));
            }

            let safe_content = redact_secrets(&turn.content);
            for cl in safe_content.lines() {
                lines.push(Line::from(format!("  {cl}")));
            }
            lines.push(Line::from(""));
        }
    }

    lines
}

fn draw_footer(frame: &mut Frame<'_>, area: Rect, app: &InspectorApp) {
    let status_line = if app.input_mode == InputMode::Search {
        Line::from(vec![
            Span::styled(
                " SEARCH ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                " /{}█  (Enter keep · Esc clear) │ project:{}",
                redact_secrets(&app.search_query),
                app.data.project_id
            )),
        ])
    } else {
        let chips = app.active_filter_chips();
        let chip_str = if chips.is_empty() {
            "none".to_string()
        } else {
            chips.join(", ")
        };
        let mut text = format!(
            " project:{} │ entries:{} ready:{} stale:{} blocked:{} needs_you:{} sessions:{} │ filters:[{chip_str}]",
            app.data.project_id,
            app.data.active_entry_count,
            app.data.frontier.ready.len(),
            app.data.frontier.stale.len(),
            app.data.frontier.blocked.len(),
            app.data.frontier.needs_you.len(),
            app.data.sessions.len()
        );
        if let Some(ref notice) = app.status_notice {
            text.push_str(&format!(" │ {notice}"));
        }
        Line::from(Span::styled(text, Style::default().fg(Color::Cyan)))
    };

    let hints_line = Line::from(Span::styled(
        " Tab switch · / filter · j/k move · PgUp/PgDn/Ctrl+u/d scroll · f/s/d facet · Enter/g jump · r reload · q quit",
        Style::default().fg(Color::DarkGray),
    ));

    let footer = Paragraph::new(vec![status_line, hints_line]);
    frame.render_widget(footer, area);
}

fn kv_line(key: &str, val: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{key}: "), Style::default().fg(Color::Cyan)),
        Span::raw(val.to_string()),
    ])
}

fn section_heading(label: &str) -> Line<'static> {
    Line::from(Span::styled(
        label.to_string(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ))
}

const fn bucket_color(bucket: FrontierBucket) -> Color {
    match bucket {
        FrontierBucket::NeedsYou => Color::Magenta,
        FrontierBucket::Stale => Color::Red,
        FrontierBucket::InProgress => Color::Cyan,
        FrontierBucket::Ready => Color::Green,
        FrontierBucket::Blocked => Color::Yellow,
        FrontierBucket::Done | FrontierBucket::Canceled => Color::DarkGray,
    }
}

fn short_timestamp(ts: &str) -> &str {
    ts.get(..19).unwrap_or(ts)
}

fn truncate_str(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}
