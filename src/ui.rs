use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Axis, Block, BorderType, Borders, Chart, Clear, Dataset, Gauge, List, ListItem, ListState,
        Paragraph, Row, Table, TableState, Tabs, Wrap,
    },
};

use crate::{
    app::{App, Modal, View},
    metrics::{Availability, Usage, namespace_usage},
    model::Kind,
};

const BG: Color = Color::Rgb(13, 17, 26);
const PANEL: Color = Color::Rgb(20, 27, 40);
const BORDER: Color = Color::Rgb(51, 65, 85);
const TEXT: Color = Color::Rgb(220, 229, 244);
const MUTED: Color = Color::Rgb(140, 157, 181);
const ACCENT: Color = Color::Rgb(89, 217, 220);
const ORANGE: Color = Color::Rgb(255, 190, 100);

const LAYOUT: [Constraint; 6] = [
    Constraint::Length(3),
    Constraint::Length(3),
    Constraint::Length(3),
    Constraint::Min(4),
    Constraint::Length(2),
    Constraint::Length(1),
];

pub fn ssh_size(width: u16, height: u16) -> (u16, u16) {
    let parts = Layout::vertical(LAYOUT).split(Rect::new(0, 0, width, height));
    let area = block("").inner(dock_parts(parts[3])[1]);
    (area.width.max(1), area.height.saturating_sub(1).max(1))
}

fn dock_parts(area: Rect) -> [Rect; 2] {
    let height = (area.height / 2).max(5).min(area.height);
    let parts = Layout::vertical([Constraint::Min(0), Constraint::Length(height)]).split(area);
    [parts[0], parts[1]]
}

fn block(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER))
        .title_style(Style::default().fg(MUTED))
        .style(Style::default().bg(PANEL).fg(TEXT))
}

fn popup(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width.saturating_sub(2));
    let height = height.min(area.height.saturating_sub(2));
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(BG).fg(TEXT)),
        area,
    );
    if area.width < 65 || area.height < 18 {
        frame.render_widget(
            Paragraph::new(if !app.terminals.is_empty() {
                "KUBE COMMANDER\nResize to at least 65 × 18.\nF7 focus terminal · Ctrl+] close tab."
            } else {
                "KUBE COMMANDER\nResize to at least 65 × 18.\nq / Ctrl+C to exit."
            })
            .style(Style::default().fg(ACCENT)),
            area,
        );
        return;
    }
    let parts = Layout::vertical(LAYOUT).split(area);
    let mode = if app.demo {
        "  OFFLINE DEMO"
    } else {
        "  LIVE / KUBECTL"
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " ⎈  KUBE COMMANDER ",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                mode,
                Style::default().fg(if app.demo { ORANGE } else { MUTED }),
            ),
            Span::styled(
                "     keyboard-first cluster operations",
                Style::default().fg(MUTED),
            ),
        ]))
        .block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(Style::default().fg(BORDER)),
        ),
        parts[0],
    );
    let target = Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(parts[1]);
    frame.render_widget(
        Paragraph::new(format!(
            " {}",
            if app.target.context.is_empty() {
                "Select a context…"
            } else {
                &app.target.context
            }
        ))
        .block(block(" c  CONTEXT "))
        .style(Style::default().fg(ACCENT)),
        target[0],
    );
    frame.render_widget(
        Paragraph::new(format!(
            " {}",
            app.target
                .namespace
                .as_deref()
                .unwrap_or("* all namespaces")
        ))
        .block(block(" n  NAMESPACE ")),
        target[1],
    );
    let tabs = [
        "1 overview",
        "2 nodes",
        "3 pods",
        "4 deploy",
        "5 ns",
        "6 metrics",
        "7 quotas",
        "8 Argo",
    ];
    frame.render_widget(
        Tabs::new(tabs)
            .select(app.tab_index())
            .divider(" ")
            .style(Style::default().fg(MUTED))
            .highlight_style(
                Style::default()
                    .fg(ACCENT)
                    .bg(Color::Rgb(28, 48, 59))
                    .add_modifier(Modifier::BOLD),
            )
            .block(
                Block::default()
                    .borders(Borders::BOTTOM)
                    .border_style(Style::default().fg(BORDER)),
            ),
        parts[2],
    );
    let body = if app.terminals.is_empty() {
        parts[3]
    } else {
        let panes = dock_parts(parts[3]);
        draw_terminal_dock(frame, app, panes[1]);
        panes[0]
    };
    let body = if app.view == View::Resources && app.kind == Kind::Argo {
        let panes = Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).split(body);
        let text = if app.argo_sources.is_empty() {
            if app.busy {
                "Checking the selected context's Argo APIs…".into()
            } else {
                "Discovery unavailable · ! error details".into()
            }
        } else {
            app.argo_sources
                .iter()
                .map(crate::argo::Source::summary)
                .collect::<Vec<_>>()
                .join(" · ")
        };
        frame.render_widget(
            Paragraph::new(text).block(block(" Argo APIs · i details · read-only ")),
            panes[0],
        );
        panes[1]
    } else {
        body
    };
    if app.view == View::Overview {
        draw_overview(frame, app, body);
    } else if app.view == View::Metrics {
        draw_metrics(frame, app, body);
    } else {
        let panes = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(body);
        let visible = app.visible();
        let rows = visible.iter().map(|resource| {
            let color = match resource.status.as_str() {
                "Ready" | "Running" | "Succeeded" | "Available" | "Active" | "Synced / Healthy"
                | "UpToDate" => Color::Rgb(126, 223, 167),
                _ => ORANGE,
            };
            let mut cells = vec![
                Line::from(resource.identity()),
                Line::styled(resource.status.clone(), Style::default().fg(color)),
            ];
            if app.kind == Kind::Nodes {
                let ips: Vec<_> = resource.raw["status"]["addresses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|address| address["type"] == "InternalIP")
                    .filter_map(|address| address["address"].as_str())
                    .collect();
                cells.push(Line::styled(
                    if ips.is_empty() {
                        "Not reported".into()
                    } else {
                        ips.join(", ")
                    },
                    Style::default().fg(ACCENT),
                ));
            } else if app.kind == Kind::Argo {
                cells.push(Line::from(
                    resource.raw["kind"]
                        .as_str()
                        .unwrap_or("Unknown")
                        .to_owned(),
                ));
            }
            Row::new(cells).height(1)
        });
        let filter = if app.filtering || !app.filter.is_empty() {
            format!(" / {} ", app.filter)
        } else {
            " / filter ".into()
        };
        let title = format!(
            " {}  {}/{} {} {}",
            app.kind.resource().to_uppercase(),
            visible.len(),
            app.rows.len(),
            if app.preserving_rows {
                "refreshing · cached"
            } else if app.rows_partial {
                "loaded · PARTIAL"
            } else {
                ""
            },
            filter
        );
        let (widths, headers) = if app.kind == Kind::Nodes {
            (
                vec![
                    Constraint::Min(18),
                    Constraint::Length(18),
                    Constraint::Length(15),
                ],
                vec![" NAME", "STATUS", "INTERNAL IP"],
            )
        } else if app.kind == Kind::Argo {
            (
                vec![
                    Constraint::Percentage(38),
                    Constraint::Percentage(40),
                    Constraint::Percentage(22),
                ],
                vec![" NAME / NAMESPACE", "SYNC / HEALTH / PHASE", "TYPE"],
            )
        } else {
            (
                vec![Constraint::Percentage(65), Constraint::Percentage(35)],
                vec![" NAME / NAMESPACE", "STATUS"],
            )
        };
        let table = Table::new(rows, widths)
            .header(
                Row::new(headers)
                    .style(Style::default().fg(MUTED))
                    .bottom_margin(1),
            )
            .block(block(title))
            .column_spacing(1)
            .row_highlight_style(
                Style::default()
                    .bg(Color::Rgb(34, 59, 76))
                    .fg(TEXT)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▎ ");
        let mut state =
            TableState::default().with_selected((!visible.is_empty()).then_some(app.selected));
        frame.render_stateful_widget(table, panes[0], &mut state);
        if visible.is_empty() {
            let inner = block("").inner(panes[0]);
            let empty = Rect::new(
                inner.x,
                inner.y.saturating_add(3),
                inner.width,
                inner.height.saturating_sub(3),
            );
            frame.render_widget(
                Paragraph::new(if app.target.context.is_empty() {
                    "Choose a context with c to load cluster health.\nNo cluster has been contacted."
                } else if app.busy {
                    "  Loading…"
                } else if app.failed {
                    "  Request failed · ! for details"
                } else {
                    "  No matching resources"
                })
                .style(Style::default().fg(MUTED)),
                empty,
            );
        }
        let details = inspector_lines(app);
        let mode = if app.inspector_raw {
            "JSON"
        } else {
            "DESCRIBE"
        };
        let focus = if app.inspector_focused {
            "← list"
        } else {
            "→ focus"
        };
        frame.render_widget(
            Paragraph::new(details)
                .block(
                    block(format!(" {mode} · v toggle · {focus} "))
                        .title_bottom(Line::styled(
                            " PgUp/PgDn scroll · F3 full JSON ",
                            Style::default().fg(MUTED),
                        ))
                        .border_style(Style::default().fg(if app.inspector_focused {
                            ACCENT
                        } else {
                            BORDER
                        })),
                )
                .wrap(Wrap { trim: false })
                .scroll((app.details_scroll, 0)),
            panes[1],
        );
    }
    let prefix = if app.busy {
        format!("{} ", spinner(app))
    } else if app.failed {
        "✕ ".into()
    } else {
        "● ".into()
    };
    let warnings = if app.warning.is_empty() {
        ""
    } else {
        "  · ! warnings / error"
    };
    let clipboard_notice = app
        .clipboard_notice
        .as_ref()
        .filter(|notice| notice.at.elapsed().as_secs() < 4);
    let status = if let Some(session) = app.terminal().filter(|_| app.terminal_focused) {
        let label = if matches!(&session.origin, crate::ssh_terminal::Origin::Ssh(_)) {
            "SSH"
        } else {
            "Shell"
        };
        if let Some(error) = &session.error {
            format!(" {label} error: {error}")
        } else if let Some(code) = session.exit_code {
            format!(" {label} exited with status {code} · Ctrl+] close tab")
        } else {
            format!(
                " {} · commands run with your permissions",
                session.origin.title()
            )
        }
    } else {
        clipboard_notice.map_or_else(
            || format!(" {prefix}{}{warnings}", app.status),
            |notice| format!(" {}", notice.message),
        )
    };
    frame.render_widget(
        Paragraph::new(status).style(Style::default().fg(
            if app.failed || clipboard_notice.is_some_and(|notice| notice.error) {
                ORANGE
            } else {
                MUTED
            },
        )),
        parts[4],
    );
    if app.busy {
        let progress_area = Rect::new(parts[4].x, parts[4].y + 1, parts[4].width, 1);
        frame.render_widget(
            Paragraph::new(loading_bar(app, progress_area.width)),
            progress_area,
        );
    }
    let hints = if app.terminal_focused && !app.terminals.is_empty() {
        " F7 resources   F8 new tab   Ctrl+PgUp/PgDn tabs   Ctrl+C interrupt   Ctrl+] close"
    } else if app.busy && !app.mutating {
        " 1–8 switch view   c context   Esc cancel read"
    } else if app.view == View::Overview {
        " ↑↓ warnings   Enter detail   i components   F3 snapshot   6 metrics"
    } else if app.view == View::Metrics {
        " t group   s sort   h range   [ ] chart   f Grafana   Enter snapshot"
    } else {
        match app.kind {
            Kind::Nodes => " Space actions   s SSH   d drain   x cordon   u uncordon",
            Kind::Pods => " Space actions   l logs   Enter details",
            Kind::Deployments => " Space actions   R restart   Enter details",
            Kind::Namespaces => " Enter use namespace   a all namespaces",
            Kind::ResourceQuotas => " e edit quota   Space actions   Enter details",
            Kind::Argo => " / filter type / OutOfSync / phase   i API sources   Enter JSON",
        }
    };
    frame.render_widget(
        Paragraph::new(if app.terminal_focused && !app.terminals.is_empty() {
            hints.to_string()
        } else {
            format!(
                " F7 shell{hints}{}   r refresh   ? help   q quit",
                if app.view == View::Resources {
                    "   y copy   Y ref   : copy kubectl"
                } else {
                    ""
                }
            )
        })
        .style(Style::default().fg(ACCENT).bg(PANEL)),
        parts[5],
    );
    if let Some(modal) = &app.modal {
        draw_modal(frame, app, modal);
    }
}

fn draw_terminal_dock(frame: &mut Frame, app: &App, area: Rect) {
    let Some(session) = app.terminal() else {
        return;
    };
    let forwarding =
        matches!(&session.origin,crate::ssh_terminal::Origin::Ssh(plan) if plan.forward_agent);
    let terminal = block(" TERMINALS · F7 focus · F8 new tab ")
        .border_style(Style::default().fg(if app.terminal_focused { ACCENT } else { BORDER }))
        .title_bottom(Line::styled(
            format!(
                " {}{} ",
                session.origin.title(),
                if forwarding {
                    " · WARNING: agent forwarding enabled"
                } else {
                    ""
                }
            ),
            Style::default().fg(if forwarding { ORANGE } else { MUTED }),
        ));
    let inner = terminal.inner(area);
    frame.render_widget(terminal, area);
    if inner.height == 0 {
        return;
    }
    let tabs = app
        .terminals
        .iter()
        .enumerate()
        .map(|(index, session)| {
            format!(
                "{} {}",
                index + 1,
                if matches!(&session.origin, crate::ssh_terminal::Origin::Local(_)) {
                    "LOCAL"
                } else {
                    "SSH"
                }
            )
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Tabs::new(tabs)
            .select(app.terminal_selected)
            .style(Style::default().fg(MUTED))
            .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    draw_terminal_screen(
        frame,
        session.parser.screen(),
        Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1),
        app.terminal_focused && app.modal.is_none(),
    );
}

fn draw_terminal_screen(frame: &mut Frame, screen: &vt100::Screen, area: Rect, focused: bool) {
    let color = |color, default| match color {
        vt100::Color::Default => default,
        vt100::Color::Idx(index) => Color::Indexed(index),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    };
    for row in 0..area.height {
        for col in 0..area.width {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut style = Style::default()
                .fg(color(cell.fgcolor(), TEXT))
                .bg(color(cell.bgcolor(), PANEL));
            for (enabled, modifier) in [
                (cell.bold(), Modifier::BOLD),
                (cell.italic(), Modifier::ITALIC),
                (cell.underline(), Modifier::UNDERLINED),
                (cell.inverse(), Modifier::REVERSED),
            ] {
                if enabled {
                    style = style.add_modifier(modifier);
                }
            }
            let contents = cell.contents();
            frame.buffer_mut()[(area.x + col, area.y + row)]
                .set_symbol(if contents.is_empty() { " " } else { &contents })
                .set_style(style);
        }
    }
    let (row, col) = screen.cursor_position();
    if focused && !screen.hide_cursor() && row < area.height && col < area.width {
        frame.set_cursor_position((area.x + col, area.y + row));
    }
}

fn unavailable<T>(section: &Availability<T>) -> String {
    if section.is_loading() {
        return "Waiting for data…".into();
    }
    format!("Unavailable: {}", section.reason().unwrap_or("No data"))
}

fn spinner(app: &App) -> &'static str {
    ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][app.tick / 2 % 10]
}

fn loading_bar(app: &App, width: u16) -> Line<'static> {
    let width = usize::from(width);
    if width == 0 {
        return Line::default();
    }
    let band = (width / 6).max(1);
    let travel = width - band;
    let cycle = (travel * 2).max(1);
    let step = app.tick / 2 % cycle;
    let offset = step.min(cycle - step);
    Line::from(vec![
        Span::styled("━".repeat(offset), Style::default().fg(BORDER)),
        Span::styled(
            "━".repeat(band),
            Style::default().fg(if app.cancelling { ORANGE } else { ACCENT }),
        ),
        Span::styled(
            "━".repeat(width - band - offset),
            Style::default().fg(BORDER),
        ),
    ])
}

fn draw_pending(frame: &mut Frame, app: &App, area: Rect, title: impl Into<Line<'static>>) {
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(
                format!("{} Waiting for data…", spinner(app)),
                Style::default().fg(MUTED),
            ),
            Line::default(),
            loading_bar(app, area.width.saturating_sub(2)),
        ])
        .block(block(title)),
        area,
    );
}

fn draw_overview(frame: &mut Frame, app: &App, mut area: Rect) {
    let Some(overview) = &app.overview else {
        frame.render_widget(
            Paragraph::new(if app.busy {
                "Loading overview…"
            } else {
                "No overview. Press r to retry."
            })
            .block(block(" OVERVIEW ")),
            area,
        );
        return;
    };
    if app.busy {
        let sections = Layout::vertical([Constraint::Length(3), Constraint::Min(0)])
            .spacing(1)
            .split(area);
        let (done, total) = overview.progress();
        frame.render_widget(
            Gauge::default()
                .ratio(done as f64 / total as f64)
                .gauge_style(Style::default().fg(ACCENT).bg(BORDER))
                .label(format!(
                    "{} {done}/{total} sources checked · {}s · Esc cancel",
                    spinner(app),
                    app.request_started.elapsed().as_secs()
                ))
                .block(block(if app.cancelling {
                    " STOPPING READ… "
                } else {
                    " OVERVIEW · data arriving live "
                })),
            sections[0],
        );
        area = sections[1];
    }
    if area.height >= 12 {
        let parts = Layout::vertical([Constraint::Length(3), Constraint::Min(0)])
            .spacing(1)
            .split(area);
        frame.render_widget(
            Paragraph::new(component_summary(&overview.components))
                .style(Style::default().fg(ACCENT))
                .block(block(" DETECTED COMPONENTS · workload scope · i details ")),
            parts[0],
        );
        area = parts[1];
    }
    let card_height = 5;
    if area.height < card_height * 2 + 8 {
        let body = format!(
            "OVERVIEW · enlarge terminal for dashboard cards\n\n{}\n{}\n\n6 Metrics · F3 full snapshot",
            overview.nodes.data().map_or_else(
                || unavailable(&overview.nodes),
                |d| format!("Nodes  {}/{} Ready", d.ready, d.total)
            ),
            overview.pods.data().map_or_else(
                || unavailable(&overview.pods),
                |d| format!("Pods   {} total · {} unhealthy", d.total, d.unhealthy)
            )
        );
        frame.render_widget(
            Paragraph::new(body)
                .wrap(Wrap { trim: false })
                .block(block(" CLUSTER AT A GLANCE ")),
            area,
        );
        return;
    }
    let sections = Layout::vertical([
        Constraint::Length(card_height),
        Constraint::Length(card_height),
        Constraint::Min(6),
    ])
    .spacing(1)
    .split(area);
    let cards = Layout::horizontal([Constraint::Ratio(1, 3); 3])
        .spacing(1)
        .split(sections[0]);
    stat_card(
        frame,
        app,
        cards[0],
        " ◈ NODES · cluster-wide ",
        &overview.nodes,
        |d| {
            (
                format!("{} / {}", d.ready, d.total),
                format!("Ready   ·   {} cordoned", d.cordoned),
                d.ready < d.total || d.cordoned > 0,
            )
        },
    );
    stat_card(
        frame,
        app,
        cards[1],
        " ▣ PODS · workload scope ",
        &overview.pods,
        |d| {
            (
                d.total.to_string(),
                format!(
                    "{} pending · {} unhealthy · {} failed",
                    d.pending, d.unhealthy, d.failed
                ),
                d.unhealthy > 0,
            )
        },
    );
    stat_card(
        frame,
        app,
        cards[2],
        " ⧉ DEPLOYMENTS ",
        &overview.deployments,
        |d| {
            (
                d.total.to_string(),
                format!("{} progressing · rollout status", d.progressing),
                d.progressing > 0,
            )
        },
    );
    let capacity = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
        .spacing(1)
        .split(sections[1]);
    if let Some(total) = overview.live.total.data() {
        capacity_card(
            frame,
            capacity[0],
            " CPU UTILIZATION ",
            total.cpu_cores,
            total.allocatable_cpu,
            "cores",
            total.reported_nodes,
        );
        capacity_card(
            frame,
            capacity[1],
            " MEMORY WORKING SET ",
            total.memory_bytes / 1073741824.0,
            total.allocatable_memory / 1073741824.0,
            "GiB",
            total.reported_nodes,
        );
    } else if overview.live.total.is_loading() {
        draw_pending(frame, app, capacity[0], " CPU UTILIZATION ");
        draw_pending(frame, app, capacity[1], " MEMORY WORKING SET ");
    } else {
        for (area, title) in [
            (capacity[0], " CPU UTILIZATION "),
            (capacity[1], " MEMORY WORKING SET "),
        ] {
            frame.render_widget(
                Paragraph::new(format!(
                    "Metrics unavailable\n\n{}",
                    unavailable(&overview.live.total)
                ))
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(ORANGE))
                .block(block(title)),
                area,
            );
        }
    }
    let events = Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)])
        .spacing(1)
        .split(sections[2]);
    let groups = app.warning_groups();
    let sample_count = overview.events.data().map_or(0, Vec::len);
    let title = format!(
        " WARNINGS · {sample_count} sampled · {} groups ",
        groups.len()
    );
    if overview.events.is_loading() {
        draw_pending(frame, app, events[0], " WARNING EVENTS · pending ");
    } else if let Some(reason) = overview.events.reason() {
        frame.render_widget(
            Paragraph::new(reason)
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(ORANGE))
                .block(block(" WARNING EVENTS · unavailable ")),
            events[0],
        );
    } else if groups.is_empty() {
        frame.render_widget(
            Paragraph::new(
                "\n  No matching warning events returned.\n  F3 opens the full snapshot.",
            )
            .style(Style::default().fg(MUTED))
            .block(block(title)),
            events[0],
        );
    } else {
        let rows = groups.iter().map(|g| {
            Row::new(vec![
                g.count.to_string(),
                g.reason.clone(),
                g.namespace.clone(),
                g.latest
                    .timestamp
                    .split('T')
                    .nth(1)
                    .unwrap_or(&g.latest.timestamp)
                    .chars()
                    .take(8)
                    .collect(),
            ])
        });
        let table = Table::new(
            rows,
            [
                Constraint::Length(5),
                Constraint::Percentage(37),
                Constraint::Percentage(43),
                Constraint::Length(8),
            ],
        )
        .header(
            Row::new(["COUNT", "REASON", "NAMESPACE", "LAST UTC"])
                .style(Style::default().fg(MUTED))
                .bottom_margin(1),
        )
        .block(block(title))
        .column_spacing(1)
        .highlight_symbol("▎")
        .row_highlight_style(
            Style::default()
                .bg(Color::Rgb(44, 40, 32))
                .fg(ORANGE)
                .add_modifier(Modifier::BOLD),
        );
        let mut state = TableState::default().with_selected(Some(app.selected));
        frame.render_stateful_widget(table, events[0], &mut state);
    }
    let detail = if let Some(group) = groups.get(app.selected) {
        format!(
            "{}\n\n{} sampled events in this group\n{}\n\n{}/{}\n\n{}",
            group.reason,
            group.count,
            group.latest.timestamp,
            group.namespace,
            group.latest.object,
            crate::model::clean(&group.latest.message)
        )
    } else {
        "Select a warning group to inspect it.\n\n↑↓ select  ·  Enter expand\nPgUp/PgDn scroll detail\n\nNode capacity is cluster-wide.\nWorkloads follow the namespace filter.\n6 Metrics shows source samples/errors.".into()
    };
    frame.render_widget(
        Paragraph::new(detail)
            .wrap(Wrap { trim: false })
            .scroll((app.details_scroll, 0))
            .block(block(" EVENT DETAIL · Enter expand ")),
        events[1],
    );
}

fn component_summary(section: &Availability<Vec<crate::components::Component>>) -> String {
    let names = section
        .data()
        .map(|components| {
            components
                .iter()
                .map(|component| {
                    format!(
                        "{}{}",
                        component.name,
                        if component.signal == crate::components::Signal::NamespaceHint {
                            "?"
                        } else {
                            ""
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .unwrap_or_default();
    if section.is_loading() {
        format!(" Scanning pods… {names}")
    } else if let Some(reason) = section.reason() {
        format!(" Unavailable: {reason}")
    } else if names.is_empty() {
        " No matching signals in scanned pods · not proof of absence".into()
    } else {
        format!(" {names}")
    }
}

fn stat_card<T>(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    title: &'static str,
    section: &Availability<T>,
    render: impl FnOnce(&T) -> (String, String, bool),
) {
    let (value, note, color) = match section.data() {
        Some(data) => {
            let (value, note, attention) = render(data);
            if section.is_partial() {
                (
                    format!("{value} loaded"),
                    format!("PARTIAL · {note}"),
                    MUTED,
                )
            } else {
                (value, note, if attention { ORANGE } else { ACCENT })
            }
        }
        None if section.is_loading() => (
            format!("{} Loading", spinner(app)),
            "Waiting for this source".into(),
            MUTED,
        ),
        None => ("N/A".into(), unavailable(section), ORANGE),
    };
    let mut lines = vec![
        Line::styled(
            value,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
        Line::styled(note, Style::default().fg(MUTED)),
    ];
    if area.height >= 6 {
        lines.insert(0, Line::default());
    }
    frame.render_widget(
        Paragraph::new(lines)
            .alignment(ratatui::layout::Alignment::Center)
            .block(block(title)),
        area,
    );
}

fn capacity_card(
    frame: &mut Frame,
    area: Rect,
    title: &'static str,
    used: f64,
    allocatable: f64,
    unit: &str,
    nodes: usize,
) {
    let panel = block(title);
    let inner = panel.inner(area);
    frame.render_widget(panel, area);
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(inner);
    let ratio = if allocatable > 0.0 {
        Some(used / allocatable)
    } else {
        None
    };
    frame.render_widget(
        Paragraph::new(format!(" {used:.2} / {allocatable:.2} allocatable {unit}"))
            .style(Style::default().fg(TEXT)),
        parts[0],
    );
    frame.render_widget(
        Gauge::default()
            .ratio(ratio.unwrap_or(0.0).clamp(0.0, 1.0))
            .gauge_style(
                Style::default()
                    .fg(if ratio.is_some_and(|r| r >= 0.85) {
                        ORANGE
                    } else {
                        ACCENT
                    })
                    .bg(BORDER),
            )
            .label(ratio.map_or_else(|| "N/A".into(), |r| format!("{:.1}%", r * 100.0))),
        parts[1],
    );
    frame.render_widget(
        Paragraph::new(format!(
            " {nodes} nodes reporting · Metrics Server · cluster-wide"
        ))
        .style(Style::default().fg(MUTED)),
        parts[2],
    );
}

fn draw_metrics(frame: &mut Frame, app: &App, area: Rect) {
    let Some(snapshot) = &app.metrics else {
        frame.render_widget(
            Paragraph::new(if app.busy {
                "Loading metrics…"
            } else {
                "No metrics. Press r to retry."
            })
            .block(block(" METRICS ")),
            area,
        );
        return;
    };
    let parts =
        Layout::vertical([Constraint::Percentage(48), Constraint::Percentage(52)]).split(area);
    let (label, section) = if app.metric_group == 0 {
        ("NODES", &snapshot.live.nodes)
    } else {
        ("PODS", &snapshot.live.pods)
    };
    if let Some(data) = section.data() {
        let mut rows: Vec<Usage> = if app.metric_group == 1 {
            namespace_usage(data)
        } else {
            data.clone()
        };
        rows.retain(|row| {
            row.identity()
                .to_lowercase()
                .contains(&app.filter.to_lowercase())
        });
        rows.sort_by(|a, b| {
            if app.metric_sort_memory {
                b.memory_bytes.total_cmp(&a.memory_bytes)
            } else {
                b.cpu_cores.total_cmp(&a.cpu_cores)
            }
        });
        let rows = rows.iter().map(|row| {
            Row::new(vec![
                row.identity(),
                format!("{:.3}", row.cpu_cores),
                format!("{:.1}", row.memory_bytes / 1048576.0),
                format!("{} {}", row.timestamp, row.window),
            ])
        });
        let title = format!(
            " METRICS SERVER · {} · t group · s sort {} ",
            if app.metric_group == 1 {
                "NAMESPACES (reported pods)"
            } else {
                label
            },
            if app.metric_sort_memory { "RAM" } else { "CPU" }
        );
        let table = Table::new(
            rows,
            [
                Constraint::Percentage(42),
                Constraint::Length(9),
                Constraint::Length(12),
                Constraint::Min(10),
            ],
        )
        .header(
            Row::new(["NAME", "CPU cores", "RAM MiB", "SAMPLE / WINDOW"])
                .style(Style::default().fg(MUTED)),
        )
        .block(block(title))
        .row_highlight_style(Style::default().bg(BORDER).fg(ACCENT));
        let mut state = TableState::default().with_selected(Some(app.selected));
        frame.render_stateful_widget(table, parts[0], &mut state);
    } else {
        frame.render_widget(
            Paragraph::new(unavailable(section))
                .wrap(Wrap { trim: false })
                .block(block(" METRICS SERVER ")),
            parts[0],
        );
    }
    let history = &snapshot.history;
    let Some(series) = history.series.data() else {
        frame.render_widget(
            Paragraph::new(unavailable(&history.series))
                .wrap(Wrap { trim: false })
                .block(block(" PROMETHEUS HISTORY · h range · f Grafana ")),
            parts[1],
        );
        return;
    };
    let Some(series) = series.get(app.metric_chart % series.len().max(1)) else {
        return;
    };
    let title = format!(
        " PROMETHEUS · {} · {} · {} · [ ] chart · h range ",
        series.label,
        series.unit,
        history.range.label()
    );
    let Some(points) = series.samples.data() else {
        frame.render_widget(
            Paragraph::new(unavailable(&series.samples))
                .wrap(Wrap { trim: false })
                .block(block(title)),
            parts[1],
        );
        return;
    };
    let mut segments: Vec<Vec<(f64, f64)>> = vec![vec![]];
    let mut previous = None;
    for point in points {
        if previous.is_some_and(|last| {
            point.timestamp - last > history.range.seconds() as f64 / 120.0 * 1.5
        }) || point.value.is_none()
        {
            segments.push(vec![]);
        }
        if let Some(value) = point.value {
            segments
                .last_mut()
                .expect("chart segment")
                .push((point.timestamp, value));
        }
        previous = Some(point.timestamp);
    }
    let values: Vec<f64> = points.iter().filter_map(|p| p.value).collect();
    let min = values
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min)
        .min(0.0);
    let max = values
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max)
        .max(min + 1.0)
        * 1.1;
    let datasets = segments
        .iter()
        .map(|data| {
            Dataset::default()
                .data(data)
                .graph_type(ratatui::widgets::GraphType::Line)
                .marker(ratatui::symbols::Marker::Braille)
                .style(Style::default().fg(ACCENT))
        })
        .collect::<Vec<_>>();
    let end = points.last().map_or(1.0, |p| p.timestamp);
    let start = points.first().map_or(0.0, |p| p.timestamp);
    frame.render_widget(
        Chart::new(datasets)
            .block(block(title))
            .x_axis(
                Axis::default()
                    .bounds([start, end.max(start + 1.0)])
                    .labels([format!("-{}", history.range.label()), "latest".into()])
                    .style(Style::default().fg(MUTED)),
            )
            .y_axis(
                Axis::default()
                    .bounds([min, max])
                    .labels([format!("{min:.1}"), format!("{max:.1}")])
                    .style(Style::default().fg(MUTED)),
            ),
        parts[1],
    );
}

fn draw_modal(frame: &mut Frame, app: &App, modal: &Modal) {
    let area = match modal {
        Modal::Confirm { .. } => popup(frame.area(), 90, 18),
        Modal::Actions { .. } => popup(frame.area(), 52, 10),
        _ => popup(frame.area(), 110, frame.area().height.saturating_sub(6)),
    };
    frame.render_widget(Clear, area);
    match modal {
        Modal::QuotaEdit { resource, editor } => {
            let parts = Layout::vertical([
                Constraint::Length(4),
                Constraint::Min(4),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Length(2),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!("Context: {}\nQuota: {}\nEdit spec.hard only. Usage is read-only. GitOps may revert direct edits.", app.target.context, resource.identity())).block(block(" NAMESPACE QUOTA EDITOR ")),
                parts[0]
            );
            let rows = editor.entries.iter().map(|(key, value)| {
                Row::new(vec![
                    key.clone(),
                    value.clone(),
                    resource.raw["status"]["used"][key]
                        .as_str()
                        .unwrap_or("Not reported")
                        .to_owned(),
                ])
            });
            frame.render_stateful_widget(
                Table::new(
                    rows,
                    [
                        Constraint::Percentage(50),
                        Constraint::Percentage(25),
                        Constraint::Percentage(25),
                    ],
                )
                .header(
                    Row::new(["RESOURCE", "HARD LIMIT", "USED (read-only)"])
                        .style(Style::default().fg(MUTED)),
                )
                .block(block(
                    " ↑↓ select · Enter value · k key · a add · Delete remove ",
                ))
                .row_highlight_style(Style::default().bg(BORDER).fg(ACCENT)),
                parts[1],
                &mut TableState::default().with_selected(Some(editor.selected)),
            );
            let offset = editor
                .cursor
                .saturating_sub(usize::from(parts[2].width.saturating_sub(5)));
            frame.render_widget(
                Paragraph::new(editor.input.as_str())
                    .scroll((0, offset.min(u16::MAX as usize) as u16))
                    .block(block(match editor.editing {
                        Some(crate::quota::Field::Key) => " RESOURCE KEY · Enter then edit value ",
                        Some(crate::quota::Field::Value) => {
                            " LIMIT VALUE · Enter accepts · Ctrl+U clears "
                        }
                        None => " Select a limit and press Enter ",
                    })),
                parts[2],
            );
            if editor.editing.is_some() && parts[2].width > 2 {
                frame.set_cursor_position((
                    parts[2].x + 1 + (editor.cursor - offset) as u16,
                    parts[2].y + 1,
                ));
            }
            frame.render_widget(
                Paragraph::new(editor.error.as_str())
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(ORANGE)),
                parts[3],
            );
            frame.render_widget(Paragraph::new("Ctrl+S review changes · Esc discard\nSaving requires namespace/name confirmation and server validation.").style(Style::default().fg(ACCENT)), parts[4]);
        }
        Modal::QuotaConfirm {
            resource,
            input,
            review,
            scroll,
            ..
        } => {
            let parts = Layout::vertical([Constraint::Min(4), Constraint::Length(5)]).split(area);
            frame.render_widget(
                Paragraph::new(format!(
                    "Context: {}\nQuota: {}\n\n{review}",
                    app.target.context,
                    resource.identity()
                ))
                .scroll((*scroll, 0))
                .wrap(Wrap { trim: false })
                .block(block(" REVIEW QUOTA CHANGE · PgUp/PgDn scroll ")),
                parts[0],
            );
            frame.render_widget(
                Paragraph::new(format!(
                    "Type exactly: {}\n> {input}\nEnter apply · Esc discard",
                    resource.identity()
                ))
                .block(block(" CONFIRM CLUSTER CHANGE ").border_style(Style::default().fg(ORANGE))),
                parts[1],
            );
        }
        Modal::Commands { items, selected } => {
            let parts = Layout::vertical([Constraint::Length(8), Constraint::Min(4)]).split(area);
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(
                    items
                        .iter()
                        .map(|(label, _)| ListItem::new(label.clone()))
                        .collect::<Vec<_>>(),
                )
                .block(block(
                    " KUBECTL · prepare only · Enter copies · Esc closes ",
                ))
                .highlight_symbol(" › ")
                .highlight_style(Style::default().fg(ACCENT).bg(BORDER)),
                parts[0],
                &mut state,
            );
            let preview = items
                .get(*selected)
                .map_or("", |(_, command)| command.as_str());
            frame.render_widget(Paragraph::new(format!("{preview}\n\nNot executed. Enter copies this command for another POSIX terminal."))
                .wrap(Wrap {trim:false}).block(block(" COMMAND PREVIEW · explicit context / namespace ")),parts[1]);
        }
        Modal::Text {
            title,
            body,
            scroll,
        } => {
            let content = if body.starts_with("{\n") || body.starts_with("[\n") {
                ratatui::text::Text::from(json_lines(body))
            } else {
                ratatui::text::Text::raw(body.clone())
            };
            frame.render_widget(
                Paragraph::new(content)
                    .wrap(Wrap { trim: false })
                    .scroll((*scroll, 0))
                    .block(block(format!(" {title} · Esc close · ↑↓ scroll "))),
                area,
            );
        }
        Modal::Confirm {
            action,
            resource,
            input,
        } => {
            let body = format!(
                "\n {}\n\n Context:   {}\n Resource:  {} / {}\n\n {}\n\n Type exactly: {}\n > {}\n\n Enter confirm · Esc cancel",
                action.label().to_uppercase(),
                app.target.context,
                app.kind.resource(),
                resource.identity(),
                action.explanation(),
                resource.identity(),
                input
            );
            frame.render_widget(
                Paragraph::new(body).wrap(Wrap { trim: false }).block(
                    block(" CONFIRM CLUSTER CHANGE ").border_style(Style::default().fg(ORANGE)),
                ),
                area,
            );
        }
        Modal::Picker {
            title,
            items,
            selected,
            query,
            contexts,
        } => {
            let parts = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(1)])
                .split(area);
            let items = items
                .iter()
                .filter(|s| s.to_lowercase().contains(&query.to_lowercase()))
                .map(|s| ListItem::new(s.clone()))
                .collect::<Vec<_>>();
            let count = items.len();
            frame.render_widget(
                Paragraph::new(if query.is_empty() {
                    if *contexts {
                        " Type to filter… e.g. prod, stage, region or cluster name"
                    } else {
                        " Type to filter namespaces… e.g. payments"
                    }
                    .to_owned()
                } else {
                    format!(" Search: {query}")
                })
                .style(Style::default().fg(if query.is_empty() { MUTED } else { ACCENT }))
                .block(block(format!(
                    " {title} · {count} {} ",
                    if count == 1 { "match" } else { "matches" }
                ))),
                parts[0],
            );
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(items)
                    .block(block(
                        " Type to search · ↑↓ choose · Enter select · Esc cancel ",
                    ))
                    .highlight_style(Style::default().fg(ACCENT).bg(BORDER))
                    .highlight_symbol(" › "),
                parts[1],
                &mut state,
            );
        }
        Modal::Actions { items, selected } => {
            let items = items
                .iter()
                .map(|(name, _)| ListItem::new(name.clone()))
                .collect::<Vec<_>>();
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(items)
                    .block(block(" QUICK ACTIONS · Enter select · Esc cancel "))
                    .highlight_style(Style::default().fg(ACCENT).bg(BORDER))
                    .highlight_symbol(" › "),
                area,
                &mut state,
            );
        }
    }
}

fn json_lines(source: &str) -> Vec<Line<'static>> {
    let width = source.lines().count().to_string().len().max(3);
    source
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let indent = line.len() - line.trim_start_matches(' ').len();
            let mut spans = vec![
                Span::styled(
                    format!(" {:>width$} │ ", index + 1),
                    Style::default().fg(MUTED),
                ),
                Span::styled("│ ".repeat(indent / 2), Style::default().fg(BORDER)),
            ];
            let mut cursor = indent;
            while cursor < line.len() {
                let start = cursor;
                let byte = line.as_bytes()[cursor];
                let color = match byte {
                    b'"' => {
                        cursor += 1;
                        while cursor < line.len() {
                            match line.as_bytes()[cursor] {
                                b'\\' => cursor = (cursor + 2).min(line.len()),
                                b'"' => {
                                    cursor += 1;
                                    break;
                                }
                                _ => cursor += 1,
                            }
                        }
                        if line[cursor..].trim_start().starts_with(':') {
                            ACCENT
                        } else {
                            Color::Rgb(126, 223, 167)
                        }
                    }
                    b'-' | b'0'..=b'9' => {
                        cursor += 1;
                        while cursor < line.len()
                            && matches!(
                                line.as_bytes()[cursor],
                                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
                            )
                        {
                            cursor += 1;
                        }
                        ORANGE
                    }
                    b't' | b'f' | b'n' => {
                        cursor += 1;
                        while cursor < line.len() && line.as_bytes()[cursor].is_ascii_alphabetic() {
                            cursor += 1;
                        }
                        if &line[start..cursor] == "null" {
                            MUTED
                        } else {
                            Color::Rgb(192, 154, 255)
                        }
                    }
                    b'{' | b'}' | b'[' | b']' => {
                        cursor += 1;
                        ACCENT
                    }
                    _ => {
                        cursor += line[cursor..]
                            .chars()
                            .next()
                            .expect("remaining character")
                            .len_utf8();
                        TEXT
                    }
                };
                spans.push(Span::styled(
                    line[start..cursor].to_owned(),
                    Style::default().fg(color),
                ));
            }
            Line::from(spans)
        })
        .collect()
}

fn inspector_lines(app: &App) -> Vec<Line<'static>> {
    let Some(resource) = app.current() else {
        return vec![
            Line::from("Select a resource to inspect it."),
            Line::from(""),
            Line::from("Space  actions"),
            Line::from("F3     full JSON"),
        ];
    };
    if app.inspector_raw {
        return json_lines(&serde_json::to_string_pretty(&resource.raw).expect("JSON value"));
    }
    let healthy = matches!(
        resource.status.as_str(),
        "Ready" | "Running" | "Succeeded" | "Available" | "Active"
    );
    let mut lines = vec![
        Line::styled(
            crate::model::clean(&resource.name),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            format!("● {}", resource.status),
            Style::default().fg(if healthy {
                Color::Rgb(126, 223, 167)
            } else {
                ORANGE
            }),
        ),
        Line::styled(resource.summary.clone(), Style::default().fg(MUTED)),
    ];
    for section in crate::inspector::describe(app.kind, resource) {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            format!(" ── {} ", section.title),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
        for field in section.fields {
            lines.push(Line::from(vec![
                Span::styled(format!(" {:<14} ", field.label), Style::default().fg(MUTED)),
                Span::styled(
                    field.value,
                    Style::default().fg(if field.warning { ORANGE } else { TEXT }),
                ),
            ]));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn argo_tab_shows_types_sync_health_and_discovery_without_querying_a_cluster() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::new(KeyCode::Char('8'), KeyModifiers::NONE));
        assert_eq!(app.tab_index(), 7);
        let mut terminal = Terminal::new(TestBackend::new(150, 45)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..45)
            .map(|row| {
                (0..150)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "8 Argo",
            "applications: 2",
            "applicationsets: 1",
            "workflows: 1",
            "Synced / Healthy",
            "OutOfSync / Degraded",
            "Workflow",
        ] {
            assert!(text.contains(expected), "Missing {expected} in:\n{text}");
        }
        app.filter = "Workflow".into();
        assert_eq!(app.visible().len(), 1);
    }

    #[test]
    fn json_styling_distinguishes_escaped_strings_keys_numbers_and_literals() {
        let source = serde_json::to_string_pretty(
            &serde_json::json!({"key":"an \"escaped\" value","n":-1.5,"flag":true,"empty":null}),
        )
        .unwrap();
        let lines = json_lines(&source);
        let tokens: Vec<_> = lines.iter().flat_map(|line| &line.spans).collect();
        assert!(
            tokens
                .iter()
                .any(|span| span.content == "\"key\"" && span.style.fg == Some(ACCENT))
        );
        assert!(
            tokens
                .iter()
                .any(|span| span.content == "-1.5" && span.style.fg == Some(ORANGE))
        );
        assert!(
            tokens
                .iter()
                .any(|span| span.content == "null" && span.style.fg == Some(MUTED))
        );
        assert!(
            tokens
                .iter()
                .any(|span| span.content.contains("\\\"escaped\\\"")
                    && span.style.fg == Some(Color::Rgb(126, 223, 167)))
        );
        assert!(lines[0].spans[0].content.contains('1'));
        assert!(lines[1].spans[1].content.contains('│'));
    }

    #[test]
    fn embedded_terminal_renders_ansi_colors_wide_text_and_clears() {
        let mut parser = vt100::Parser::new(4, 20, 0);
        parser.process("\x1b[31;1mOK\x1b[0m 界\r\nsecond".as_bytes());
        let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
        terminal
            .draw(|frame| draw_terminal_screen(frame, parser.screen(), frame.area(), true))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 0)].symbol(), "O");
        assert_eq!(buffer[(0, 0)].fg, Color::Indexed(1));
        assert!(buffer[(0, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(3, 0)].symbol(), "界");
        assert_eq!(buffer[(0, 1)].symbol(), "s");
        parser.process(b"\x1b[2J\x1b[Hnew");
        terminal
            .draw(|frame| draw_terminal_screen(frame, parser.screen(), frame.area(), true))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(3, 0)].symbol(), " ");
        assert_eq!(terminal.backend().buffer()[(0, 1)].symbol(), " ");
        assert_eq!(ssh_size(132, 50), (130, 16));
    }

    #[test]
    fn draws_demo_and_small_terminals() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        let mut terminal = Terminal::new(TestBackend::new(120, 35)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let overview: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(overview.contains("CPU UTILIZATION"));
        assert!(overview.contains("23.4%"));
        assert!(overview.contains("WARNINGS"));
        assert!(overview.contains("EVENT DETAIL"));
        app.overview.as_mut().unwrap().live.total = Availability::Unavailable {
            reason: "Forbidden metrics".into(),
        };
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let unavailable: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(unavailable.contains("Forbidden metrics"));
        assert!(!unavailable.contains("23.4%"));
        app.key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('2'),
            crossterm::event::KeyModifiers::NONE,
        ));
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("KUBE COMMANDER"));
        assert!(text.contains("worker-eu-01"));
        assert!(text.contains("INTERNAL IP"));
        assert!(text.contains("192.0.2.11"));
        app.key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('6'),
            crossterm::event::KeyModifiers::NONE,
        ));
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("PROMETHEUS"));
        assert!(text.contains("CPU busy"));
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
    }
    #[test]
    fn initial_context_picker_advertises_filtering_and_match_count() {
        let mut app = App::new(None, true, None);
        app.start(None);
        let mut terminal = Terminal::new(TestBackend::new(132, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Type to filter"));
        assert!(text.contains("2 matches"));
    }

    #[test]
    fn inspector_renders_readable_sections_and_can_switch_to_json() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('3'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let mut terminal = Terminal::new(TestBackend::new(132, 50)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("DESCRIBE"));
        assert!(text.contains("IDENTITY"));
        assert!(text.contains("CONTAINER"));
        assert!(text.contains("nginx:stable"));
        assert!(!text.contains("\"metadata\""));
        app.inspector_raw = true;
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("\"metadata\""));
        assert!(!text.contains("DESCRIBE"));
    }

    #[test]
    fn partial_overview_animates_pending_panels_without_hiding_ready_data() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        let nodes = app.overview.as_ref().unwrap().nodes.clone();
        let mut partial = crate::metrics::Overview::loading();
        partial.nodes = nodes;
        app.overview = Some(Box::new(partial));
        app.busy = true;
        app.status = "Reading pods · 1600 loaded".into();
        let mut terminal = Terminal::new(TestBackend::new(132, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let first: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(first.contains("1/6 sources checked"));
        assert!(first.contains("2 / 2"));
        assert!(first.contains("WARNING EVENTS · pending"));
        assert!(first.contains("1600 loaded"));
        assert!(!first.contains("N/A"));
        assert!(!first.contains("No matching warning"));
        app.tick = 8;
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let animated: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert_ne!(first, animated);
    }
}
