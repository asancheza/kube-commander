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
    app::{App, DashboardCard, Modal, View},
    metrics::{
        Availability, ClaimSummary, JobSummary, Overview, ReplicaSummary, Usage, VolumeSummary,
        namespace_usage,
    },
    model::Kind,
};

const BG: Color = crate::theme::BASE[0];
const PANEL: Color = crate::theme::BASE[1];
const BORDER: Color = crate::theme::BASE[2];
const TEXT: Color = crate::theme::BASE[3];
const MUTED: Color = crate::theme::BASE[4];
const ACCENT: Color = crate::theme::BASE[5];
const ORANGE: Color = crate::theme::BASE[6];

fn layout(busy: bool) -> [Constraint; 6] {
    [
        Constraint::Length(2),
        Constraint::Length(3),
        Constraint::Length(2),
        Constraint::Min(4),
        Constraint::Length(if busy { 2 } else { 1 }),
        Constraint::Length(1),
    ]
}

pub fn ssh_size(width: u16, height: u16, busy: bool, show_log: bool) -> (u16, u16) {
    let parts = Layout::vertical(layout(busy)).split(Rect::new(0, 0, width, height));
    let area = block("").inner(dock_parts(log_parts(parts[3], show_log)[0])[1]);
    (area.width.max(1), area.height.saturating_sub(1).max(1))
}

fn log_parts(area: Rect, visible: bool) -> [Rect; 2] {
    let height = if visible {
        6.min(area.height.saturating_sub(4))
    } else {
        0
    };
    let parts = Layout::vertical([Constraint::Min(0), Constraint::Length(height)]).split(area);
    [parts[0], parts[1]]
}

fn draw_command_log(frame: &mut Frame, app: &App, area: Rect) {
    let records = app.command_log.records();
    let lines = if records.is_empty() {
        vec![Line::from(
            "No commands yet. Output and shell input are not recorded.",
        )]
    } else {
        records
            .iter()
            .skip(
                records
                    .len()
                    .saturating_sub(area.height.saturating_sub(2) as usize),
            )
            .map(|record| {
                let seconds = record.time % 86400;
                Line::from(vec![
                    Span::styled(
                        format!(
                            "{:02}:{:02}:{:02} {} {:.2}s ",
                            seconds / 3600,
                            seconds / 60 % 60,
                            seconds % 60,
                            record.outcome,
                            record.elapsed().as_secs_f64()
                        ),
                        Style::default().fg(if matches!(record.outcome, "RUN" | "OK") {
                            MUTED
                        } else {
                            ORANGE
                        }),
                    ),
                    Span::raw(record.command.clone()),
                ])
            })
            .collect()
    };
    frame.render_widget(
        Paragraph::new(lines).block(block(
            " COMMAND LOG · UTC · Ctrl+L hide · last 100 · no output ",
        )),
        area,
    );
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

fn focused_block(title: impl Into<String>, focused: bool) -> Block<'static> {
    let title = title.into();
    let style = if focused {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(BORDER)
    };
    block(if focused {
        format!(" ACTIVE · {title}")
    } else {
        title
    })
    .border_style(style)
    .title_style(if focused {
        style
    } else {
        Style::default().fg(MUTED)
    })
}

fn selection_style(focused: bool) -> Style {
    if focused {
        Style::default()
            .bg(Color::Rgb(34, 59, 76))
            .fg(TEXT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(PANEL).fg(MUTED)
    }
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
    draw_area(frame, app, area, true, false);
}

pub fn pane_areas(area: Rect) -> [Rect; 2] {
    let parts =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).split(area);
    [parts[0], parts[1]]
}

pub fn draw_split(frame: &mut Frame, left: &App, right: &App, active: usize) {
    let areas = pane_areas(frame.area());
    for index in [1 - active, active] {
        let app = if index == 0 { left } else { right };
        let area = areas[index];
        let focused = index == active;
        frame.render_widget(
            Paragraph::new(format!(
                " {} {} · F11 switch pane · F12 unsplit",
                if focused { "ACTIVE" } else { "      " },
                if index == 0 { "LEFT" } else { "RIGHT" },
            ))
            .style(
                Style::default()
                    .fg(if focused { ACCENT } else { MUTED })
                    .bg(PANEL),
            ),
            Rect::new(area.x, area.y, area.width, area.height.min(1)),
        );
        app.theme.apply(
            frame,
            Rect::new(area.x, area.y, area.width, area.height.min(1)),
            None,
        );
        draw_area(
            frame,
            app,
            Rect::new(
                area.x,
                area.y.saturating_add(1),
                area.width,
                area.height.saturating_sub(1),
            ),
            focused,
            true,
        );
    }
}

fn draw_area(frame: &mut Frame, app: &App, area: Rect, focused: bool, compact: bool) {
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
        app.theme.apply(frame, area, None);
        return;
    }
    let parts = Layout::vertical(layout(app.busy)).split(area);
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
            if app.view == View::Repos {
                app.repos
                    .root
                    .to_str()
                    .unwrap_or("Non-UTF-8 repository folder")
            } else if app.target.context.is_empty() {
                "Select a context…"
            } else {
                &app.target.context
            }
        ))
        .block(block(if app.view == View::Repos {
            " REPOSITORY FOLDER "
        } else {
            " c  CONTEXT "
        }))
        .style(Style::default().fg(ACCENT)),
        target[0],
    );
    frame.render_widget(
        Paragraph::new(format!(
            " {}",
            if app.view == View::Repos {
                app.repos
                    .directory
                    .to_str()
                    .filter(|path| !path.is_empty())
                    .unwrap_or("/")
            } else {
                app.target
                    .namespace
                    .as_deref()
                    .unwrap_or("* all namespaces")
            }
        ))
        .block(block(if app.view == View::Repos {
            " REPOSITORY DIRECTORY "
        } else {
            " n  NAMESPACE "
        })),
        target[1],
    );
    let tabs = if target[0].width + target[1].width < 130 {
        [
            "1",
            "2",
            "3",
            "4",
            "5",
            "6",
            "7",
            "8",
            "9",
            "0 network",
            "f repos",
            "E events",
            "B RBAC",
        ]
    } else {
        [
            "1 overview",
            "2 nodes",
            "3 pods",
            "4 deploy",
            "5 ns",
            "6 metrics",
            "7 quotas",
            "8 argo",
            "9 explorer",
            "0 network",
            "f repos",
            "E events",
            "B RBAC",
        ]
    };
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
    let logs = log_parts(parts[3], app.show_command_log);
    if app.show_command_log {
        draw_command_log(frame, app, logs[1]);
    }
    let terminal_screen =
        (!app.terminals.is_empty()).then(|| terminal_screen_area(dock_parts(logs[0])[1]));
    let body = if app.terminals.is_empty() {
        logs[0]
    } else {
        let panes = dock_parts(logs[0]);
        draw_terminal_dock(frame, app, panes[1], focused);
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
    } else if app.view == View::Repos {
        draw_repos(
            frame,
            app,
            body,
            focused && !app.terminal_focused && app.modal.is_none(),
        );
    } else {
        let list_focused =
            focused && !app.terminal_focused && !app.inspector_focused && app.modal.is_none();
        let inspector_focused =
            focused && !app.terminal_focused && app.inspector_focused && app.modal.is_none();
        let panes = Layout::horizontal(if compact {
            if app.inspector_focused {
                [Constraint::Percentage(0), Constraint::Percentage(100)]
            } else {
                [Constraint::Percentage(100), Constraint::Percentage(0)]
            }
        } else {
            [
                Constraint::Percentage(100 - app.inspector_percent),
                Constraint::Percentage(app.inspector_percent),
            ]
        })
        .split(body);
        let configured = app.configured_view();
        let visible = app.visible();
        let rows = visible.iter().map(|resource| {
            let color = if resource.healthy() {
                Color::Rgb(126, 223, 167)
            } else {
                ORANGE
            };
            let mut cells = if let Some(view) = configured {
                view.columns
                    .iter()
                    .map(|column| {
                        let style = if column.is(crate::views::Builtin::Status) {
                            Style::default().fg(color)
                        } else if column.is(crate::views::Builtin::InternalIp) {
                            Style::default().fg(ACCENT)
                        } else {
                            Style::default()
                        };
                        Line::styled(column.resource(resource), style)
                    })
                    .collect()
            } else {
                vec![
                    Line::from(resource.identity()),
                    Line::styled(resource.status.clone(), Style::default().fg(color)),
                ]
            };
            if configured.is_none() && app.kind == Kind::Nodes {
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
                let cost = &resource.raw["kubeCommanderCost"];
                cells.push(Line::from(cost["monthly"].as_f64().map_or_else(
                    || "N/A".into(),
                    |amount| format!("{} {amount:.2}", cost["currency"].as_str().unwrap_or("")),
                )));
            } else if configured.is_none() && app.kind == Kind::Network {
                cells.push(Line::from(resource.summary.clone()));
            } else if configured.is_none() && app.kind == Kind::Argo {
                cells.push(Line::from(
                    resource.raw["kind"]
                        .as_str()
                        .unwrap_or("Unknown")
                        .to_owned(),
                ));
            } else if configured.is_none() && matches!(app.view, View::Events | View::Rbac) {
                cells.push(Line::from(resource.summary.clone()));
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
            if app.view == View::Events {
                "EVENTS · F filters".into()
            } else if app.view == View::Rbac {
                "RBAC · F subject · ! caveats".into()
            } else if app.kind == Kind::Custom {
                app.custom_type.label()
            } else if app.kind == Kind::Network {
                format!("NETWORK · b {}", app.network_filter.label())
            } else {
                app.kind.resource().to_uppercase()
            },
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
        let (widths, headers) = if let Some(view) = configured {
            (
                view_widths(view),
                view.columns
                    .iter()
                    .map(crate::views::Column::header)
                    .collect(),
            )
        } else if matches!(app.view, View::Events | View::Rbac) {
            (
                vec![
                    Constraint::Percentage(35),
                    Constraint::Percentage(15),
                    Constraint::Percentage(50),
                ],
                vec!["NAME / NAMESPACE", "TYPE / GRANT", "REASON / TIME / RULES"],
            )
        } else if app.kind == Kind::Nodes {
            (
                vec![
                    Constraint::Min(18),
                    Constraint::Length(18),
                    Constraint::Length(15),
                    Constraint::Length(15),
                ],
                vec![" NAME", "STATUS", "INTERNAL IP", "EST. / MONTH"],
            )
        } else if app.kind == Kind::Network {
            (
                vec![
                    Constraint::Percentage(35),
                    Constraint::Percentage(20),
                    Constraint::Percentage(45),
                ],
                vec![" NAME / NAMESPACE", "STATUS", "TYPE / HOST / ENDPOINT"],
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
            .block(focused_block(title, list_focused))
            .column_spacing(1)
            .row_highlight_style(selection_style(list_focused))
            .highlight_symbol(if list_focused { "▎ " } else { "  " });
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
        let mode = if app.inspector_relations {
            "RELATIONS"
        } else if app.inspector_raw {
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
                    focused_block(
                        format!(" {mode} · v toggle · o relations · {focus} "),
                        inspector_focused,
                    )
                    .title_bottom(Line::styled(
                        " PgUp/PgDn scroll · F3 full JSON ",
                        Style::default().fg(MUTED),
                    )),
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
        let label = session.origin.label();
        if let Some(error) = &session.error {
            format!(" {label} error: {error}")
        } else if let Some(code) = session.exit_code {
            format!(" {label} exited with status {code} · Ctrl+] close tab")
        } else {
            format!(
                " {} · {} · commands run with your permissions",
                session.state(),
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
        " F7 resources   F8 shell   F9 sessions   Ctrl+PgUp/PgDn tabs   Ctrl+C interrupt   Ctrl+] stop/close"
    } else if app.busy && !app.mutating {
        if app.kind == Kind::Network && app.view == View::Resources {
            " b type   / text filter   1–9 / 0 network   c context   Esc cancel read"
        } else {
            " 1–9 / 0 network   c context   Esc cancel read"
        }
    } else if app.view == View::Overview {
        " ←→ health cards · Enter list   ↑↓ warnings · Enter detail   i components   6 metrics"
    } else if matches!(app.view, View::Events | View::Rbac) {
        " F filters/subject   Ctrl+S sort   Enter full evidence   D diagnostic preview"
    } else if app.view == View::Repos {
        " Enter open   Backspace parent   e editor   d diff   Space Git/PR   / filter"
    } else if app.view == View::Metrics {
        " t group   s sort   h range   [ ] chart   f Grafana   Enter snapshot"
    } else {
        match app.kind {
            Kind::Nodes => " Space actions   s SSH   S command   d drain   x cordon   u uncordon",
            Kind::Pods => " Space actions   l logs   e exec   p forward",
            Kind::Deployments => " Space actions   R restart   Enter details",
            Kind::Namespaces => " Enter use namespace   a all namespaces",
            Kind::ResourceQuotas => " e edit quota   Space actions   Enter details",
            Kind::Argo => " / filter type / OutOfSync / phase   i API sources   Enter JSON",
            Kind::Custom => {
                " b type (Jobs/CronJobs/storage/CRDs)   Enter browse CRD   Space actions"
            }
            Kind::Network => " b type   / hostname/text   o route/backend trace   i API sources",
        }
    };
    frame.render_widget(
        Paragraph::new(if app.terminal_focused && !app.terminals.is_empty() {
            hints.to_string()
        } else {
            format!(
                " F7 shell   F9 sessions   L links   T theme   Ctrl+L log{hints}{}   r refresh   ? help   q quit",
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
    app.theme.apply(frame, area, terminal_screen);
    if focused && let Some(modal) = &app.modal {
        draw_modal(frame, app, modal, area);
    }
}

fn terminal_screen_area(area: Rect) -> Rect {
    let inner = block("").inner(area);
    Rect::new(
        inner.x,
        (inner.y + 1).min(inner.bottom()),
        inner.width,
        inner.height.saturating_sub(1),
    )
}

fn draw_terminal_dock(frame: &mut Frame, app: &App, area: Rect, focused: bool) {
    let Some(session) = app.terminal() else {
        return;
    };
    let forwarding =
        matches!(&session.origin,crate::ssh_terminal::Origin::Ssh(plan) if plan.forward_agent);
    let unverified = matches!(&session.origin,crate::ssh_terminal::Origin::Ssh(plan) if plan.host_key_checking_disabled);
    let focused = focused && app.terminal_focused && app.modal.is_none();
    let terminal =
        focused_block(" TERMINALS · F7 focus · F8 new tab ", focused).title_bottom(Line::styled(
            format!(
                " {}{}{} ",
                if unverified {
                    "WARNING: host identity verification disabled · "
                } else {
                    ""
                },
                session.origin.title(),
                if forwarding {
                    " · WARNING: agent forwarding enabled"
                } else {
                    ""
                }
            ),
            Style::default().fg(if forwarding || unverified {
                ORANGE
            } else {
                MUTED
            }),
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
                "{} {} {}",
                index + 1,
                session.origin.label(),
                session.state(),
            )
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Tabs::new(tabs)
            .select(app.terminal_selected)
            .style(Style::default().fg(MUTED))
            .highlight_style(if focused {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(MUTED)
            }),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    draw_terminal_screen(
        frame,
        session.parser.screen(),
        terminal_screen_area(area),
        focused,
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
                .set_symbol(if contents.is_empty() { " " } else { contents })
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
            Paragraph::new(if app.target.context.is_empty() {
                format!(
                    "{}\n\n{}\n\nc choose context · r retry · F1 configuration help\n\nUse --kubeconfig /path/to/config to select a file.\nKUBECONFIG is optional when using ~/.kube/config.\nNo cluster is queried until you choose a context.",
                    if app.busy { "Reading kubeconfig contexts…" } else { "No context selected." },
                    if app.demo {
                        "Offline demo · no kubeconfig required".into()
                    } else {
                        crate::config::kubeconfig_source(app.kubeconfig.as_deref())
                    },
                )
            } else if app.busy {
                "Loading overview…".into()
            } else {
                "No overview. Press r to retry.".into()
            })
            .wrap(Wrap { trim: false })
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
    let card_height = 5;
    // Cards, capacity and warnings, plus the controllers/storage row: a one-line
    // strip at minimum, the detailed row when the terminal is tall enough.
    let strip_height = 3;
    let inventory_height = 6;
    let dashboard_height = card_height * 2 + 8 + strip_height + 1;
    let full_height = card_height * 2 + 8 + inventory_height + 1;
    let fields = [
        format!("Context: {}", app.target.context),
        format!("Cluster: {}", cluster_info_value(&overview.cluster.name)),
        format!(
            "Kubernetes: {}",
            cluster_info_value(&overview.cluster.version)
        ),
    ];
    let mut info_lines = vec![Line::default()];
    let width = usize::from(area.width.saturating_sub(2));
    for field in fields {
        let line = info_lines.last_mut().expect("Cluster info has a line");
        if line.width() > 0 && line.width() + 3 + Line::from(field.as_str()).width() > width {
            info_lines.push(Line::from(field));
        } else {
            if line.width() > 0 {
                line.spans.push(Span::raw(" · "));
            }
            line.spans.push(Span::raw(field));
        }
    }
    let info_height = info_lines.len() as u16 + 2;
    let bordered = area.height > dashboard_height + 4 + info_height;
    let parts = Layout::vertical([
        Constraint::Length(if bordered { info_height } else { 1 }),
        Constraint::Min(0),
    ])
    .spacing(u16::from(bordered))
    .split(area);
    if bordered {
        frame.render_widget(
            Paragraph::new(info_lines)
                .style(Style::default().fg(ACCENT))
                .block(block(if app.demo {
                    " CLUSTER INFO · API server · DEMO "
                } else {
                    " CLUSTER INFO · API server "
                })),
            parts[0],
        );
    } else {
        frame.render_widget(
            Paragraph::new(format!(
                "Kubernetes: {} · Cluster: {}{}",
                cluster_info_value(&overview.cluster.version),
                cluster_info_value(&overview.cluster.name),
                if app.demo { " · DEMO" } else { "" },
            ))
            .style(Style::default().fg(ACCENT)),
            parts[0],
        );
    }
    area = parts[1];
    if area.height >= 12 {
        // The components panel needs at least 3 rows, plus 1 for the gap when
        // there is room for one; derive both from the same reservation.
        let reserved = if area.height >= full_height + 3 {
            full_height
        } else if area.height >= dashboard_height + 3 {
            dashboard_height
        } else {
            8
        };
        let gap = u16::from(reserved != 8 && area.height >= reserved + 4);
        let lines = component_lines(
            &overview.components,
            area.width.saturating_sub(2),
            usize::from(area.height.saturating_sub(reserved + 2 + gap)),
        );
        let title = overview.components.data().map_or_else(
            || " DETECTED COMPONENTS · i details ".into(),
            |components| {
                format!(
                    " DETECTED COMPONENTS · {} {} · i all/evidence ",
                    components.len(),
                    if overview.components.is_loading() {
                        "loaded"
                    } else {
                        "detected"
                    },
                )
            },
        );
        let parts = Layout::vertical([
            Constraint::Length(lines.len() as u16 + 2),
            Constraint::Min(0),
        ])
        .spacing(gap)
        .split(area);
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(ACCENT))
                .block(block(title)),
            parts[0],
        );
        area = parts[1];
    }
    if area.height < dashboard_height {
        draw_compact_overview(frame, app, overview, area);
        return;
    }
    let detailed = area.height >= full_height;
    let sections = Layout::vertical([
        Constraint::Length(card_height),
        Constraint::Length(card_height),
        Constraint::Length(if detailed {
            inventory_height
        } else {
            strip_height
        }),
        Constraint::Min(6),
    ])
    .spacing(1)
    .split(area);
    if detailed {
        draw_inventory(frame, app, overview, sections[2]);
    } else {
        draw_inventory_strip(frame, app, overview, sections[2]);
    }
    let cards = Layout::horizontal([Constraint::Ratio(1, 3); 3])
        .spacing(1)
        .split(sections[0]);
    stat_card(
        frame,
        app,
        cards[0],
        DashboardCard::Nodes,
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
        DashboardCard::Pods,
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
        DashboardCard::Deployments,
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
        .split(sections[3]);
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

fn cluster_info_value(section: &Availability<String>) -> &str {
    if let Some(value) = section.data() {
        value
    } else if section.is_loading() {
        "Loading…"
    } else {
        "Unavailable (F3 details)"
    }
}

fn component_lines(
    section: &Availability<Vec<crate::components::Component>>,
    width: u16,
    max_rows: usize,
) -> Vec<Line<'static>> {
    let Some(components) = section.data().filter(|components| !components.is_empty()) else {
        return vec![Line::from(if section.is_loading() {
            "Scanning pods…".into()
        } else if let Some(reason) = section.reason() {
            format!("Unavailable: {reason}")
        } else {
            "No matching signals in scanned pods · not proof of absence".into()
        })];
    };
    let mut rows = Vec::new();
    if section.is_loading() {
        rows.push(("PARTIAL · scanning pods…".into(), 0));
    }
    let mut row = String::new();
    let mut count = 0;
    let mut row_width = 0;
    for component in components {
        let name = format!(
            "{}{}",
            component.name,
            if component.signal == crate::components::Signal::NamespaceHint {
                "?"
            } else {
                ""
            }
        );
        let name_width = Line::raw(&name).width();
        if count > 0 && row_width + 3 + name_width > usize::from(width) {
            rows.push((std::mem::take(&mut row), count));
            count = 0;
            row_width = 0;
        }
        if count > 0 {
            row.push_str(" · ");
            row_width += 3;
        }
        row.push_str(&name);
        row_width += name_width;
        count += 1;
    }
    rows.push((row, count));
    if rows.len() > max_rows {
        rows.truncate(max_rows.saturating_sub(1));
        let shown = rows.iter().map(|(_, count)| count).sum::<usize>();
        rows.push((
            format!(
                "+{} more · i shows all components",
                components.len() - shown
            ),
            0,
        ));
    }
    rows.into_iter().map(|(row, _)| Line::from(row)).collect()
}

/// The controllers and storage row of the Overview dashboard.
fn draw_inventory(frame: &mut Frame, app: &App, overview: &Overview, area: Rect) {
    let halves = Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
        .spacing(1)
        .split(area);
    let controllers = vec![
        inventory_line(
            app,
            DashboardCard::StatefulSets,
            "StatefulSets",
            &overview.statefulsets,
            replica_text,
        ),
        inventory_line(
            app,
            DashboardCard::DaemonSets,
            "DaemonSets",
            &overview.daemonsets,
            replica_text,
        ),
        inventory_line(
            app,
            DashboardCard::ReplicaSets,
            "ReplicaSets",
            &overview.replicasets,
            replica_text,
        ),
        inventory_line(app, DashboardCard::Jobs, "Jobs", &overview.jobs, job_text),
    ];
    let storage = vec![
        inventory_line(
            app,
            DashboardCard::VolumeClaims,
            "PVCs",
            &overview.volume_claims,
            claim_text,
        ),
        inventory_line(
            app,
            DashboardCard::Volumes,
            "PVs",
            &overview.volumes,
            volume_text,
        ),
        Line::styled(" PVs are cluster-wide", Style::default().fg(MUTED)),
    ];
    frame.render_widget(
        Paragraph::new(controllers).block(dashboard_block(
            app,
            " ▦ CONTROLLERS · workload scope ",
            &DashboardCard::ALL[3..7],
        )),
        halves[0],
    );
    frame.render_widget(
        Paragraph::new(storage).block(dashboard_block(
            app,
            " ▤ STORAGE ",
            &DashboardCard::ALL[7..],
        )),
        halves[1],
    );
}

/// The controllers and storage row squeezed into one line, for terminals too
/// short for [`draw_inventory`].
fn draw_inventory_strip(frame: &mut Frame, app: &App, overview: &Overview, area: Rect) {
    let segments = [
        strip_segment(
            app,
            DashboardCard::StatefulSets,
            "STS",
            &overview.statefulsets,
            replica_short,
        ),
        strip_segment(
            app,
            DashboardCard::DaemonSets,
            "DS",
            &overview.daemonsets,
            replica_short,
        ),
        strip_segment(
            app,
            DashboardCard::ReplicaSets,
            "RS",
            &overview.replicasets,
            replica_short,
        ),
        strip_segment(app, DashboardCard::Jobs, "Jobs", &overview.jobs, job_short),
        strip_segment(
            app,
            DashboardCard::VolumeClaims,
            "PVC",
            &overview.volume_claims,
            claim_short,
        ),
        strip_segment(
            app,
            DashboardCard::Volumes,
            "PV",
            &overview.volumes,
            volume_short,
        ),
    ];
    let mut spans = Vec::new();
    for (index, segment) in segments.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("   "));
        }
        spans.extend(segment);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).block(dashboard_block(
            app,
            " ▦ CONTROLLERS & STORAGE · ready / bound · enlarge for detail ",
            &DashboardCard::ALL[3..],
        )),
        area,
    );
}

/// The Overview for terminals too short for dashboard cards. Lists every
/// summary one per line when there is room, otherwise flows them across the
/// width; the key hint stays on the last row either way.
fn draw_compact_overview(frame: &mut Frame, app: &App, overview: &Overview, area: Rect) {
    let muted = Style::default().fg(MUTED);
    let summaries: [(&str, Span<'static>); DashboardCard::ALL.len()] = [
        (
            "Nodes",
            summary_span(app, &overview.nodes, |d| {
                (
                    format!("{}/{} Ready", d.ready, d.total),
                    d.ready < d.total || d.cordoned > 0,
                )
            }),
        ),
        (
            "Pods",
            summary_span(app, &overview.pods, |d| {
                (
                    format!("{} total · {} unhealthy", d.total, d.unhealthy),
                    d.unhealthy > 0,
                )
            }),
        ),
        (
            "Deployments",
            summary_span(app, &overview.deployments, |d| {
                (
                    format!("{} total · {} progressing", d.total, d.progressing),
                    d.progressing > 0,
                )
            }),
        ),
        (
            "StatefulSets",
            summary_span(app, &overview.statefulsets, replica_text),
        ),
        (
            "DaemonSets",
            summary_span(app, &overview.daemonsets, replica_text),
        ),
        (
            "ReplicaSets",
            summary_span(app, &overview.replicasets, replica_text),
        ),
        ("Jobs", summary_span(app, &overview.jobs, job_text)),
        (
            "PVCs",
            summary_span(app, &overview.volume_claims, claim_text),
        ),
        ("PVs", summary_span(app, &overview.volumes, volume_text)),
    ];
    let rows = usize::from(area.height.saturating_sub(2));
    let width = usize::from(area.width.saturating_sub(2));
    let hint = Line::styled(
        "←→ choose · Enter open · i components · F3 snapshot · 6 Metrics",
        muted,
    );
    let title = Line::styled("OVERVIEW · enlarge terminal for dashboard cards", muted);
    let mut lines = if rows >= summaries.len() + 3 {
        let mut lines = vec![title];
        for (card, (label, value)) in DashboardCard::ALL.into_iter().zip(summaries) {
            let mut spans = card_label(app, card, label, 13);
            spans.insert(0, Span::raw(" "));
            spans.push(value);
            lines.push(Line::from(spans));
        }
        lines.push(Line::default());
        lines
    } else {
        let mut lines = vec![Line::default()];
        for (card, (label, value)) in DashboardCard::ALL.into_iter().zip(summaries) {
            let mut segment = card_label(app, card, label, label.len() + 1);
            segment.push(value);
            let segment = Line::from(segment);
            let line = lines.last_mut().expect("Compact overview has a line");
            if line.width() > 0 && line.width() + 3 + segment.width() > width {
                lines.push(segment);
            } else {
                if line.width() > 0 {
                    line.spans.push(Span::styled(" │ ", muted));
                }
                line.spans.extend(segment.spans);
            }
        }
        if rows > lines.len() + 1 {
            lines.insert(0, title);
        }
        lines
    };
    lines.truncate(rows.saturating_sub(1));
    lines.push(hint);
    frame.render_widget(
        Paragraph::new(lines).block(block(" CLUSTER AT A GLANCE ")),
        area,
    );
}

/// A card's border, marked active while one of its entries is selected.
fn dashboard_block(app: &App, title: &'static str, cards: &[DashboardCard]) -> Block<'static> {
    let selected = app
        .dashboard_card()
        .is_some_and(|card| cards.contains(&card));
    focused_block(title, selected).title_bottom(Line::styled(
        " ←→ choose · Enter open ",
        Style::default().fg(MUTED),
    ))
}

/// A summary's label padded to `width`, highlighted while its card is selected.
fn card_label(app: &App, card: DashboardCard, label: &str, width: usize) -> Vec<Span<'static>> {
    let style = if app.dashboard_card() == Some(card) {
        Style::default()
            .fg(ACCENT)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::default().fg(MUTED)
    };
    vec![
        Span::styled(label.to_string(), style),
        Span::raw(" ".repeat(width.saturating_sub(label.len()))),
    ]
}

/// One labelled summary of the controllers and storage strip.
fn strip_segment<T>(
    app: &App,
    card: DashboardCard,
    label: &str,
    section: &Availability<T>,
    render: fn(&T) -> (String, bool),
) -> Vec<Span<'static>> {
    let mut spans = card_label(app, card, label, label.len() + 1);
    spans.push(summary_span(app, section, render));
    spans
}

/// A summary value coloured by its state:
/// a spinner while loading, orange when it needs attention or is unavailable.
fn summary_span<T>(
    app: &App,
    section: &Availability<T>,
    render: fn(&T) -> (String, bool),
) -> Span<'static> {
    let (text, color) = match section.data() {
        Some(data) => {
            let (text, attention) = render(data);
            if section.is_partial() {
                (format!("{text} · PARTIAL"), MUTED)
            } else {
                (text, if attention { ORANGE } else { TEXT })
            }
        }
        None if section.is_loading() => (format!("{} Loading", spinner(app)), MUTED),
        None => (unavailable(section), ORANGE),
    };
    Span::styled(text, Style::default().fg(color))
}

fn replica_short(d: &ReplicaSummary) -> (String, bool) {
    if d.total == d.idle {
        return ("none".into(), false);
    }
    (format!("{}/{}", d.ready, d.total - d.idle), d.degraded > 0)
}

fn job_short(d: &JobSummary) -> (String, bool) {
    let text = if d.failed > 0 {
        format!("{} failed", d.failed)
    } else if d.active > 0 {
        format!("{} active", d.active)
    } else if d.total == 0 {
        "none".into()
    } else {
        format!("{} done", d.succeeded)
    };
    (text, d.failed > 0)
}

fn claim_short(d: &ClaimSummary) -> (String, bool) {
    (format!("{}/{}", d.bound, d.total), d.pending + d.lost > 0)
}

fn volume_short(d: &VolumeSummary) -> (String, bool) {
    (format!("{}/{}", d.bound, d.total), d.failed > 0)
}

/// One labelled row of the controllers or storage card. `render` returns the
/// counts and whether they need attention.
fn inventory_line<T>(
    app: &App,
    card: DashboardCard,
    label: &str,
    section: &Availability<T>,
    render: fn(&T) -> (String, bool),
) -> Line<'static> {
    let mut spans = card_label(app, card, label, 13);
    spans.insert(0, Span::raw(" "));
    spans.push(summary_span(app, section, render));
    Line::from(spans)
}

/// Appends ` · {count} {label}` for each non-zero count.
fn with_counts(mut text: String, counts: &[(usize, &str)]) -> String {
    for (count, label) in counts {
        if *count > 0 {
            text.push_str(&format!(" · {count} {label}"));
        }
    }
    text
}

fn replica_text(d: &ReplicaSummary) -> (String, bool) {
    if d.total == 0 {
        return ("none".into(), false);
    }
    let text = with_counts(
        format!("{}/{} ready", d.ready, d.total - d.idle),
        &[(d.degraded, "degraded"), (d.idle, "idle")],
    );
    (text, d.degraded > 0)
}

fn job_text(d: &JobSummary) -> (String, bool) {
    if d.total == 0 {
        return ("none".into(), false);
    }
    let text = with_counts(
        format!(
            "{} active · {} complete · {} failed",
            d.active, d.succeeded, d.failed
        ),
        &[(d.suspended, "suspended")],
    );
    (text, d.failed > 0)
}

fn claim_text(d: &ClaimSummary) -> (String, bool) {
    if d.total == 0 {
        return ("none".into(), false);
    }
    let text = with_counts(
        format!("{}/{} bound", d.bound, d.total),
        &[(d.pending, "pending"), (d.lost, "lost")],
    );
    (text, d.pending + d.lost > 0)
}

fn volume_text(d: &VolumeSummary) -> (String, bool) {
    if d.total == 0 {
        return ("none".into(), false);
    }
    let text = with_counts(
        format!("{}/{} bound", d.bound, d.total),
        &[
            (d.available, "available"),
            (d.pending, "pending"),
            (d.released, "released"),
            (d.failed, "failed"),
        ],
    );
    (text, d.failed > 0)
}

fn stat_card<T>(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    card: DashboardCard,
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
            .block(dashboard_block(app, title, &[card])),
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

fn view_widths(view: &crate::views::View) -> Vec<Constraint> {
    let total = view.columns.iter().map(crate::views::Column::weight).sum();
    view.columns
        .iter()
        .map(|column| Constraint::Ratio(column.weight(), total))
        .collect()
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
        let configured = app.views_config.metrics(app.metric_group);
        crate::views::sort_usage(
            configured,
            &mut rows,
            app.metric_group == 1,
            app.preferences.sorts.get(&app.view_key()),
        );
        let rows = rows.iter().map(|row| {
            Row::new(if let Some(view) = configured {
                view.columns
                    .iter()
                    .map(|column| column.usage(row, app.metric_group == 1))
                    .collect()
            } else {
                vec![
                    row.identity(),
                    format!("{:.3}", row.cpu_cores),
                    format!("{:.1}", row.memory_bytes / 1048576.0),
                    format!("{} {}", row.timestamp, row.window),
                ]
            })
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
        let (widths, headers) = if let Some(view) = configured {
            (
                view_widths(view),
                view.columns
                    .iter()
                    .map(crate::views::Column::header)
                    .collect(),
            )
        } else {
            (
                vec![
                    Constraint::Percentage(42),
                    Constraint::Length(9),
                    Constraint::Length(12),
                    Constraint::Min(10),
                ],
                vec!["NAME", "CPU cores", "RAM MiB", "SAMPLE / WINDOW"],
            )
        };
        let table = Table::new(rows, widths)
            .header(Row::new(headers).style(Style::default().fg(MUTED)))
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

fn draw_modal(frame: &mut Frame, app: &App, modal: &Modal, bounds: Rect) {
    let area = match modal {
        Modal::Themes { .. } => popup(bounds, 62, crate::theme::Theme::ALL.len() as u16 + 4),
        Modal::LogStream(_) => popup(bounds, bounds.width.saturating_sub(2), bounds.height),
        Modal::Session { .. } => popup(bounds, 110, bounds.height.saturating_sub(2)),
        Modal::Confirm { .. } => popup(bounds, 90, 18),
        Modal::Actions { items, .. }
            if items
                .iter()
                .any(|(_, action)| matches!(action, crate::app::QuickAction::NetworkFilter(_))) =>
        {
            popup(bounds, 64, items.len() as u16 + 2)
        }
        Modal::Actions { items, .. } => popup(bounds, 64, items.len() as u16 + 2),
        _ => popup(bounds, 110, bounds.height.saturating_sub(6)),
    };
    frame.render_widget(Clear, area);
    match modal {
        Modal::Form(form) => {
            let inner = area.inner(ratatui::layout::Margin::new(1, 1));
            frame.render_widget(
                block(format!(" {} ", form.title)).title_bottom(
                    " Tab fields · Ctrl+U clear · Ctrl+S apply · PgUp/Down preview · Esc cancel ",
                ),
                area,
            );
            let parts = Layout::vertical([
                Constraint::Min(1),
                Constraint::Length((form.fields.len() * 3) as u16),
                Constraint::Length(3),
            ])
            .split(inner);
            frame.render_widget(
                Paragraph::new(form.preview.clone())
                    .wrap(Wrap { trim: false })
                    .scroll((form.scroll, 0))
                    .style(Style::default().fg(MUTED)),
                parts[0],
            );
            let fields =
                Layout::vertical(vec![Constraint::Length(3); form.fields.len()]).split(parts[1]);
            for (index, (label, value)) in form.fields.iter().enumerate() {
                frame.render_widget(
                    Paragraph::new(value.clone()).block(block(*label).border_style(
                        Style::default().fg(if index == form.selected {
                            ACCENT
                        } else {
                            BORDER
                        }),
                    )),
                    fields[index],
                );
            }
            frame.render_widget(
                Paragraph::new(form.error.clone())
                    .style(Style::default().fg(ORANGE))
                    .wrap(Wrap { trim: false }),
                parts[2],
            );
        }
        Modal::Themes { selected, .. } => {
            let items = crate::theme::Theme::ALL
                .iter()
                .map(|theme| ListItem::new(theme.label()))
                .collect::<Vec<_>>();
            frame.render_stateful_widget(
                List::new(items)
                    .block(
                        block(" THEME · live preview ")
                            .title_bottom(" arrows preview · Enter keep · Esc revert "),
                    )
                    .highlight_style(selection_style(true))
                    .highlight_symbol(" > "),
                area,
                &mut ListState::default().with_selected(Some(*selected)),
            );
        }
        Modal::SshConnect {
            context,
            resource,
            manual,
            input,
            error,
        } => {
            let parts = Layout::vertical([
                Constraint::Length(6),
                Constraint::Length(3),
                Constraint::Min(2),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!(
                    "Context: {context}\nSelected Node: {}\nMode: {}\nTab / Left / Right changes the destination mode.",
                    resource.as_ref().map(|node| node.name.as_str()).unwrap_or("(none)"),
                    if *manual { "MANUAL IP · no Kubernetes identity check" } else { "SELECTED NODE · UID and InternalIP rechecked" },
                )).wrap(Wrap { trim: false }).block(focused_block(" SSH DESTINATION ", true)),
                parts[0],
            );
            frame.render_widget(
                Paragraph::new(if *manual {
                    input.as_str()
                } else {
                    "Use the selected Node above"
                })
                .block(block(if *manual {
                    " ENTER IPv4 / IPv6 ADDRESS "
                } else {
                    " CONFIRM SELECTED NODE "
                })),
                parts[1],
            );
            frame.render_widget(
                Paragraph::new(format!(
                    "{error}\nCtrl+S connect · Ctrl+U clear IP · Esc cancel\nManual IP works without Node registration or Kubernetes API access; uses this context's configured SSH route and your permissions."
                )).wrap(Wrap { trim: false }).style(Style::default().fg(ORANGE)),
                parts[2],
            );
        }
        Modal::Links {
            items,
            tab,
            query,
            selected,
            notice,
        } => {
            let parts = Layout::vertical([
                Constraint::Length(3),
                Constraint::Length(1),
                Constraint::Min(2),
                Constraint::Length(5),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!("Context: {} · filter: {query}", app.target.context))
                    .block(focused_block(" LINKS ", true)),
                parts[0],
            );
            frame.render_widget(
                Tabs::new(crate::links::Tab::ALL.map(|tab| {
                    format!(
                        "{} ({})",
                        tab.label(),
                        items.iter().filter(|link| tab.contains(link)).count()
                    )
                }))
                .select(tab.index())
                .style(Style::default().fg(MUTED))
                .highlight_style(selection_style(true)),
                parts[1],
            );
            let visible = items
                .iter()
                .filter(|link| tab.contains(link) && link.matches(query))
                .collect::<Vec<_>>();
            if visible.is_empty() {
                frame.render_widget(
                    Paragraph::new(if !items.iter().any(|link| tab.contains(link)) {
                        "This tab has no links. Switch with Tab / Left / Right. Add personal/global bookmarks to links.json; cluster links come from contexts and loaded HTTPProxy resources in Network."
                    } else {
                        "No links match this filter."
                    }).wrap(Wrap { trim: false }),
                    parts[2],
                );
            } else {
                let mut state = ListState::default().with_selected(Some(*selected));
                frame.render_stateful_widget(
                    List::new(visible.iter().map(|link| {
                        ListItem::new(vec![
                            Line::from(format!("{} · {}", link.scope, link.name)),
                            Line::styled(link.url.clone(), Style::default().fg(MUTED)),
                        ])
                    }))
                    .highlight_style(selection_style(true))
                    .highlight_symbol(" > "),
                    parts[2],
                    &mut state,
                );
            }
            frame.render_widget(
                Paragraph::new(format!("{notice}\nTab / ←→ category · type to filter · ↑↓ select · Enter open · Esc close\nBrowser authentication uses your existing browser session."))
                    .wrap(Wrap { trim: false }).style(Style::default().fg(ACCENT)),
                parts[3],
            );
        }
        Modal::SshCommand {
            context,
            resource,
            input,
            error,
        } => {
            let parts = Layout::vertical([
                Constraint::Length(6),
                Constraint::Length(3),
                Constraint::Min(2),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!(
                    "Context: {context}\nNode: {}\nUID: {}\nThe node identity and InternalIP are rechecked before execution.",
                    resource.name, resource.uid,
                ))
                .wrap(Wrap { trim: false })
                .block(block(" RUN REMOTE SSH COMMAND ")),
                parts[0],
            );
            let offset = input
                .chars()
                .count()
                .saturating_sub(parts[1].width.saturating_sub(3) as usize);
            frame.render_widget(
                Paragraph::new(input.as_str())
                    .scroll((0, offset.min(u16::MAX as usize) as u16))
                    .block(block(" COMMAND · e.g. uptime or ls /tmp ")),
                parts[1],
            );
            frame.render_widget(
                Paragraph::new(format!(
                    "{error}\nCtrl+S execute · Ctrl+U clear · Esc cancel\nRuns with your remote login permissions; shell commands can modify the node. Output and exit status remain in the tab; Ctrl+] closes it."
                ))
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(ORANGE)),
                parts[2],
            );
        }
        Modal::RepoForm(form) => {
            let parts = Layout::vertical([
                Constraint::Length(4),
                Constraint::Min(2),
                Constraint::Length(3),
            ])
            .split(area);
            frame.render_widget(Paragraph::new(format!(
                "{}\nRepo: {}\nExplicit action only. Commit uses staged files and Git hooks; publishing requires RUN.",
                form.action.label(), form.browser.repo.as_ref().map(|path| path.display().to_string()).unwrap_or_default()
            )).block(block(" REPOSITORY ACTION ")).wrap(Wrap { trim: false }), parts[0]);
            let mut state = ListState::default().with_selected(Some(form.selected));
            frame.render_stateful_widget(
                List::new(
                    form.fields
                        .iter()
                        .map(|(label, value)| ListItem::new(format!("{label}: {value}"))),
                )
                .highlight_style(Style::default().fg(ACCENT).bg(BORDER))
                .highlight_symbol(" > "),
                parts[1],
                &mut state,
            );
            frame.render_widget(
                Paragraph::new(format!(
                    "{}\nTab fields · Ctrl+S confirm · Esc cancel",
                    form.error
                ))
                .style(Style::default().fg(ORANGE)),
                parts[2],
            );
        }
        Modal::Session { editor } => {
            let parts = Layout::vertical([
                Constraint::Length(if editor.is_utility() { 9 } else { 6 }),
                Constraint::Min(2),
                Constraint::Length(5),
            ])
            .split(area);
            frame.render_widget(
                Paragraph::new(format!(
                    "Context: {}\n\n{}",
                    editor.context,
                    editor.explanation()
                ))
                .wrap(Wrap { trim: false })
                .block(block(format!(" {} ", editor.title()))),
                parts[0],
            );
            let items = editor
                .fields
                .iter()
                .map(|field| {
                    ListItem::new(vec![
                        Line::styled(
                            format!("{} · {}", field.label, field.hint()),
                            Style::default().fg(MUTED),
                        ),
                        Line::from(format!("  {}", field.value)),
                    ])
                })
                .collect::<Vec<_>>();
            let mut state = ListState::default().with_selected(Some(editor.selected));
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol(" > ")
                    .highlight_style(Style::default().fg(ACCENT).bg(BORDER)),
                parts[1],
                &mut state,
            );
            frame.render_widget(
                Paragraph::new(format!("{}\nTab/Up/Down field · Left/Right choice · Ctrl+S start · Esc cancel\n{}", editor.error,
                    if editor.is_utility() { "Creation requires RUN. exit requests deletion; interrupted cleanup may leave the pod." }
                    else { "F9 lists sessions · Ctrl+] stops/closes the focused session" }))
                    .wrap(Wrap { trim: false }).style(Style::default().fg(ORANGE)).block(block(" EXPLICIT SESSION START ")),
                parts[2],
            );
        }
        Modal::Sessions { selected } => {
            let items = if app.terminals.is_empty() {
                vec![ListItem::new(
                    "No sessions. e in Pods opens exec; p opens port-forward; F8 opens a local shell.",
                )]
            } else {
                app.terminals
                    .iter()
                    .map(|session| {
                        ListItem::new(vec![
                            Line::styled(
                                format!("{} · {}", session.origin.label(), session.state()),
                                Style::default().fg(ACCENT),
                            ),
                            Line::from(session.origin.title()),
                        ])
                    })
                    .collect()
            };
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(items)
                    .block(block(
                        " SESSIONS · Enter focus · Delete stop/close · Esc back ",
                    ))
                    .highlight_symbol(" > ")
                    .highlight_style(Style::default().fg(ACCENT).bg(BORDER)),
                area,
                &mut state,
            );
        }
        Modal::Types {
            items,
            selected,
            query,
            loading,
            error,
        } => {
            let parts = Layout::vertical([Constraint::Min(1), Constraint::Length(4)]).split(area);
            let options = items
                .iter()
                .filter(|ty| ty.label().to_lowercase().contains(&query.to_lowercase()))
                .map(|ty| {
                    ListItem::new(format!(
                        "{} · {}",
                        ty.label(),
                        if ty.namespaced {
                            "namespaced"
                        } else {
                            "cluster-scoped"
                        }
                    ))
                })
                .collect::<Vec<_>>();
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(options)
                    .block(block(format!(
                        " EXPLORER · {query} · type to search · Enter select · Esc back "
                    )))
                    .highlight_symbol(" > ")
                    .highlight_style(Style::default().fg(ACCENT).bg(BORDER)),
                parts[0],
                &mut state,
            );
            let notice = if *loading {
                "Discovering API resources… You can search now. Enter can open a built-in type without waiting."
            } else if error.is_empty() {
                "Discovery complete. Search by kind, plural (nodepools), or API group. Listing CRD definitions is not required."
            } else {
                error.as_str()
            };
            frame.render_widget(
                Paragraph::new(notice)
                    .wrap(Wrap { trim: false })
                    .block(block(if error.is_empty() {
                        " API DISCOVERY "
                    } else {
                        " DISCOVERY FAILED · built-in/cached entries only "
                    })),
                parts[1],
            );
        }
        Modal::ChangeInput {
            resource,
            scale,
            input,
            error,
        } => {
            frame.render_widget(
                Paragraph::new(format!("Context: {}\nResource: {}\n\n{}\n> {input}\n\n{error}\n\nEnter review · Esc cancel",
                    app.target.context, resource.identity(),
                    if *scale { "Desired replicas (0 or greater):" } else { "Name for the new Job:" }))
                    .wrap(Wrap { trim: false }).block(block(" WORKLOAD CHANGE · NOT APPLIED ")),
                area,
            );
        }
        Modal::ChangeConfirm {
            resource,
            review,
            input,
            scroll,
            change,
        } => {
            let parts = Layout::vertical([Constraint::Min(1), Constraint::Length(7)]).split(area);
            frame.render_widget(
                Paragraph::new(review.as_str())
                    .wrap(Wrap { trim: false })
                    .scroll((*scroll, 0))
                    .block(
                        block(
                            if matches!(change, crate::operations::Change::Delete { .. }) {
                                " CONFIRM DELETION · PgUp/PgDn review "
                            } else {
                                " CONFIRM WORKLOAD CHANGE · PgUp/PgDn review "
                            },
                        )
                        .border_style(Style::default().fg(ORANGE)),
                    ),
                parts[0],
            );
            let input_width = usize::from(parts[1].width.saturating_sub(6));
            let visible: String = input
                .chars()
                .skip(input.chars().count().saturating_sub(input_width))
                .collect();
            frame.render_widget(
                Paragraph::new(format!(
                    "Type exactly: {}\n> {visible}\n\nEnter confirm · Esc cancel · full identity in review",
                    resource.identity()
                ))
                .block(block(" EXACT RESOURCE IDENTITY REQUIRED ")),
                parts[1],
            );
        }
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
                    .block(
                        block(format!(" {title} · Esc close · ↑↓ scroll "))
                            .title_bottom(" PgUp/PgDn scroll · Home/End jump "),
                    ),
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
                .constraints([
                    Constraint::Length(3),
                    Constraint::Length(if *contexts { 4 } else { 0 }),
                    Constraint::Min(1),
                ])
                .split(area);
            if *contexts {
                frame.render_widget(
                    Paragraph::new(if app.demo {
                        "Offline demo · no kubeconfig required".into()
                    } else {
                        crate::config::kubeconfig_source(app.kubeconfig.as_deref())
                    })
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(MUTED))
                    .block(block(" KUBECONFIG SOURCE · F1 details ")),
                    parts[1],
                );
            }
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
                parts[2],
                &mut state,
            );
        }
        Modal::Actions { items, selected } => {
            let title = if items
                .iter()
                .any(|(_, action)| matches!(action, crate::app::QuickAction::NetworkFilter(_)))
            {
                " NETWORK TYPE · loaded counts · Enter select · Esc cancel "
            } else if items
                .iter()
                .any(|(_, action)| matches!(action, crate::app::QuickAction::RepoAction(_)))
            {
                " GIT ACTIONS · Enter form · Esc cancel "
            } else {
                " QUICK ACTIONS · Enter select · Esc cancel "
            };
            let items = items
                .iter()
                .map(|(name, _)| ListItem::new(name.clone()))
                .collect::<Vec<_>>();
            let mut state = ListState::default().with_selected(Some(*selected));
            frame.render_stateful_widget(
                List::new(items)
                    .block(block(title))
                    .highlight_style(Style::default().fg(ACCENT).bg(BORDER))
                    .highlight_symbol(" › "),
                area,
                &mut state,
            );
        }
        Modal::LogStream(viewer) => draw_log_stream(frame, viewer, area),
    }
    app.theme.apply(frame, area, None);
}

fn draw_log_stream(frame: &mut Frame, viewer: &crate::logstream::Viewer, area: Rect) {
    use crate::logstream::{Field, MAX_LINE_BYTES, MAX_LINES, Status};
    let shown = viewer.visible();
    let paused = viewer.paused.is_some();
    let attention = paused || matches!(shown.status, Status::Failed(_));
    let border = if attention { ORANGE } else { BORDER };
    let outer = block(format!(" LIVE LOGS · {} ", viewer.stream.spec.label()))
        .border_style(Style::default().fg(border))
        .title_bottom(
            " Esc close · Space pause · ↑↓ PgUp/PgDn scroll · End live · f filter · / search · n/N match · c/C container · w wrap · t time · x clear · r reconnect ",
        );
    let inner = outer.inner(area);
    frame.render_widget(outer, area);
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .split(inner);

    let mut chips = vec![Span::styled(" Container ", Style::default().fg(MUTED))];
    let names = std::iter::once(("All".to_owned(), "")).chain(viewer.containers.iter().map(|c| {
        (
            c.name.clone(),
            match c.kind {
                "init" => " init",
                "ephemeral" => " debug",
                _ => "",
            },
        )
    }));
    for (index, (name, kind)) in names.enumerate() {
        let style = if index == viewer.choice {
            Style::default()
                .fg(BG)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT)
        };
        chips.push(Span::styled(format!(" {name} "), style));
        if !kind.is_empty() {
            chips.push(Span::styled(kind, Style::default().fg(MUTED)));
        }
        chips.push(Span::raw(" "));
    }
    chips.push(Span::styled("c/C switch", Style::default().fg(MUTED)));
    frame.render_widget(Paragraph::new(Line::from(chips)), parts[0]);

    // Each field names the key that opens it. While typing, the field is a
    // wide highlighted box, so it is clear where the keys go.
    let field = |key: &str, label: &str, value: &str, editing: bool| {
        let style = if editing {
            Style::default()
                .fg(BG)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else if value.is_empty() {
            Style::default().fg(MUTED)
        } else {
            Style::default().fg(TEXT).add_modifier(Modifier::BOLD)
        };
        let text = match (value.is_empty(), editing) {
            (_, true) => format!(
                "{value}▏{}",
                " ".repeat(24usize.saturating_sub(value.chars().count()))
            ),
            (true, false) => "none".into(),
            (false, false) => value.to_owned(),
        };
        let label_style = if editing {
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(MUTED)
        };
        [
            Span::styled(
                format!(" {key} "),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{label} "), label_style),
            Span::styled(format!(" {text} "), style),
        ]
    };
    let matches = shown
        .lines
        .iter()
        .filter(|line| !viewer.query.hits(viewer.shown(line)).is_empty())
        .count();
    let mut query = Vec::new();
    query.extend(field(
        "f",
        "Filter",
        &viewer.query.filter,
        viewer.editing == Some(Field::Filter),
    ));
    query.push(Span::raw("   "));
    query.extend(field(
        "/",
        "Search",
        &viewer.query.search,
        viewer.editing == Some(Field::Search),
    ));
    if !viewer.query.search.is_empty() {
        let position = viewer.hit.map_or("–".into(), |hit| (hit + 1).to_string());
        query.push(Span::styled(
            format!("  {position} of {matches} matching lines"),
            Style::default().fg(MUTED),
        ));
    }
    if viewer.editing.is_some() {
        query.push(Span::styled(
            "   Enter done · Ctrl+U clear · !word hides",
            Style::default().fg(MUTED),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(query)), parts[1]);

    let (label, color) = match (&shown.status, paused) {
        (Status::Failed(_), _) => (shown.status.label(), ORANGE),
        (_, true) => (
            format!(
                "PAUSED · {} new lines waiting · End or Space resumes",
                shown.waiting
            ),
            ORANGE,
        ),
        (Status::Live, false) => ("● LIVE · following".into(), ACCENT),
        (status, false) => (status.label(), MUTED),
    };
    let mut status = vec![
        Span::styled(
            format!(" {label} "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                " · {} of {} buffered lines shown",
                shown.lines.len(),
                shown.total
            ),
            Style::default().fg(MUTED),
        ),
    ];
    if shown.dropped > 0 {
        status.push(Span::styled(
            format!(
                " · {} older lines dropped (keeps {MAX_LINES} lines / 2 MiB)",
                shown.dropped
            ),
            Style::default().fg(MUTED),
        ));
    }
    if shown.cut > 0 {
        status.push(Span::styled(
            format!(
                " · {} lines cut at {} KiB",
                shown.cut,
                MAX_LINE_BYTES / 1024
            ),
            Style::default().fg(MUTED),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(status)), parts[2]);

    let body = parts[3];
    if shown.lines.is_empty() {
        let message = match &shown.status {
            Status::Failed(_) => viewer.stream.state().stderr.clone(),
            _ if shown.total > 0 => "No buffered line matches the filter. x clears it.".into(),
            Status::Connecting | Status::Live => "Waiting for log lines…".into(),
            _ => "The stream ended without output. r reconnects.".into(),
        };
        frame.render_widget(
            Paragraph::new(message)
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(MUTED)),
            body,
        );
        return;
    }
    let width = usize::from(body.width.max(1));
    let end = shown.lines.len() - viewer.scroll.min(shown.lines.len() - 1);
    let selected = viewer.hit.and_then(|hit| {
        shown
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| !viewer.query.hits(viewer.shown(line)).is_empty())
            .nth(hit)
            .map(|(index, _)| index)
    });
    let mut rows = 0;
    let mut start = end;
    while start > 0 && rows < usize::from(body.height) {
        let line = &shown.lines[start - 1];
        let length =
            viewer.shown(line).chars().count() + line.container.as_ref().map_or(0, |c| c.len() + 3);
        rows += if viewer.wrap {
            length.div_ceil(width).max(1)
        } else {
            1
        };
        start -= 1;
    }
    let lines = shown.lines[start..end]
        .iter()
        .enumerate()
        .map(|(offset, line)| {
            let text = viewer.shown(line);
            let current = selected == Some(start + offset);
            let upper = text.to_ascii_uppercase();
            let base = if current {
                Style::default().fg(TEXT).bg(BORDER)
            } else if ["ERROR", "FATAL", "PANIC"]
                .iter()
                .any(|word| upper.contains(word))
            {
                Style::default().fg(ORANGE)
            } else {
                Style::default().fg(TEXT)
            };
            let mut spans = Vec::new();
            if let Some(container) = &line.container {
                spans.push(Span::styled(
                    format!("[{container}] "),
                    Style::default().fg(ACCENT),
                ));
            }
            let mut at = 0;
            for (from, to) in viewer.query.hits(text) {
                spans.push(Span::styled(text[at..from].to_owned(), base));
                spans.push(Span::styled(
                    text[from..to].to_owned(),
                    Style::default()
                        .fg(BG)
                        .bg(ORANGE)
                        .add_modifier(Modifier::BOLD),
                ));
                at = to;
            }
            spans.push(Span::styled(text[at..].to_owned(), base));
            if line.cut {
                spans.push(Span::styled(" …[cut]", Style::default().fg(MUTED)));
            }
            Line::from(spans)
        })
        .collect::<Vec<_>>();
    let overflow = rows.saturating_sub(usize::from(body.height));
    let mut paragraph = Paragraph::new(lines);
    if viewer.wrap {
        paragraph = paragraph
            .wrap(Wrap { trim: false })
            .scroll((overflow.min(u16::MAX as usize) as u16, 0));
    }
    frame.render_widget(paragraph, body);
}

fn draw_repos(frame: &mut Frame, app: &App, area: Rect, focused: bool) {
    let panes =
        Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).split(area);
    let rows = app.visible();
    let mut state = TableState::default().with_selected((!rows.is_empty()).then_some(app.selected));
    let title = if app.repos.repo.is_some() {
        " FILES · Enter open · e editor "
    } else {
        " LOCAL GIT REPOSITORIES · Enter open "
    };
    frame.render_stateful_widget(
        Table::new(
            rows.iter().map(|row| {
                Row::new([
                    crate::model::clean(&row.name),
                    row.status.clone(),
                    row.summary.clone(),
                ])
            }),
            [
                Constraint::Percentage(50),
                Constraint::Percentage(25),
                Constraint::Percentage(25),
            ],
        )
        .header(Row::new(["NAME", "TYPE", "DETAILS"]).style(Style::default().fg(MUTED)))
        .block(focused_block(format!("{title} / {}", app.filter), focused))
        .row_highlight_style(selection_style(focused))
        .highlight_symbol(if focused { " > " } else { "   " }),
        panes[0],
        &mut state,
    );
    frame.render_widget(Paragraph::new(format!(
                "{}\n\n{}\n\nEnter: preview UTF-8 file\nSpace: create file, stage, branch, commit, push, PR\nNothing is published automatically.",
                app.repos.repo.as_ref().map(|path| path.display().to_string()).unwrap_or_else(|| app.repos.root.display().to_string()),
                app.repo_details
            )).block(block(" GIT STATUS · i full report ")).wrap(Wrap { trim: false }).scroll((app.details_scroll, 0)), panes[1]);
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
    if app.inspector_relations {
        let body = app
            .relations
            .as_ref()
            .filter(|(context, uid, _)| context == &app.target.context && uid == &resource.uid)
            .map(|(_, _, body)| body.as_str())
            .unwrap_or(if app.busy {
                "Loading relationships..."
            } else if app.failed {
                "Relationships unavailable. Press ! for the error; o retries."
            } else {
                "Press o to load relationships for this resource. Queries run only on request."
            });
        return body
            .lines()
            .map(|line| Line::from(line.to_owned()))
            .collect();
    }
    if app.inspector_raw || matches!(app.view, View::Events | View::Rbac) {
        return json_lines(&serde_json::to_string_pretty(&resource.raw).expect("JSON value"));
    }
    let healthy = resource.healthy();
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
        if app.kind == Kind::Nodes
            && let Some(cost) = resource.raw.get("kubeCommanderCost")
        {
            lines.push(Line::from(""));
            lines.push(Line::styled(
                " ── COMPUTE COST ESTIMATE ",
                Style::default().fg(ACCENT),
            ));
            lines.extend(json_lines(
                &serde_json::to_string_pretty(cost).expect("Cost JSON"),
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn startup_and_context_picker_show_the_kubeconfig_source() {
        let mut app = App::new(None, true, None);
        app.start(None);
        app.demo = false;
        app.kubeconfig = Some("/selected/test-config".into());
        for width in [65, 130] {
            let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains("KUBECONFIG SOURCE"));
            assert!(text.contains("/selected/test-config"));
            assert!(text.contains("F1 details"));
        }
        app.modal = None;
        let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("/selected/test-config"));
        assert!(text.contains("No context selected"));
        assert!(text.contains("KUBECONFIG is optional"));
    }

    #[test]
    fn configured_views_render_only_requested_columns_in_order_at_multiple_widths() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('3'),
        ));
        app.views_config =
            crate::views::Config::parse("views:\n  pods: {columns: [STATUS, READY, NAME]}")
                .unwrap();
        app.rows = crate::model::resources(Kind::Pods, serde_json::json!({"items":[{
            "kind":"Pod","apiVersion":"v1","metadata":{"name":"api","namespace":"apps","uid":"pod-1"},
            "spec":{"containers":[{"name":"web"}]},
            "status":{"phase":"Running","containerStatuses":[{"ready":true,"restartCount":0}]}
        }]})).unwrap();
        app.selected = 0;
        app.filter.clear();
        app.modal = None;
        for width in [65, 130, 320] {
            let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let lines = terminal
                .backend()
                .buffer()
                .content
                .chunks(width as usize)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>();
            let header_index = lines
                .iter()
                .position(|line| {
                    line.contains("STATUS") && line.contains("READY") && line.contains("NAME")
                })
                .unwrap();
            let header = &lines[header_index];
            assert!(header.find("STATUS").unwrap() < header.find("READY").unwrap());
            assert!(header.find("READY").unwrap() < header.find("NAME").unwrap());
            assert!(!header.contains("NAMESPACE"));
            let row = &lines[header_index + 2];
            assert!(row.find("Running").unwrap() < row.find("1/1").unwrap());
            assert!(row.find("1/1").unwrap() < row.find("api").unwrap());
        }
    }

    #[test]
    fn configured_metric_views_hide_unrequested_columns_and_preserve_namespace_values() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('6'),
        ));
        app.views_config = crate::views::Config::parse(
            "views:\n  metrics/namespaces: {columns: [MEMORY, NAMESPACE]}",
        )
        .unwrap();
        app.metric_group = 1;
        app.modal = None;
        let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let lines = terminal
            .backend()
            .buffer()
            .content
            .chunks(130)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>();
        let header_index = lines
            .iter()
            .position(|line| line.contains("RAM MiB") && line.contains("NAMESPACE"))
            .unwrap();
        assert!(
            lines[header_index].find("RAM MiB").unwrap()
                < lines[header_index].find("NAMESPACE").unwrap()
        );
        assert!(!lines[header_index].contains("CPU cores"));
        assert!(lines[header_index + 1].contains("default"));
        assert!(!lines[header_index + 1].contains("SAMPLE"));
    }

    #[test]
    fn resource_and_inspector_borders_follow_keyboard_focus_without_losing_selection() {
        use crossterm::event::{KeyCode, KeyEvent};
        let border = Color::Rgb(35, 37, 42);
        let accent = Color::Rgb(113, 112, 255);
        let text = Color::Rgb(247, 248, 248);
        let muted = Color::Rgb(138, 143, 152);
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('2')));
        let uid = app.current().unwrap().uid.clone();
        let area = Rect::new(0, 0, 150, 45);
        let parts = Layout::vertical(layout(false)).split(area);
        let panes = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(parts[3]);
        let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
        for (key, inspector) in [
            (KeyCode::Left, false),
            (KeyCode::Right, true),
            (KeyCode::Left, false),
        ] {
            app.key(KeyEvent::from(key));
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(
                buffer[(panes[0].x, panes[0].y)].fg,
                if inspector { border } else { accent }
            );
            assert_eq!(
                buffer[(panes[1].x, panes[1].y)].fg,
                if inspector { accent } else { border }
            );
            assert_eq!(
                buffer[(panes[0].x + 3, panes[0].y + 3)].fg,
                if inspector { muted } else { text }
            );
            assert_eq!(app.current().unwrap().uid, uid);
        }
    }

    #[test]
    fn ssh_command_form_shows_the_pinned_node_and_explicit_execution_key() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('2')));
        let node = app.current().unwrap().name.clone();
        app.demo = false;
        app.key(KeyEvent::from(KeyCode::Char('S')));
        for ch in "ls /tmp".chars() {
            app.key(KeyEvent::from(KeyCode::Char(ch)));
        }
        for width in [65, 130] {
            let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let text = (0..40)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .map(|position| terminal.backend().buffer()[position].symbol())
                .collect::<String>();
            for expected in [
                "RUN REMOTE SSH COMMAND",
                "demo-europe",
                &node,
                "ls /tmp",
                "Ctrl+S execute",
            ] {
                assert!(
                    text.contains(expected),
                    "Missing {expected} at width {width}"
                );
            }
        }
    }

    #[test]
    fn links_menu_renders_global_and_cluster_urls_with_local_filtering() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.links_config = serde_json::from_value(serde_json::json!({
            "global":[{"name":"Wiki","url":"https://wiki.example.org/"}],
            "contexts":{"demo-europe":[{"name":"Grafana","url":"https://grafana.example.org/"}]}
        }))
        .unwrap();
        app.key(KeyEvent::from(KeyCode::Char('L')));
        let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = (0..40)
            .flat_map(|y| (0..130).map(move |x| (x, y)))
            .map(|position| terminal.backend().buffer()[position].symbol())
            .collect::<String>();
        for expected in [
            "GLOBAL · Wiki",
            "Personal (0)",
            "Global (1)",
            "Cluster (1)",
            "https://wiki.example.org/",
            "Enter open",
        ] {
            assert!(text.contains(expected), "Missing {expected}");
        }
        assert!(!text.contains("CLUSTER · Grafana"));
        app.key(KeyEvent::from(KeyCode::Tab));
        for ch in "grafana".chars() {
            app.key(KeyEvent::from(KeyCode::Char(ch)));
        }
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = (0..40)
            .flat_map(|y| (0..130).map(move |x| (x, y)))
            .map(|position| terminal.backend().buffer()[position].symbol())
            .collect::<String>();
        assert!(!text.contains("GLOBAL · Wiki"));
        assert!(text.contains("CLUSTER · Grafana"));
    }

    #[test]
    fn ssh_destination_displays_selected_node_and_manual_ip_mode() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('2')));
        let name = app.current().unwrap().name.clone();
        app.demo = false;
        app.key(KeyEvent::from(KeyCode::Char('s')));
        let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = (0..40)
            .flat_map(|y| (0..130).map(move |x| (x, y)))
            .map(|position| terminal.backend().buffer()[position].symbol())
            .collect::<String>();
        assert!(text.contains(&name) && text.contains("CONFIRM SELECTED NODE"));
        app.key(KeyEvent::from(KeyCode::Tab));
        for ch in "192.0.2.50".chars() {
            app.key(KeyEvent::from(KeyCode::Char(ch)));
        }
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = (0..40)
            .flat_map(|y| (0..130).map(move |x| (x, y)))
            .map(|position| terminal.backend().buffer()[position].symbol())
            .collect::<String>();
        for expected in [
            "MANUAL IP",
            "192.0.2.50",
            "Ctrl+S connect",
            "without Node registration",
        ] {
            assert!(text.contains(expected), "Missing {expected}");
        }
    }

    #[test]
    fn split_renders_nodes_and_pods_with_modal_confined_to_active_pane() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut left = App::new(None, true, None);
        left.start(Some("demo-europe".into()));
        left.key(KeyEvent::from(KeyCode::Char('2')));
        let mut right = App::new(None, true, None);
        right.start(Some("demo-europe".into()));
        right.key(KeyEvent::from(KeyCode::Char('3')));
        for width in [130, 160] {
            let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
            terminal
                .draw(|frame| draw_split(frame, &left, &right, 1))
                .unwrap();
            let areas = pane_areas(Rect::new(0, 0, width, 40));
            let pane_text = |index: usize| {
                let area = areas[index];
                (0..40)
                    .flat_map(|y| (area.x..area.x + area.width).map(move |x| (x, y)))
                    .map(|position| terminal.backend().buffer()[position].symbol())
                    .collect::<String>()
            };
            assert!(pane_text(0).contains("NODES"));
            assert!(pane_text(1).contains("PODS"));
            assert!(pane_text(1).contains("ACTIVE RIGHT"));
            assert_eq!(
                terminal.backend().buffer()[(areas[0].x, 8)].fg,
                Color::Rgb(35, 37, 42)
            );
            assert_eq!(
                terminal.backend().buffer()[(areas[1].x, 8)].fg,
                Color::Rgb(113, 112, 255)
            );
            right.modal = Some(Modal::Text {
                title: "Only right modal".into(),
                body: "Right details".into(),
                scroll: 0,
            });
            terminal
                .draw(|frame| draw_split(frame, &left, &right, 1))
                .unwrap();
            let left_text = (0..40)
                .flat_map(|y| (0..areas[0].width).map(move |x| (x, y)))
                .map(|position| terminal.backend().buffer()[position].symbol())
                .collect::<String>();
            assert!(left_text.contains("NODES"));
            assert!(!left_text.contains("Right details"));
            right.modal = None;
        }
    }

    #[test]
    fn compact_layout_removes_header_tab_and_idle_status_spacers() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('2')));
        for busy in [false, true] {
            app.busy = busy;
            let mut terminal = Terminal::new(TestBackend::new(150, 45)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let buffer = terminal.backend().buffer();
            let line = |row| {
                (0..150)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            };
            assert!(line(0).contains("KUBE COMMANDER"));
            assert!(line(1).contains('─'));
            assert!(line(5).contains("2 nodes"));
            assert!(line(6).contains('─'));
            assert!(line(7).contains("NODES"));
            assert!(!line(if busy { 42 } else { 43 }).trim().is_empty());
            assert!(line(44).contains("F7 shell"));
            if busy {
                assert!(
                    !line(43).trim().is_empty(),
                    "Loading progress row must remain visible"
                );
            }
        }
    }

    #[test]
    fn network_tab_renders_hostnames_and_remains_visible_on_narrow_terminals() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('0')));
        app.filter = "api.example.invalid".into();
        for width in [65, 150] {
            let mut terminal = Terminal::new(TestBackend::new(width, 45)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let buffer = terminal.backend().buffer();
            let text = (0..45)
                .map(|row| {
                    (0..width)
                        .map(|column| buffer[(column, row)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("0 network"),
                "Network tab missing at width {width}"
            );
            assert!(text.contains("NETWORK"));
            if width == 150 {
                assert!(
                    text.contains("api.example.invalid"),
                    "Hostname missing:\n{text}"
                );
                assert!(text.contains("NETWORK CONFIGURATION"));
            }
        }
    }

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
            "8 argo",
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
        assert_eq!(ssh_size(132, 50, false, false), (130, 17));
        assert_eq!(ssh_size(132, 50, true, false), (130, 17));
    }

    #[test]
    fn live_log_viewer_shows_containers_status_matches_and_pause_state() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        let pod = crate::model::Resource {
            name: "api-7d9f".into(),
            namespace: Some("payments".into()),
            uid: "u1".into(),
            status: "Running".into(),
            summary: String::new(),
            raw: serde_json::json!({"kind":"Pod","spec":{"initContainers":[{"name":"migrate"}],
                "containers":[{"name":"api"},{"name":"proxy"}]}}),
        };
        let mut viewer =
            crate::logstream::Viewer::open(&app.target, pod, true, None, app.command_log.clone())
                .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while viewer.visible().lines.len() < 12 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        viewer.query.search = "declined".into();
        viewer.query.filter = "!health".into();
        app.modal = Some(Modal::LogStream(Box::new(viewer)));
        let screen = |app: &App, width, height| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let live = screen(&app, 140, 40);
        assert!(live.contains("LIVE LOGS · payments/api-7d9f · all containers"));
        assert!(live.contains(" All ") && live.contains(" migrate ") && live.contains(" proxy "));
        assert!(live.contains("● LIVE · following"));
        assert!(live.contains("!health"));
        assert!(live.contains("[proxy]") && live.contains("[DEMO]"));
        assert!(live.contains("matching lines"));
        assert!(
            !live.contains("/health 200"),
            "the filter hides health checks"
        );

        let Some(Modal::LogStream(viewer)) = &mut app.modal else {
            unreachable!()
        };
        viewer.pause();
        viewer.timestamps = false;
        let paused = screen(&app, 140, 40);
        assert!(paused.contains("PAUSED ·"));
        assert!(!paused.contains("2026-12-14T"), "timestamps can be hidden");
        // The smallest supported terminal still draws the viewer.
        let small = screen(&app, 80, 24);
        assert!(small.contains("LIVE LOGS"));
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
    fn overview_cluster_info_shows_api_server_version_and_explicit_unavailable_states() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.overview.as_mut().unwrap().cluster.name = Availability::Available {
            data: "actual-cluster".into(),
        };
        app.overview.as_mut().unwrap().cluster.version = Availability::Available {
            data: "v1.35.4".into(),
        };
        for (width, height) in [(65, 22), (130, 40), (320, 50)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(
                text.contains("Kubernetes: v1.35.4"),
                "Missing server version at {width}x{height}"
            );
            assert!(text.contains("Cluster: actual-cluster"));
            assert!(text.find("Kubernetes:").unwrap() < text.find("DETECTED COMPONENTS").unwrap());
        }
        for state in [
            Availability::Loading,
            Availability::Unavailable {
                reason: "Forbidden".into(),
            },
        ] {
            let loading = state.is_loading();
            app.overview.as_mut().unwrap().cluster.version = state;
            let mut terminal = Terminal::new(TestBackend::new(130, 40)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(text.contains(if loading {
                "Kubernetes: Loading"
            } else {
                "Kubernetes: Unavailable (F3 details)"
            }));
            assert!(text.contains("Cluster: actual-cluster"));
            assert!(text.contains("CPU UTILIZATION") && text.contains("WARNINGS"));
            assert!(!text.contains("v1.35.4"));
        }
    }

    #[test]
    fn overview_shows_controllers_and_storage_at_every_terminal_height() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        let render = |width, height| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let detailed = [
            "CONTROLLERS · workload scope",
            "1/2 ready · 1 degraded",
            "2/2 ready",
            "1/2 ready · 1 degraded · 1 idle",
            "1 active · 1 complete · 1 failed",
            "3/4 bound · 1 pending",
            "3/4 bound · 1 released",
        ];
        let strip = [
            "STS 1/2",
            "DS 2/2",
            "RS 1/2",
            "Jobs 1 failed",
            "PVC 3/4",
            "PV 3/4",
        ];
        // Every height from 80x24 up must show all six summaries one way or another.
        for height in 24..=70 {
            let screen = render(140, height);
            let compact =
                screen.contains("enlarge terminal") || screen.contains("CLUSTER AT A GLANCE");
            let expected: &[&str] = if compact {
                &[
                    "StatefulSets",
                    "DaemonSets",
                    "ReplicaSets",
                    "Jobs",
                    "PVCs",
                    "PVs",
                ]
            } else if screen.contains("CONTROLLERS & STORAGE") {
                &strip
            } else {
                &detailed
            };
            for text in expected {
                assert!(
                    screen.contains(text),
                    "height {height}: missing {text:?}\n{screen}"
                );
            }
            if !compact {
                assert!(screen.contains("CPU UTILIZATION") && screen.contains("WARNINGS"));
            }
        }
        assert!(render(140, 70).contains("CONTROLLERS · workload scope"));
        assert!(render(140, 36).contains("CONTROLLERS & STORAGE"));
        // The smallest common terminal: every summary and the key hint survive.
        let small = render(80, 24);
        assert!(small.contains("CLUSTER AT A GLANCE"), "{small}");
        for text in [
            "Nodes 2/2 Ready",
            "StatefulSets 1/2 ready",
            "Jobs 1 active · 1 complete · 1 failed",
            "PVs 3/4 bound",
            "i components · F3 snapshot",
        ] {
            assert!(small.contains(text), "80x24 missing {text:?}\n{small}");
        }
    }

    #[test]
    fn overview_highlights_the_selected_card_in_every_layout() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        // Detailed row, one-line strip and compact list, with each layout's labels.
        for (width, height, labels) in [
            (
                140,
                70,
                [
                    "StatefulSets",
                    "DaemonSets",
                    "ReplicaSets",
                    "Jobs",
                    "PVCs",
                    "PVs",
                ],
            ),
            (140, 36, ["STS", "DS", "RS", "Jobs", "PVC", "PV"]),
            (
                80,
                24,
                [
                    "StatefulSets",
                    "DaemonSets",
                    "ReplicaSets",
                    "Jobs",
                    "PVCs",
                    "PVs",
                ],
            ),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for (index, label) in labels.into_iter().enumerate() {
                app.dashboard_selected = Some(index + 3);
                terminal.draw(|frame| draw(frame, &app)).unwrap();
                let highlighted = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
                    .map(|cell| cell.symbol())
                    .collect::<String>();
                assert_eq!(highlighted, label, "{width}x{height}");
            }
        }
    }

    #[test]
    fn components_panel_never_collapses_without_making_room_for_the_dashboard() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        for height in 24..=70 {
            let mut terminal = Terminal::new(TestBackend::new(140, height)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let screen = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            if screen.contains("+") && screen.contains("more · i shows all components") {
                assert!(
                    screen.contains("CONTROLLERS · workload scope"),
                    "height {height}: components collapsed but the detailed row is still hidden"
                );
            }
        }
    }

    #[test]
    fn overview_wraps_components_without_clipping_names_or_hiding_dashboard_cards() {
        let names = [
            "Alertmanager",
            "Cert Manager",
            "Cilium",
            "Cluster Autoscaler",
            "Contour",
            "CoreDNS",
            "Envoy",
            "External Secrets",
            "Fluent Bit",
            "Gatekeeper",
            "Grafana",
            "Janus",
            "KEDA",
            "Kapcom",
            "Kube State Metrics",
            "Kyverno",
            "Metrics Server",
            "Node Problem Detector",
            "OpenTelemetry",
            "Pathfinder",
            "Prometheus",
            "Velero",
        ];
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.overview.as_mut().unwrap().components = Availability::Available {
            data: names
                .iter()
                .map(|name| crate::components::Component {
                    name: (*name).into(),
                    signal: if *name == "Contour" {
                        crate::components::Signal::NamespaceHint
                    } else {
                        crate::components::Signal::Workload
                    },
                    evidence: vec![format!("Evidence for {name}")],
                })
                .collect(),
        };
        for width in [65, 130, 320] {
            let mut terminal = Terminal::new(TestBackend::new(width, 50)).unwrap();
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            for name in names {
                assert!(
                    text.contains(name),
                    "Component {name} clipped at width {width}"
                );
            }
            assert!(text.contains("Contour?"));
            assert!(text.contains("22 detected"));
            assert!(text.contains("CPU UTILIZATION") && text.contains("WARNINGS"));
            assert!(!text.contains("more · i"));
        }
        // The smallest Overview area that still fits the dashboard and its
        // controllers/storage strip once components collapse to one row.
        let mut terminal = Terminal::new(TestBackend::new(65, 26)).unwrap();
        terminal
            .draw(|frame| draw_overview(frame, &app, frame.area()))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("+22 more · i shows all components"));
        assert!(text.contains("CPU UTILIZATION") && text.contains("WARNINGS"));
        assert!(text.contains("STS 1/2") && text.contains("PV 3/4"));
        app.key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('i'),
        ));
        assert!(
            matches!(&app.modal, Some(Modal::Text { body, .. }) if names.iter().all(|name| body.contains(name)))
        );
        app.key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::End,
        ));
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("Evidence for Velero"));
        assert!(text.contains("PgUp/PgDn"));
    }

    #[test]
    fn component_overflow_keeps_partial_counts_and_unavailable_states_explicit() {
        let section = Availability::Partial {
            data: [
                "Cluster Autoscaler",
                "Node Problem Detector",
                "Kube State Metrics",
            ]
            .into_iter()
            .map(|name| crate::components::Component {
                name: name.into(),
                signal: crate::components::Signal::Workload,
                evidence: vec![],
            })
            .collect(),
        };
        let lines = component_lines(&section, 25, 3);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("PARTIAL") && text.contains("Cluster Autoscaler"));
        assert!(text.contains("+2 more"));
        assert!(
            lines
                .iter()
                .all(|line| line.width() <= 25 || line.to_string().contains("more · i"))
        );
        let loading = component_lines(&Availability::Loading, 63, 1);
        assert!(loading[0].to_string().contains("Scanning"));
        let unavailable = component_lines(
            &Availability::Unavailable {
                reason: "Forbidden".into(),
            },
            63,
            1,
        );
        assert!(
            unavailable[0]
                .to_string()
                .contains("Unavailable: Forbidden")
        );
        let empty = component_lines(&Availability::Available { data: vec![] }, 63, 1);
        assert!(empty[0].to_string().contains("not proof of absence"));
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
        assert!(first.contains("1/14 sources checked"));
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
    #[test]
    fn theme_picker_and_log_render_in_every_palette_and_small_panes() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.command_log
            .start_description("kubectl --context=demo-europe get pods".into())
            .finish(true);
        app.show_command_log = true;
        for theme in crate::theme::Theme::ALL {
            app.theme = theme;
            for (width, height) in [(65, 18), (130, 45)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| draw(frame, &app)).unwrap();
                let text = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>();
                assert!(text.contains("COMMAND LOG"));
                assert!(text.contains("kubectl --context=demo-europe"));
                assert!(text.contains("OK"));
                app.modal = Some(Modal::Themes {
                    selected: 1,
                    original: theme,
                });
                terminal.draw(|frame| draw(frame, &app)).unwrap();
                let text = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>();
                for expected in [
                    "THEME",
                    "Linear",
                    "Linear Light",
                    "Dark",
                    "Light",
                    "Dracula",
                    "Gruvbox",
                    "Tokyo Night",
                    "Catppuccin Mocha",
                    "Catppuccin Latte",
                    "Rose Pine",
                    "Nord",
                    "Esc revert",
                ] {
                    assert!(
                        text.contains(expected),
                        "Missing {expected} at {width}x{height}"
                    );
                }
                app.modal = None;
            }
        }
        for busy in [false, true] {
            for visible in [false, true] {
                let body = Layout::vertical(layout(busy)).split(Rect::new(0, 0, 65, 40))[3];
                let screen = terminal_screen_area(dock_parts(log_parts(body, visible)[0])[1]);
                assert_eq!(
                    ssh_size(65, 40, busy, visible),
                    (screen.width, screen.height)
                );
            }
        }
        assert!(ssh_size(65, 40, false, true).1 < ssh_size(65, 40, false, false).1);
    }
}
