mod app;
mod argo;
mod backend;
mod clipboard;
mod components;
mod inspector;
mod metrics;
mod model;
mod prometheus;
mod quota;
mod ssh;
mod ssh_terminal;
mod ui;
mod web;

use std::{
    io::{self, IsTerminal},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use crossterm::{
    event::{self, Event, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Kubeconfig file (otherwise kubectl uses KUBECONFIG / ~/.kube/config)
    #[arg(long)]
    kubeconfig: Option<PathBuf>,
    /// Explicit initial context; omit to choose before connecting (does not modify kubeconfig)
    #[arg(long)]
    context: Option<String>,
    /// Initial namespace (defaults to all namespaces)
    #[arg(short, long, conflicts_with = "all_namespaces")]
    namespace: Option<String>,
    /// Explicitly start with all namespaces
    #[arg(short = 'A', long)]
    all_namespaces: bool,
    /// Offline sample data; never calls kubectl
    #[arg(long)]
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
    #[arg(long, conflicts_with = "web")]
    ssh_config: Option<PathBuf>,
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

fn main() -> Result<()> {
    let cli = Cli::parse();
    let prometheus = prometheus::Config::new(cli.prometheus)?;
    let ssh_config = ssh::Config::load(cli.ssh_config.as_deref())?;
    if cli.web {
        return tokio::runtime::Runtime::new()?.block_on(web::serve(web::Options {
            kubeconfig: cli.kubeconfig,
            context: cli.context,
            namespace: cli.namespace,
            demo: cli.demo,
            port: cli.port,
            refresh_seconds: cli.refresh_seconds,
            prometheus,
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
    let worker = (!cli.demo).then(|| backend::Worker::start(cli.kubeconfig.clone(), prometheus));
    let mut app = app::App::new(worker, cli.demo, cli.namespace);
    app.ssh_config = ssh_config;
    app.kubeconfig = cli.kubeconfig;
    app.start(cli.context);
    loop {
        app.poll();
        let size = terminal.size()?;
        let (cols, rows) = ui::ssh_size(size.width, size.height);
        app.prepare_terminals(cols, rows);
        terminal.draw(|frame| ui::draw(frame, &app))?;
        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            app.key(key);
        }
        if app.should_quit {
            break;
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
    Ok(())
}
