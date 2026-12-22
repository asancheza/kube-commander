mod app;
mod argo;
mod backend;
mod benchmark;
mod clipboard;
mod command_log;
mod commands;
mod components;
mod config;
mod cost;
mod custom;
mod diagnostics;
mod events;
mod info;
mod inspector;
mod links;
mod local;
mod logstream;
mod metrics;
mod model;
mod network;
mod operations;
mod preferences;
mod prometheus;
mod quota;
mod rbac;
mod relations;
mod repos;
mod sessions;
mod ssh;
mod ssh_terminal;
mod theme;
mod ui;
mod utility;
mod views;
mod web;

use std::{
    io::{self, IsTerminal},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::{CommandFactory, FromArgMatches, Parser};
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<commands::Command>,
    /// Noninteractive command output
    #[arg(short = 'o', long, global = true, value_enum, default_value_t = commands::Output::Table)]
    output: commands::Output,
    /// Opt in to explicitly confirmed CLI/web writes, Git actions and terminal sessions
    #[arg(long, global = true)]
    allow_sensitive: bool,
    /// Optional node compute-price configuration (costs.json by default)
    #[arg(long, global = true)]
    costs_config: Option<PathBuf>,
    /// TUI color theme (Shift+T opens the live selector)
    #[arg(long, value_enum, default_value_t = theme::Theme::Linear, conflicts_with = "web")]
    theme: theme::Theme,
    /// Start in the local repository manager without selecting a Kubernetes context
    #[arg(long, conflicts_with_all = ["web", "demo"])]
    repos: bool,
    /// Folder containing local Git repositories (defaults to the working directory)
    #[arg(long, global = true)]
    repos_dir: Option<PathBuf>,
    /// Kubeconfig file (otherwise kubectl uses KUBECONFIG / ~/.kube/config)
    #[arg(long, global = true)]
    kubeconfig: Option<PathBuf>,
    /// Explicit initial context; omit to choose before connecting (does not modify kubeconfig)
    #[arg(long, global = true)]
    context: Option<String>,
    /// Initial namespace (defaults to all namespaces)
    #[arg(short, long, global = true, conflicts_with = "all_namespaces")]
    namespace: Option<String>,
    /// Explicitly start with all namespaces
    #[arg(short = 'A', long, global = true)]
    all_namespaces: bool,
    /// Offline sample data; never calls kubectl
    #[arg(long, global = true)]
    demo: bool,
    /// Automatic refresh interval
    #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(5..))]
    refresh_seconds: u64,
    /// Run the local web interface instead of the terminal UI
    #[arg(long)]
    web: bool,
    /// Local web server port (binds only to 127.0.0.1)
    #[arg(long, default_value_t = 7878, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,
    /// SSH route JSON override (default: ~/.config/kube-commander/ssh.json or XDG_CONFIG_HOME)
    #[arg(long, global = true)]
    ssh_config: Option<PathBuf>,
    /// Personal and context-specific browser links (default: ~/.config/kube-commander/links.json)
    #[arg(long, global = true)]
    links_config: Option<PathBuf>,
    /// Resource/metric columns and sorting (default: ~/.config/kube-commander/views.yaml)
    #[arg(long, global = true)]
    views_config: Option<PathBuf>,
    #[command(flatten)]
    prometheus: prometheus::PrometheusArgs,
}

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

struct Panes {
    apps: Vec<app::App>,
    active: usize,
    split: bool,
}

impl Panes {
    fn new(app: app::App) -> Self {
        Self {
            apps: vec![app],
            active: 0,
            split: false,
        }
    }

    fn key(
        &mut self,
        key: KeyEvent,
        size: ratatui::layout::Rect,
        create: impl FnOnce(&app::App) -> app::App,
    ) {
        match key.code {
            KeyCode::F(12) => {
                if !self.split && (size.width < 130 || size.height < 19) {
                    self.apps[self.active].status =
                        "Split needs at least 130 x 19 terminal cells".into();
                    return;
                }
                if self.apps.len() == 1 {
                    let right = create(&self.apps[0]);
                    self.apps.push(right);
                }
                self.split = !self.split;
                self.active = if self.split { 1 } else { 0 };
                self.apps[0].preferences.split = self.split;
                self.apps[0].save_preferences();
            }
            KeyCode::F(11) if self.split => self.active = 1 - self.active,
            _ => {
                self.apps[self.active].key(key);
                if self.apps[self.active].should_quit && self.apps.iter().any(|app| app.mutating) {
                    self.apps[self.active].should_quit = false;
                    self.apps[self.active].status =
                        "Operation in another pane · wait for its result before exiting".into();
                }
            }
        }
    }
}

fn main() -> Result<()> {
    let matches = Cli::command().get_matches();
    let explicit_theme =
        matches.value_source("theme") == Some(clap::parser::ValueSource::CommandLine);
    let cli = Cli::from_arg_matches(&matches)?;
    ensure!(
        cli.command.is_none() || (!cli.web && !cli.repos),
        "CLI commands cannot start a TUI/web session"
    );
    let preferences_path = config::default_path("preferences.json");
    let prefs = preferences::Preferences::load(preferences_path.as_deref())?;
    let theme = if explicit_theme {
        cli.theme
    } else {
        prefs.theme.unwrap_or(cli.theme)
    };
    if matches!(&cli.command, Some(commands::Command::Info)) {
        let mut snapshot = info::snapshot(cli.kubeconfig.as_deref(), theme);
        for (key, path) in [
            ("views", cli.views_config.as_ref()),
            ("costs", cli.costs_config.as_ref()),
            ("ssh", cli.ssh_config.as_ref()),
            ("links", cli.links_config.as_ref()),
        ] {
            if let Some(path) = path {
                snapshot["configuration"][key] = serde_json::json!(path.display().to_string());
            }
        }
        return commands::print_value(&snapshot, cli.output, None);
    }
    if let Some(commands::Command::Benchmark {
        resources,
        iterations,
    }) = &cli.command
    {
        return commands::print_value(
            &serde_json::to_value(benchmark::run(*resources, *iterations)?)?,
            cli.output,
            None,
        );
    }
    let prometheus = prometheus::Config::new(cli.prometheus)?;
    let ssh_config = ssh::Config::load(cli.ssh_config.as_deref())?;
    let links_config = links::Config::load(cli.links_config.as_deref())?;
    let views_file = cli
        .views_config
        .clone()
        .or_else(|| config::default_path("views.yaml"));
    let views_config =
        if cli.views_config.is_some() || views_file.as_ref().is_some_and(|p| p.exists()) {
            views::Config::load(cli.views_config.as_deref())?
        } else {
            prefs.views.clone()
        };
    let costs = cost::Config::load(cli.costs_config.as_deref())?;
    if let Some(command) = cli.command {
        ensure!(
            !cli.web && !cli.repos,
            "CLI commands cannot start a TUI/web session"
        );
        return commands::run(
            command,
            commands::Options {
                kubeconfig: cli.kubeconfig,
                context: cli.context,
                namespace: cli.namespace,
                demo: cli.demo,
                output: cli.output,
                views: views_config,
                costs,
                prometheus,
                allow_sensitive: cli.allow_sensitive,
                repos_dir: cli.repos_dir.unwrap_or(std::env::current_dir()?),
                ssh: ssh_config,
                links: links_config,
            },
        );
    }
    if cli.web {
        return tokio::runtime::Runtime::new()?.block_on(web::serve(web::Options {
            allow_sensitive: cli.allow_sensitive,
            repos_dir: cli.repos_dir.unwrap_or(std::env::current_dir()?),
            ssh: ssh_config,
            links: links_config,
            kubeconfig: cli.kubeconfig,
            context: cli.context,
            namespace: cli.namespace,
            demo: cli.demo,
            port: cli.port,
            refresh_seconds: cli.refresh_seconds,
            prometheus,
            views: views_config,
            views_path: views_file,
            costs,
        }));
    }
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "The TUI requires an interactive terminal. Try --help for options."
    );
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
        original_hook(info);
    }));
    enable_raw_mode().context("Cannot enable raw terminal mode")?;
    let _restore = RestoreTerminal;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    let worker =
        (!cli.demo).then(|| backend::Worker::start(cli.kubeconfig.clone(), prometheus.clone()));
    let mut app = app::App::new(worker, cli.demo, cli.namespace);
    app.preferences_path = preferences_path;
    app.preferences = prefs;
    app.theme = theme;
    app.show_command_log = app.preferences.show_command_log;
    app.inspector_raw = app.preferences.inspector_raw;
    app.inspector_percent = app.preferences.inspector_percent.unwrap_or(42);
    app.views_path = views_file;
    app.costs = costs;
    app.ssh_config = ssh_config;
    app.links_config = links_config;
    app.views_config = views_config;
    app.kubeconfig = cli.kubeconfig.clone();
    app.repos = repos::Browser::new(cli.repos_dir.unwrap_or(std::env::current_dir()?));
    if cli.repos {
        app.open_repos();
    } else {
        app.start(cli.context);
    }
    let mut panes = Panes::new(app);
    if panes.apps[0].preferences.split {
        panes.key(
            KeyEvent::from(KeyCode::F(12)),
            terminal
                .size()
                .map(|s| ratatui::layout::Rect::new(0, 0, s.width, s.height))?,
            |left| {
                let worker = (!left.demo)
                    .then(|| backend::Worker::start(left.kubeconfig.clone(), prometheus.clone()));
                let mut right = app::App::new(worker, left.demo, left.target.namespace.clone());
                right.theme = left.theme;
                right.ssh_config = left.ssh_config.clone();
                right.links_config = left.links_config.clone();
                right.preferences = left.preferences.clone();
                right.preferences_path = left.preferences_path.clone();
                right.views_path = left.views_path.clone();
                right.inspector_percent = left.inspector_percent;
                right.inspector_raw = left.inspector_raw;
                right.show_command_log = left.show_command_log;
                right.repos = repos::Browser::new(left.repos.root.clone());
                right.target = left.target.clone();
                right.contexts = left.contexts.clone();
                right.view = app::View::Resources;
                right.kind = model::Kind::Pods;
                right.views_config = left.views_config.clone();
                right.costs = left.costs.clone();
                right.kubeconfig = left.kubeconfig.clone();
                if !right.target.context.is_empty() {
                    right.refresh();
                }
                right
            },
        );
    }
    loop {
        for app in &mut panes.apps {
            app.poll();
            if let Some(path) = app.pending_editor.take() {
                let result = (|| {
                    let repo = app.repos.repo_root()?;
                    ensure!(
                        path.canonicalize()?.starts_with(repo)
                            && !std::fs::symlink_metadata(&path)?.file_type().is_symlink(),
                        "Editor target changed or is outside the repository"
                    );
                    run_editor(&path)
                })();
                terminal.clear()?;
                app.editor_finished(result);
            }
        }
        let size = terminal.size()?;
        let area = ratatui::layout::Rect::new(0, 0, size.width, size.height);
        for (index, app) in panes.apps.iter_mut().enumerate() {
            if index == 0 || panes.split {
                let (width, height) = if panes.split {
                    let pane = ui::pane_areas(area)[index];
                    (pane.width, pane.height.saturating_sub(1))
                } else {
                    (size.width, size.height)
                };
                let (cols, rows) = ui::ssh_size(width, height, app.busy, app.show_command_log);
                app.prepare_terminals(cols, rows);
            }
        }
        terminal.draw(|frame| {
            if panes.split {
                ui::draw_split(frame, &panes.apps[0], &panes.apps[1], panes.active);
            } else {
                ui::draw(frame, &panes.apps[0]);
            }
        })?;
        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            panes.key(key, area, |left| {
                let worker = (!left.demo)
                    .then(|| backend::Worker::start(left.kubeconfig.clone(), prometheus.clone()));
                let mut right = app::App::new(worker, left.demo, left.target.namespace.clone());
                right.theme = left.theme;
                right.ssh_config = left.ssh_config.clone();
                right.links_config = left.links_config.clone();
                right.views_config = left.views_config.clone();
                right.views_path = left.views_path.clone();
                right.preferences = left.preferences.clone();
                right.preferences_path = left.preferences_path.clone();
                right.inspector_percent = left.inspector_percent;
                right.inspector_raw = left.inspector_raw;
                right.show_command_log = left.show_command_log;
                right.costs = left.costs.clone();
                right.kubeconfig = left.kubeconfig.clone();
                right.repos = repos::Browser::new(left.repos.root.clone());
                right.contexts = left.contexts.clone();
                right.target = left.target.clone();
                right.view = app::View::Resources;
                right.kind = model::Kind::Pods;
                right.refresh();
                right
            });
        }

        if panes.apps.iter().any(|app| app.should_quit) {
            break;
        }
        for (index, app) in panes.apps.iter_mut().enumerate() {
            if index != 0 && !panes.split {
                continue;
            }
            if !app.busy
                && !app.terminal_focused
                && app.pending_ssh.is_none()
                && app.modal.is_none()
                && !app.filtering
                && !app.failed
                && app.last_refresh.elapsed() >= Duration::from_secs(cli.refresh_seconds)
            {
                app.refresh();
            }
        }
    }
    Ok(())
}

fn run_editor(path: &std::path::Path) -> Result<()> {
    let words = editor_words(std::env::var("EDITOR"))?;
    let (program, args) = words.split_first().context("EDITOR is empty")?;
    disable_raw_mode()?;
    let result = (|| {
        execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show)?;
        let status = std::process::Command::new(program)
            .args(args)
            .arg(path)
            .status()
            .with_context(|| format!("Cannot start external editor {program}"))?;
        ensure!(status.success(), "Editor exited with {status}");
        Ok(())
    })();
    enable_raw_mode().context("Cannot restore terminal input")?;
    execute!(io::stdout(), EnterAlternateScreen, crossterm::cursor::Hide)?;
    result
}

fn editor_words(value: std::result::Result<String, std::env::VarError>) -> Result<Vec<String>> {
    let editor = match value {
        Ok(editor) => editor,
        Err(std::env::VarError::NotPresent) => {
            return Ok([
                "vim",
                "-N",
                "-c",
                "filetype plugin indent on",
                "-c",
                "filetype detect",
                "-c",
                "syntax enable",
                "-c",
                "set number ruler showcmd laststatus=2",
            ]
            .map(str::to_owned)
            .into());
        }
        Err(error) => return Err(error).context("EDITOR is not valid Unicode"),
    };
    let words = shlex::split(&editor).context("Invalid quotes in EDITOR")?;
    ensure!(!words.is_empty(), "EDITOR is empty");
    Ok(words)
}

#[cfg(test)]
mod editor_tests {
    use super::*;

    fn demo_pane(kind: model::Kind) -> app::App {
        let mut app = app::App::new(None, true, None);
        app.kind = kind;
        app.view = app::View::Resources;
        app.start(Some("demo-europe".into()));
        app
    }

    #[test]
    fn split_keys_preserve_independent_views_filters_and_state() {
        let mut panes = Panes::new(demo_pane(model::Kind::Nodes));
        let size = ratatui::layout::Rect::new(0, 0, 150, 40);
        panes.key(KeyEvent::from(KeyCode::F(12)), size, |_| {
            demo_pane(model::Kind::Pods)
        });
        assert!(panes.split);
        assert_eq!(panes.active, 1);
        panes.key(KeyEvent::from(KeyCode::Char('/')), size, |_| unreachable!());
        panes.key(KeyEvent::from(KeyCode::Char('g')), size, |_| unreachable!());
        assert_eq!(panes.apps[1].filter, "g");
        assert!(panes.apps[0].filter.is_empty());
        assert_eq!(panes.apps[0].kind, model::Kind::Nodes);
        assert_eq!(panes.apps[1].kind, model::Kind::Pods);
        panes.key(KeyEvent::from(KeyCode::F(11)), size, |_| unreachable!());
        assert_eq!(panes.active, 0);
        panes.key(KeyEvent::from(KeyCode::F(12)), size, |_| unreachable!());
        assert!(!panes.split);
        panes.key(KeyEvent::from(KeyCode::F(12)), size, |_| unreachable!());
        assert!(panes.split);
        assert_eq!(panes.apps[1].filter, "g");
    }

    #[test]
    fn split_rejects_small_screens_and_quitting_during_other_pane_mutation() {
        let mut panes = Panes::new(demo_pane(model::Kind::Nodes));
        panes.key(
            KeyEvent::from(KeyCode::F(12)),
            ratatui::layout::Rect::new(0, 0, 129, 40),
            |_| unreachable!(),
        );
        assert!(!panes.split);
        assert!(panes.apps[0].status.contains("130 x 19"));
        let size = ratatui::layout::Rect::new(0, 0, 150, 40);
        panes.key(KeyEvent::from(KeyCode::F(12)), size, |_| {
            demo_pane(model::Kind::Pods)
        });
        panes.apps[0].mutating = true;
        panes.key(KeyEvent::from(KeyCode::Char('q')), size, |_| unreachable!());
        assert!(!panes.apps[1].should_quit);
        panes.apps[0].mutating = false;
        panes.key(KeyEvent::from(KeyCode::Char('q')), size, |_| unreachable!());
        assert!(panes.apps[1].should_quit);
    }

    #[test]
    fn cli_subcommands_inherit_scope_and_output_flags_without_conflict_panics() {
        Cli::command().debug_assert();
        for args in [
            vec!["kc", "info"],
            vec![
                "kc",
                "get",
                "pods",
                "-n",
                "payments",
                "--context",
                "chosen",
                "-o",
                "json",
            ],
            vec!["kc", "events", "--demo", "--event-type", "Normal", "-A"],
            vec![
                "kc",
                "rbac",
                "--demo",
                "--subject",
                "alice",
                "--groups",
                "developers",
            ],
            vec!["kc", "logs", "gateway", "--demo"],
            vec!["kc", "diagnostics", "--demo"],
            vec!["kc", "benchmark", "--resources", "1000"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
        assert!(Cli::try_parse_from(["kc", "get", "pods", "-n", "payments", "-A"]).is_err());
    }

    #[test]
    fn cli_accepts_modern_themes_and_rejects_unknown_names() {
        assert_eq!(
            Cli::try_parse_from(["kc", "--demo"]).unwrap().theme,
            theme::Theme::Linear
        );
        for (name, expected) in [
            ("linear", theme::Theme::Linear),
            ("linear-light", theme::Theme::LinearLight),
            ("dark", theme::Theme::Dark),
            ("light", theme::Theme::Light),
            ("tokyo-night", theme::Theme::TokyoNight),
            ("catppuccin-mocha", theme::Theme::CatppuccinMocha),
            ("catppuccin-latte", theme::Theme::CatppuccinLatte),
            ("rose-pine", theme::Theme::RosePine),
            ("nord", theme::Theme::Nord),
        ] {
            assert_eq!(
                Cli::try_parse_from(["kc", "--demo", "--theme", name])
                    .unwrap()
                    .theme,
                expected
            );
        }
        assert!(Cli::try_parse_from(["kc", "--theme", "unknown"]).is_err());
        assert!(Cli::try_parse_from(["kc", "--web", "--demo"]).is_ok());
        assert!(Cli::try_parse_from(["kc", "--web", "--theme", "nord"]).is_err());
    }

    #[test]
    fn editor_defaults_to_vim_and_preserves_explicit_configuration() {
        assert_eq!(
            editor_words(Err(std::env::VarError::NotPresent)).unwrap(),
            [
                "vim",
                "-N",
                "-c",
                "filetype plugin indent on",
                "-c",
                "filetype detect",
                "-c",
                "syntax enable",
                "-c",
                "set number ruler showcmd laststatus=2",
            ]
        );
        assert_eq!(
            editor_words(Ok("code --wait".into())).unwrap(),
            ["code", "--wait"]
        );
        assert_eq!(
            editor_words(Ok("vim -u NONE".into())).unwrap(),
            ["vim", "-u", "NONE"]
        );
        assert!(editor_words(Ok("".into())).is_err());
        assert!(editor_words(Ok("'unterminated".into())).is_err());
    }
}
