//! Opt-in local operations for the web interface, using the existing TUI engines.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    backend::{Backend, Request as BackendRequest, Response, Target},
    model::Resource,
    repos,
    ssh_terminal::Session,
};

const MAX_SESSIONS: usize = 8;
const MAX_LOG_STREAMS: usize = 4;
const LEASE: Duration = Duration::from_secs(45);

#[derive(Clone)]
pub struct Options {
    pub root: PathBuf,
    pub links: crate::links::Config,
    pub ssh: crate::ssh::Config,
    pub kubeconfig: Option<PathBuf>,
    pub allow_sensitive: bool,
    pub demo: bool,
    pub log: crate::command_log::Log,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Bootstrap,
    Repos {
        repo: Option<PathBuf>,
        #[serde(default)]
        directory: PathBuf,
        operation: RepoOperation,
    },
    Links {
        target: Option<Target>,
    },
    CommandLog,
    SessionStart {
        target: Target,
        session: SessionSpec,
        cols: u16,
        rows: u16,
    },
    SessionList,
    SessionPoll {
        id: String,
    },
    SessionInput {
        id: String,
        text: String,
    },
    SessionResize {
        id: String,
        cols: u16,
        rows: u16,
    },
    SessionScroll {
        id: String,
        lines: u16,
    },
    SessionClose {
        id: String,
    },
    /// Read-only: follows `kubectl logs` for one pod. No `--allow-sensitive`.
    LogStart {
        target: Target,
        resource: Resource,
        container: Option<String>,
        tail: Option<u32>,
    },
    LogPoll {
        id: String,
        #[serde(default)]
        after: u64,
    },
    LogStop {
        id: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum RepoOperation {
    Browse,
    Read {
        path: PathBuf,
    },
    Diff,
    Apply {
        kind: RepoAction,
        values: Vec<String>,
    },
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum RepoAction {
    NewFile,
    Stage,
    Branch,
    Commit,
    Push,
    PullRequest,
}

impl RepoAction {
    fn action(self) -> repos::Action {
        match self {
            Self::NewFile => repos::Action::NewFile,
            Self::Stage => repos::Action::Stage,
            Self::Branch => repos::Action::Branch,
            Self::Commit => repos::Action::Commit,
            Self::Push => repos::Action::Push,
            Self::PullRequest => repos::Action::PullRequest,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionSpec {
    Editor {
        repo: PathBuf,
        path: PathBuf,
    },
    Local,
    Ssh {
        resource: Resource,
        command: Option<String>,
    },
    SshAddress {
        address: String,
        command: Option<String>,
    },
    Exec {
        resource: Resource,
        container: String,
        shell: String,
    },
    Forward {
        resource: Resource,
        resource_type: String,
        local: u16,
        remote: u16,
    },
    Utility {
        name: String,
        preset: crate::utility::Preset,
    },
}

impl Request {
    pub fn exclusive(&self) -> bool {
        matches!(self, Self::Repos { .. } | Self::SessionStart { .. })
    }

    pub fn sensitive(&self) -> bool {
        matches!(
            self,
            Self::SessionStart { .. }
                | Self::Repos {
                    operation: RepoOperation::Apply { .. },
                    ..
                }
        )
    }
}

pub fn authorize(options: &Options, confirmation: Option<&str>) -> Result<()> {
    ensure!(
        !options.demo,
        "Sensitive operations are disabled in demo mode"
    );
    ensure!(
        options.allow_sensitive,
        "Sensitive operations are disabled; restart with --allow-sensitive to opt in"
    );
    ensure!(
        confirmation == Some("RUN"),
        "Review the operation and confirm with RUN"
    );
    Ok(())
}

fn dimensions(cols: u16, rows: u16) -> Result<()> {
    ensure!(
        (20..=240).contains(&cols) && (10..=80).contains(&rows),
        "Terminal dimensions must be 20-240 columns and 10-80 rows"
    );
    Ok(())
}

fn repository(
    options: &Options,
    repo: Option<&std::path::Path>,
    directory: PathBuf,
) -> Result<repos::Browser> {
    let mut browser = repos::Browser::new(options.root.clone());
    if let Some(repo) = repo {
        ensure!(
            repo.components().all(|p| matches!(
                p,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )),
            "Repository must be a relative path inside --repos-dir"
        );
        browser.repo = Some(options.root.join(repo));
        browser.repo_root()?;
    }
    browser.directory = directory;
    Ok(browser)
}

struct Managed {
    terminal: Session,
    touched: Instant,
}

pub struct Sessions {
    entries: BTreeMap<String, Managed>,
    logs: BTreeMap<String, ManagedLog>,
}

struct ManagedLog {
    stream: crate::logstream::Stream,
    touched: Instant,
}

impl Sessions {
    pub fn shared() -> Arc<Mutex<Self>> {
        let sessions = Arc::new(Mutex::new(Self {
            entries: BTreeMap::new(),
            logs: BTreeMap::new(),
        }));
        let weak = Arc::downgrade(&sessions);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(sessions) = weak.upgrade() else {
                    break;
                };
                match sessions.lock() {
                    Ok(mut sessions) => sessions.reap(),
                    Err(error) => {
                        eprintln!("Terminal lease cleanup stopped: {error}");
                        break;
                    }
                }
            }
        });
        sessions
    }

    fn reap(&mut self) {
        // Dropping a stream stops kubectl without waiting under this lock.
        self.logs.retain(|_, entry| entry.touched.elapsed() < LEASE);
        let expired = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.touched.elapsed() >= LEASE)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in expired {
            if let Some(entry) = self.entries.get_mut(&id) {
                if let Err(error) = entry.terminal.shutdown() {
                    eprintln!("Cannot expire terminal {id}: {error:#}");
                    continue;
                }
                self.entries.remove(&id);
            }
        }
    }

    fn entry(&mut self, id: &str) -> Result<&mut Managed> {
        let entry = self.entries.get_mut(id).context(
            "Terminal session is unknown or its 45-second lease expired; start a new session explicitly"
        )?;
        entry.touched = Instant::now();
        Ok(entry)
    }
}

fn log_snapshot(id: &str, stream: &crate::logstream::Stream, after: u64) -> Value {
    use crate::logstream::{MAX_BYTES, MAX_LINE_BYTES, MAX_LINES, POLL_LIMIT};
    let state = stream.state();
    let (lines, more) = state.buffer.since(after, POLL_LIMIT);
    json!({"type":"log_stream","id":id,"label":stream.spec.label(),
        "container":stream.spec.container,"status":state.status,
        "lines":lines,"last":state.buffer.last_seq(),"more":more,
        "dropped":state.buffer.dropped,"cut":state.buffer.cut,
        "buffered":state.buffer.lines().len(),"bytes":state.buffer.bytes(),
        "stderr":state.stderr,
        "limits":{"lines":MAX_LINES,"bytes":MAX_BYTES,"line_bytes":MAX_LINE_BYTES}})
}

#[derive(serde::Serialize)]
struct Run {
    text: String,
    fg: Option<String>,
    bg: Option<String>,
    bold: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

impl Run {
    fn same_style(&self, other: &Self) -> bool {
        self.fg == other.fg
            && self.bg == other.bg
            && self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.inverse == other.inverse
    }
}

fn color(color: vt100::Color) -> Option<String> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
        vt100::Color::Idx(index) => {
            const BASIC: [&str; 16] = [
                "#000000", "#cd0000", "#00cd00", "#cdcd00", "#0000ee", "#cd00cd", "#00cdcd",
                "#e5e5e5", "#7f7f7f", "#ff0000", "#00ff00", "#ffff00", "#5c5cff", "#ff00ff",
                "#00ffff", "#ffffff",
            ];
            if index < 16 {
                Some(BASIC[usize::from(index)].into())
            } else if index >= 232 {
                let shade = 8 + (index - 232) * 10;
                Some(format!("#{shade:02x}{shade:02x}{shade:02x}"))
            } else {
                let cube = index - 16;
                let component = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
                Some(format!(
                    "#{:02x}{:02x}{:02x}",
                    component(cube / 36),
                    component((cube / 6) % 6),
                    component(cube % 6)
                ))
            }
        }
    }
}

fn snapshot(id: &str, terminal: &mut Session) -> Result<Value> {
    terminal.poll()?;
    let screen = terminal.parser.screen();
    let (rows, cols) = screen.size();
    let cells = (0..rows)
        .map(|row| {
            let mut runs: Vec<Run> = Vec::new();
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let mut run = Run {
                    text: cell.contents().to_owned(),
                    fg: color(cell.fgcolor()),
                    bg: color(cell.bgcolor()),
                    bold: cell.bold(),
                    italic: cell.italic(),
                    underline: cell.underline(),
                    inverse: cell.inverse(),
                };
                if run.text.is_empty() {
                    run.text.push(' ');
                }
                if let Some(previous) = runs.last_mut()
                    && previous.same_style(&run)
                {
                    previous.text.push_str(&run.text);
                } else {
                    runs.push(run);
                }
            }
            runs
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "type":"session", "id":id, "title":terminal.origin.title(), "state":terminal.state(),
        "lines":screen.rows(0, cols).collect::<Vec<_>>(), "cells":cells,
        "cursor":screen.cursor_position(),
        "cursor_hidden":screen.hide_cursor() || screen.scrollback() > 0,
        "application_cursor":screen.application_cursor(), "cols":cols, "rows":rows,
        "error":terminal.error, "exit_code":terminal.exit_code, "scrollback":screen.scrollback()
    }))
}

fn create(
    backend: &Backend,
    options: &Options,
    target: Target,
    spec: SessionSpec,
    cols: u16,
    rows: u16,
) -> Result<Session> {
    ensure!(
        matches!(&spec, SessionSpec::Editor { .. })
            || (!target.context.trim().is_empty() && !target.context.chars().any(char::is_control)),
        "An explicit context without control characters is required"
    );
    match spec {
        SessionSpec::Editor { repo, path } => {
            let browser = repository(options, Some(&repo), PathBuf::new())?;
            let path = browser.path(&path)?;
            ensure!(path.is_file(), "Select a regular repository file");
            Session::editor(path, &browser.repo_root()?, cols, rows)
        }
        SessionSpec::Local => {
            let Response::LocalShell(context) = backend
                .execute(BackendRequest::LocalShell {
                    target: target.clone(),
                })?
                .response
            else {
                bail!("Unexpected local-shell preparation response")
            };
            Session::local(target, context, options.kubeconfig.as_deref(), cols, rows)
        }
        SessionSpec::Ssh { resource, command } => {
            let Response::SshNode(resource) = backend
                .execute(BackendRequest::SshNode {
                    target: target.clone(),
                    resource,
                })?
                .response
            else {
                bail!("Unexpected SSH preparation response")
            };
            let route = options.ssh.route(&target.context)?;
            let plan = if let Some(command) = command {
                crate::ssh::Plan::remote(target.context, &resource, route, command)?
            } else {
                crate::ssh::Plan::new(target.context, &resource, route)?
            };
            Session::start(plan, cols, rows)
        }
        SessionSpec::SshAddress { address, command } => {
            ensure!(
                command.is_none(),
                "Manual-IP SSH accepts an interactive session only"
            );
            let route = options.ssh.route(&target.context)?;
            let plan = crate::ssh::Plan::manual(target.context, &address, route)?;
            Session::start(plan, cols, rows)
        }
        spec => {
            use crate::sessions::{Operation, Plan};
            let (resource_type, name, uid, namespace, operation) = match spec {
                SessionSpec::Exec {
                    resource,
                    container,
                    shell,
                } => (
                    "pod".into(),
                    resource.name,
                    Some(resource.uid),
                    resource.namespace,
                    Operation::Exec { container, shell },
                ),
                SessionSpec::Forward {
                    resource,
                    resource_type,
                    local,
                    remote,
                } => (
                    resource_type,
                    resource.name,
                    Some(resource.uid),
                    resource.namespace,
                    Operation::Forward { local, remote },
                ),
                SessionSpec::Utility { name, preset } => (
                    "pod".into(),
                    name,
                    None,
                    target.namespace.clone(),
                    Operation::Utility {
                        image: preset.image().into(),
                    },
                ),
                _ => unreachable!(),
            };
            let plan = Plan {
                target: Target {
                    context: target.context,
                    namespace,
                },
                resource_type,
                name,
                uid,
                operation,
            };
            let Response::Session(plan) = backend
                .execute(BackendRequest::PrepareSession {
                    plan: Box::new(plan),
                })?
                .response
            else {
                bail!("Unexpected Kubernetes session preparation response")
            };
            Session::kubernetes(*plan, options.kubeconfig.as_deref(), cols, rows)
        }
    }
}

pub fn execute(
    backend: &Backend,
    options: &Options,
    request: Request,
    confirmation: Option<&str>,
    sessions: &Mutex<Sessions>,
) -> Result<Value> {
    match request {
        Request::Bootstrap => Ok(json!({"type":"local_bootstrap",
            "allow_sensitive":options.allow_sensitive,"demo":options.demo,"repos_root":options.root})),
        Request::CommandLog => Ok(json!({"type":"commands","commands":options.log.records()
            .iter().map(|record| json!({"id":record.id,"time":record.time,"command":record.command,
                "state":record.outcome,"duration_ms":record.elapsed().as_millis()})).collect::<Vec<_>>()})),
        Request::Links { target } => {
            let entries = options
                .links
                .for_context(target.as_ref().map_or("", |t| &t.context))?;
            Ok(json!({"type":"links","entries":entries.iter().map(|e|
                json!({"name":e.name,"url":e.url,"scope":e.scope})).collect::<Vec<_>>()}))
        }
        Request::Repos {
            repo,
            directory,
            operation,
        } => {
            ensure!(
                !options.demo,
                "Local repository access is disabled in demo mode"
            );
            let browser = repository(options, repo.as_deref(), directory.clone())?;
            let op = match operation {
                RepoOperation::Browse => repos::Op::Browse,
                RepoOperation::Read { path } => repos::Op::Read(path),
                RepoOperation::Diff => repos::Op::Diff,
                RepoOperation::Apply { kind, values } => {
                    authorize(options, confirmation)?;
                    let file = values.first().map(PathBuf::from);
                    let mut form =
                        repos::Form::new(browser.clone(), kind.action(), file.as_deref())?;
                    ensure!(
                        values.len() + 1 == form.fields.len(),
                        "Invalid repository action fields"
                    );
                    for ((_, field), value) in form.fields.iter_mut().zip(values) {
                        *field = value;
                    }
                    form.fields
                        .last_mut()
                        .context("Missing confirmation field")?
                        .1 = "RUN".into();
                    form.validate()?;
                    repos::Op::Apply(form)
                }
            };
            let reply = backend.execute(BackendRequest::Repos {
                browser: Box::new(browser),
                op: Box::new(op),
            })?;
            let mut value = match reply.response {
                Response::RepoRows(rows, text) => {
                    json!({"type":"repos","rows":rows,"text":text,"repo":repo,"directory":directory})
                }
                Response::Report { title, body } => {
                    json!({"type":"report","title":title,"text":body})
                }
                Response::Mutated(text) => json!({"type":"mutated","text":text}),
                _ => bail!("Unexpected repository response"),
            };
            value["warnings"] = json!(reply.warnings);
            Ok(value)
        }
        Request::SessionStart {
            target,
            session,
            cols,
            rows,
        } => {
            authorize(options, confirmation)?;
            dimensions(cols, rows)?;
            {
                let mut manager = sessions
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Terminal state unavailable"))?;
                manager.reap();
                ensure!(
                    manager.entries.len() < MAX_SESSIONS,
                    "Close a terminal before opening another (maximum 8)"
                );
            }
            let mut terminal = create(backend, options, target, session, cols, rows)?;
            terminal.command_span = Some(options.log.start_description(terminal.origin.title()));
            let id = format!("{:032x}", rand::random::<u128>());
            let value = snapshot(&id, &mut terminal)?;
            let mut manager = sessions
                .lock()
                .map_err(|_| anyhow::anyhow!("Terminal state unavailable"))?;
            ensure!(
                manager.entries.len() < MAX_SESSIONS,
                "Close a terminal before opening another (maximum 8)"
            );
            manager.entries.insert(
                id,
                Managed {
                    terminal,
                    touched: Instant::now(),
                },
            );
            Ok(value)
        }
        Request::LogStart {
            target,
            resource,
            container,
            tail,
        } => {
            let spec = crate::logstream::Spec::for_pod(
                &target,
                &resource,
                container,
                tail.unwrap_or(crate::logstream::DEFAULT_TAIL),
            )?;
            let containers = crate::logstream::containers(&resource.raw);
            let mut manager = sessions
                .lock()
                .map_err(|_| anyhow::anyhow!("Log stream state unavailable"))?;
            manager.reap();
            ensure!(
                manager.logs.len() < MAX_LOG_STREAMS,
                "Close a live log stream before opening another (maximum {MAX_LOG_STREAMS})"
            );
            let stream = if options.demo {
                crate::logstream::Stream::demo(
                    spec,
                    containers.iter().map(|c| c.name.clone()).collect(),
                )
            } else {
                crate::logstream::Stream::start(
                    spec,
                    std::ffi::OsStr::new("kubectl"),
                    options.kubeconfig.as_deref(),
                    &options.log,
                )?
            };
            let id = format!("{:032x}", rand::random::<u128>());
            let mut value = log_snapshot(&id, &stream, 0);
            value["containers"] = json!(containers);
            manager.logs.insert(
                id,
                ManagedLog {
                    stream,
                    touched: Instant::now(),
                },
            );
            Ok(value)
        }
        Request::LogPoll { id, after } => {
            let mut manager = sessions
                .lock()
                .map_err(|_| anyhow::anyhow!("Log stream state unavailable"))?;
            manager.reap();
            let entry = manager.logs.get_mut(&id).context(
                "Live log stream is unknown or its 45-second lease expired; open it again",
            )?;
            entry.touched = Instant::now();
            Ok(log_snapshot(&id, &entry.stream, after))
        }
        Request::LogStop { id } => {
            let mut manager = sessions
                .lock()
                .map_err(|_| anyhow::anyhow!("Log stream state unavailable"))?;
            let stopped = manager.logs.remove(&id).is_some();
            Ok(
                json!({"type":"mutated","text":if stopped {"Live logs stopped"} else {"Live logs were already stopped"}}),
            )
        }
        Request::SessionList => {
            let mut sessions = sessions
                .lock()
                .map_err(|_| anyhow::anyhow!("Terminal state unavailable"))?;
            sessions.reap();
            let mut list = Vec::new();
            for (id, entry) in &mut sessions.entries {
                list.push(snapshot(id, &mut entry.terminal)?);
            }
            Ok(json!({"type":"sessions","sessions":list}))
        }
        request => {
            let mut sessions = sessions
                .lock()
                .map_err(|_| anyhow::anyhow!("Terminal state unavailable"))?;
            sessions.reap();
            let id = match &request {
                Request::SessionPoll { id }
                | Request::SessionInput { id, .. }
                | Request::SessionResize { id, .. }
                | Request::SessionScroll { id, .. }
                | Request::SessionClose { id } => id.clone(),
                _ => unreachable!(),
            };
            let entry = sessions.entry(&id)?;
            match request {
                Request::SessionInput { text, .. } => {
                    entry.terminal.parser.screen_mut().set_scrollback(0);
                    entry.terminal.write_input(text.into_bytes())?
                }
                Request::SessionScroll { lines, .. } => {
                    ensure!(lines <= 500, "Terminal scrollback is limited to 500 lines");
                    entry
                        .terminal
                        .parser
                        .screen_mut()
                        .set_scrollback(usize::from(lines));
                }
                Request::SessionResize { cols, rows, .. } => {
                    dimensions(cols, rows)?;
                    entry.terminal.resize(cols, rows)?;
                }
                Request::SessionClose { .. } => {
                    entry.terminal.shutdown()?;
                    sessions.entries.remove(&id);
                    return Ok(json!({"type":"mutated","text":"Terminal stopped and closed"}));
                }
                Request::SessionPoll { .. } => {}
                _ => unreachable!(),
            }
            snapshot(&id, &mut entry.terminal)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Options {
        Options {
            root: PathBuf::from("."),
            links: crate::links::Config::default(),
            ssh: crate::ssh::Config::default(),
            kubeconfig: None,
            allow_sensitive: false,
            demo: false,
            log: crate::command_log::Log::default(),
        }
    }

    #[test]
    fn sensitive_access_requires_opt_in_exact_confirmation_and_non_demo() {
        let mut options = options();
        assert!(authorize(&options, Some("RUN")).is_err());
        options.allow_sensitive = true;
        assert!(authorize(&options, None).is_err());
        assert!(authorize(&options, Some("run")).is_err());
        assert!(authorize(&options, Some("RUN")).is_ok());
        options.demo = true;
        assert!(authorize(&options, Some("RUN")).is_err());
    }

    #[test]
    fn terminal_protocol_rejects_unknown_modes_and_unbounded_geometry() {
        assert!(
            serde_json::from_value::<SessionSpec>(json!({"mode":"shell","command":"anything"}))
                .is_err()
        );
        assert!(dimensions(19, 20).is_err());
        assert!(dimensions(80, 81).is_err());
        assert!(dimensions(240, 80).is_ok());
        let sessions = Sessions::shared();
        let backend = Backend::new(None, Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let error = execute(
            &backend,
            &options(),
            Request::SessionPoll {
                id: "unknown".into(),
            },
            None,
            &sessions,
        )
        .unwrap_err();
        assert!(error.to_string().contains("lease expired"));
    }

    #[test]
    fn repository_scope_cannot_escape_the_configured_root() {
        let sessions = Sessions::shared();
        let backend = Backend::new(None, Arc::new(std::sync::atomic::AtomicBool::new(false)));
        for path in ["../another-repo", "/tmp/another-repo"] {
            let error = execute(
                &backend,
                &options(),
                Request::Repos {
                    repo: Some(path.into()),
                    directory: PathBuf::new(),
                    operation: RepoOperation::Browse,
                },
                None,
                &sessions,
            )
            .unwrap_err();
            assert!(error.to_string().contains("relative path"));
        }
    }

    #[test]
    #[cfg(unix)]
    fn terminal_snapshots_support_scrollback_beyond_the_screen_height() {
        let mut terminal = Session::fixture().unwrap();
        for index in 0..80 {
            terminal
                .parser
                .process(format!("history line {index}\r\n").as_bytes());
        }
        terminal.parser.screen_mut().set_scrollback(50);
        let value = snapshot("fixture", &mut terminal).unwrap();
        assert_eq!(value["scrollback"], 50);
        assert_eq!(value["cursor_hidden"], true);
        assert_eq!(value["lines"].as_array().unwrap().len(), 24);
        assert!(value["lines"].to_string().contains("history line"));
        terminal.shutdown().unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn terminal_protocol_preserves_colors_handles_input_and_reaps_expired_sessions() {
        let sessions = Sessions::shared();
        sessions.lock().unwrap().entries.insert(
            "fixture".into(),
            Managed {
                terminal: Session::fixture().unwrap(),
                touched: Instant::now(),
            },
        );
        let backend = Backend::new(None, Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let value = execute(
                &backend,
                &options(),
                Request::SessionPoll {
                    id: "fixture".into(),
                },
                None,
                &sessions,
            )
            .unwrap();
            if value["lines"].to_string().contains("fixture ready") {
                assert!(value["cells"].to_string().contains("#cd0000"));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Fixture did not produce terminal output"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        execute(
            &backend,
            &options(),
            Request::SessionInput {
                id: "fixture".into(),
                text: "protocol-input\r".into(),
            },
            None,
            &sessions,
        )
        .unwrap();
        loop {
            let value = execute(
                &backend,
                &options(),
                Request::SessionPoll {
                    id: "fixture".into(),
                },
                None,
                &sessions,
            )
            .unwrap();
            if value["exit_code"] == 0 {
                assert!(value["lines"].to_string().contains("protocol-input"));
                assert!(
                    execute(
                        &backend,
                        &options(),
                        Request::SessionInput {
                            id: "fixture".into(),
                            text: "after exit".into(),
                        },
                        None,
                        &sessions
                    )
                    .is_err()
                );
                break;
            }
            assert!(Instant::now() < deadline, "Fixture did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut manager = sessions.lock().unwrap();
        manager.entries.get_mut("fixture").unwrap().touched = Instant::now() - LEASE;
        manager.reap();
        assert!(manager.entries.is_empty());
        manager.entries.insert(
            "owned".into(),
            Managed {
                terminal: Session::fixture().unwrap(),
                touched: Instant::now() - LEASE,
            },
        );
        manager.reap();
        assert!(manager.entries.is_empty());
    }
}
