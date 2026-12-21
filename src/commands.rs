use crate::{
    backend::{self, Backend, Request, Response, Target},
    model::Kind,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum Output {
    #[default]
    Table,
    Json,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum MetricRange {
    #[default]
    #[value(name = "1h")]
    Hour,
    #[value(name = "6h")]
    SixHours,
    #[value(name = "24h")]
    Day,
}

impl MetricRange {
    fn history(self) -> crate::metrics::HistoryRange {
        match self {
            Self::Hour => crate::metrics::HistoryRange::Hour,
            Self::SixHours => crate::metrics::HistoryRange::SixHours,
            Self::Day => crate::metrics::HistoryRange::Day,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ResourceKind {
    Nodes,
    Pods,
    Deployments,
    Namespaces,
    Resourcequotas,
    Argo,
}
impl ResourceKind {
    fn kind(self) -> Kind {
        match self {
            Self::Nodes => Kind::Nodes,
            Self::Pods => Kind::Pods,
            Self::Deployments => Kind::Deployments,
            Self::Namespaces => Kind::Namespaces,
            Self::Resourcequotas => Kind::ResourceQuotas,
            Self::Argo => Kind::Argo,
        }
    }
}

#[derive(Args)]
pub struct LogArgs {
    /// Pod name, or namespace/name
    name: String,
    /// Keep the stream open and print new lines until Ctrl+C or the container stops
    #[arg(long, short = 'f')]
    follow: bool,
    /// One container; without it every container is read and each line is prefixed
    #[arg(long, short = 'c')]
    container: Option<String>,
    /// Lines of history before new output (0-5000; default 200)
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=5000))]
    tail: Option<u32>,
    /// Print only matching lines: space-separated terms that must all match; !term hides lines (ASCII case ignored)
    #[arg(long)]
    grep: Option<String>,
}

impl LogArgs {
    /// Without these options the command keeps the original snapshot output.
    fn streams(&self) -> bool {
        self.follow || self.container.is_some() || self.tail.is_some() || self.grep.is_some()
    }
}

#[derive(Args)]
pub struct EventArgs {
    #[arg(long)]
    event_type: Option<String>,
    #[arg(long)]
    resource: Option<String>,
    #[arg(long)]
    reason: Option<String>,
    /// Look back this many seconds; omitted includes all returned events
    #[arg(long)]
    since_seconds: Option<u64>,
}

#[derive(Args)]
pub struct SubjectArgs {
    #[arg(long, default_value = "User")]
    subject_kind: String,
    #[arg(long)]
    subject: String,
    #[arg(long)]
    subject_namespace: Option<String>,
    #[arg(long, value_delimiter = ',')]
    groups: Vec<String>,
}

#[derive(Args, Default)]
pub struct Confirmation {
    /// Exact confirmation identity printed by the preview; also requires --allow-sensitive
    #[arg(long)]
    confirm: Option<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum SelectionKind {
    Nodes,
    Pods,
    Deployments,
    Namespaces,
    Resourcequotas,
    Jobs,
    Cronjobs,
    Services,
}

impl SelectionKind {
    fn request(self, target: Target) -> Request {
        let kind = match self {
            Self::Nodes => Kind::Nodes,
            Self::Pods => Kind::Pods,
            Self::Deployments => Kind::Deployments,
            Self::Namespaces => Kind::Namespaces,
            Self::Resourcequotas => Kind::ResourceQuotas,
            Self::Jobs | Self::Cronjobs | Self::Services => {
                let (group, plural, kind) = match self {
                    Self::Jobs => ("batch", "jobs", "Job"),
                    Self::Cronjobs => ("batch", "cronjobs", "CronJob"),
                    _ => ("", "services", "Service"),
                };
                return Request::Custom {
                    target,
                    resource_type: crate::custom::Type {
                        group: group.into(),
                        version: "v1".into(),
                        plural: plural.into(),
                        kind: kind.into(),
                        namespaced: true,
                    },
                };
            }
        };
        Request::Fetch { target, kind }
    }
}

#[derive(Args)]
pub struct Selection {
    #[arg(value_enum)]
    kind: SelectionKind,
    /// Name or namespace/name; ambiguous names fail
    name: String,
}

#[derive(Args)]
pub struct CustomArgs {
    /// Plural API resource name, e.g. cronjobs
    plural: String,
    #[arg(long, default_value = "")]
    group: String,
    #[arg(long, default_value = "v1")]
    version: String,
    #[arg(long)]
    kind: String,
    /// API resource is cluster-scoped (default is namespaced)
    #[arg(long)]
    cluster_scoped: bool,
    #[arg(long)]
    name: Option<String>,
}

impl CustomArgs {
    fn resource_type(&self) -> crate::custom::Type {
        crate::custom::Type {
            group: self.group.clone(),
            version: self.version.clone(),
            plural: self.plural.clone(),
            kind: self.kind.clone(),
            namespaced: !self.cluster_scoped,
        }
    }
}

#[derive(Subcommand)]
pub enum ExplorerCommand {
    /// Discover listable Kubernetes API types and their scope
    Discover,
    /// Query an explicit served API type; includes built-in and custom resources
    Get(CustomArgs),
    /// Trace relations for an instance of an explicit API type
    Relations(CustomArgs),
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum KubernetesAction {
    Cordon,
    Uncordon,
    Drain,
    Restart,
}

#[derive(Subcommand)]
pub enum RepoCommand {
    /// List configured repositories or a directory inside --repo
    Browse {
        #[arg(default_value = ".")]
        directory: PathBuf,
    },
    /// Read a bounded UTF-8 file without launching an editor
    Read { path: PathBuf },
    /// Show staged and unstaged Git diffs; external diff/textconv disabled
    Diff,
    /// Open a file in $EDITOR (default vi), using the native terminal
    Edit {
        path: PathBuf,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Create an empty file without overwriting
    NewFile {
        path: PathBuf,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Stage one existing regular file, never recursively
    Stage {
        path: PathBuf,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Create and switch to a new branch
    Branch {
        name: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Commit staged files only; does not stage files or add trailers
    Commit {
        message: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Push the current branch to an explicit existing remote
    Push {
        remote: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Create a pull request with an explicit base
    PullRequest {
        #[arg(long)]
        base: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long)]
        draft: bool,
        #[command(flatten)]
        confirmation: Confirmation,
    },
}

#[derive(Subcommand)]
pub enum BookmarkCommand {
    /// List personal/global links; optionally include current-context and HTTPProxy links
    List {
        #[arg(long)]
        current_context: bool,
        #[arg(long)]
        network: bool,
    },
    /// Open exactly one configured link; confirmation is its exact URL
    Open {
        name: String,
        #[arg(long)]
        current_context: bool,
        #[arg(long)]
        network: bool,
        #[command(flatten)]
        confirmation: Confirmation,
    },
}

#[derive(Subcommand)]
pub enum SessionCommand {
    /// Local shell with a context-pinned kubeconfig overlay; Ctrl+] stops the session
    Local {
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Node SSH using configured routes and a fresh UID/address check; Ctrl+] stops
    Ssh {
        name: String,
        /// Explicit manual IPv4/IPv6 instead of a Kubernetes node; no cluster query
        #[arg(long)]
        manual: bool,
        /// Explicit single-line remote command on the selected node (otherwise interactive shell)
        #[arg(long, conflicts_with = "manual")]
        command: Option<String>,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Shell inside a running pod container; explicit container, no shell fallback
    Exec {
        name: String,
        #[arg(long)]
        container: String,
        #[arg(long, default_value = "/bin/sh")]
        shell: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Forward pod/NAME or service/NAME to 127.0.0.1 only; Ctrl+] stops
    Forward {
        resource: String,
        #[arg(long)]
        local: u16,
        #[arg(long)]
        remote: u16,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Create, attach and request cleanup of an ephemeral utility pod
    Utility {
        name: String,
        #[arg(long, value_enum, default_value = "busybox")]
        preset: crate::utility::Preset,
        #[command(flatten)]
        confirmation: Confirmation,
    },
}

#[derive(Subcommand)]
pub enum Command {
    /// Application version, configuration paths, theme and dependencies; no cluster calls
    Info,
    /// List kubeconfig contexts and the optional --context selection; metadata only, no cluster calls
    Contexts,
    /// Read Kubernetes resources without starting an interactive interface
    Get {
        #[arg(value_enum)]
        kind: ResourceKind,
        name: Option<String>,
        #[arg(long)]
        sort: Option<String>,
        #[arg(long)]
        descending: bool,
    },
    /// Cluster health and API-server information
    Overview,
    /// Metrics Server samples and optional Prometheus history
    Metrics {
        /// Prometheus history window, matching the TUI/web ranges
        #[arg(long, value_enum, default_value = "1h")]
        range: MetricRange,
    },
    /// List Normal/Warning events with explicit filters
    Events(EventArgs),
    /// Trace RBAC bindings and roles; not a full authorization decision
    Rbac(SubjectArgs),
    /// Pod logs: a bounded snapshot, or a live stream with --follow
    Logs(LogArgs),
    /// Namespace-scoped network inventory and discovery warnings
    Network,
    /// Discover APIs and query explicit built-in or custom resource types
    #[command(subcommand)]
    Explorer(ExplorerCommand),
    /// Owner/controller relationships for a selected resource
    Relations(Selection),
    /// Effective rule list in one namespace; not a complete authorization decision
    Permissions,
    /// Bounded logs for one kubectl-selected Job Pod, not every owned Pod
    JobLogs { name: String },
    /// Preview or confirm Deployment scaling, with UID/resourceVersion safeguards
    Scale {
        name: String,
        replicas: u32,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Suspend future CronJob scheduling; running Jobs are not stopped
    Suspend {
        name: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Resume CronJob scheduling; missed schedules may run immediately
    Resume {
        name: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Create a uniquely named Job from a CronJob template
    Trigger {
        name: String,
        job_name: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Gracefully delete a Pod, Job, or ENTIRE Namespace; never force/finalizer removal
    Delete {
        #[command(flatten)]
        selection: Selection,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Replace spec.hard with explicit KEY=QUANTITY entries; all other quota fields retained
    Quota {
        name: String,
        #[arg(long = "hard", required = true)]
        hard: Vec<String>,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Preview or confirm cordon/uncordon/drain (nodes) or rollout restart (deployments)
    Action {
        #[arg(value_enum)]
        action: KubernetesAction,
        name: String,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Create a bounded nonprivileged utility pod; use session utility to attach/clean up
    Utility {
        name: String,
        #[arg(long, value_enum, default_value = "busybox")]
        preset: crate::utility::Preset,
        #[command(flatten)]
        confirmation: Confirmation,
    },
    /// Local repository commands; no Kubernetes context or queries required
    Repo {
        /// Relative repository path within --repos-dir; omit to list repositories
        #[arg(long)]
        repo: Option<PathBuf>,
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// List or explicitly open configured and discovered browser bookmarks
    #[command(subcommand)]
    Bookmarks(BookmarkCommand),
    /// Preview or explicitly start real native terminal sessions; Ctrl+] stops
    #[command(subcommand)]
    Session(SessionCommand),
    /// Preview selected, redacted diagnostics; export is local and explicitly confirmed
    Diagnostics {
        #[arg(long, value_delimiter = ',', default_value = "info,overview,resources")]
        select: Vec<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long, requires = "file")]
        confirm_export: bool,
        #[arg(long, value_enum, default_value = "nodes")]
        kind: ResourceKind,
        #[arg(long)]
        subject: Option<String>,
    },
    /// Synthetic local rendering, memory, pagination and cancellation benchmark
    Benchmark {
        #[arg(long, default_value_t = 10000)]
        resources: usize,
        #[arg(long, default_value_t = 5)]
        iterations: usize,
    },
}

pub struct Options {
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
    pub namespace: Option<String>,
    pub demo: bool,
    pub output: Output,
    pub views: crate::views::Config,
    pub costs: crate::cost::Config,
    pub prometheus: crate::prometheus::Config,
    pub allow_sensitive: bool,
    pub repos_dir: PathBuf,
    pub ssh: crate::ssh::Config,
    pub links: crate::links::Config,
}

fn find_pod(
    name: &str,
    target: &Target,
    execute: &dyn Fn(Request) -> Result<backend::Reply>,
) -> Result<crate::model::Resource> {
    let reply = execute(Request::Fetch {
        target: target.clone(),
        kind: Kind::Pods,
    })?;
    let Response::Rows(rows) = reply.response else {
        bail!("No pod list returned")
    };
    let mut found = rows
        .into_iter()
        .filter(|row| row.name == name || row.identity() == name);
    let row = found
        .next()
        .context("Pod not found in the selected scope")?;
    ensure!(
        found.next().is_none(),
        "Pod name is ambiguous; specify --namespace"
    );
    Ok(row)
}

/// Prints a log stream as it arrives: text lines, or one JSON object per line
/// with `--output json`. Ctrl+C stops kubectl and ends the command normally.
fn stream_logs(
    args: &LogArgs,
    target: &Target,
    pod: crate::model::Resource,
    options: &Options,
) -> Result<()> {
    use crate::logstream::{DEFAULT_TAIL, Query, Spec, Stream};
    let mut spec = Spec::for_pod(
        target,
        &pod,
        args.container.clone(),
        args.tail.unwrap_or(DEFAULT_TAIL),
    )?;
    spec.follow = args.follow;
    let stream = if options.demo {
        let names = crate::logstream::containers(&pod.raw)
            .into_iter()
            .map(|c| c.name)
            .collect();
        Stream::demo(spec, names)
    } else {
        Stream::start(
            spec,
            std::ffi::OsStr::new("kubectl"),
            options.kubeconfig.as_deref(),
            &crate::command_log::Log::default(),
        )?
    };
    let interrupted = Arc::new(AtomicBool::new(false));
    if args.follow {
        let flag = interrupted.clone();
        std::thread::spawn(move || {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                runtime.block_on(async {
                    if tokio::signal::ctrl_c().await.is_ok() {
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                });
            }
        });
    }
    let query = Query {
        filter: args.grep.clone().unwrap_or_default(),
        search: String::new(),
    };
    let printed = print_stream(
        &stream,
        &query,
        options.output,
        &interrupted,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    )?;
    match printed {
        Printed::Done => Ok(()),
        Printed::Closed => {
            stream.close();
            Ok(())
        }
        Printed::Failed(error) => {
            // On Windows Ctrl+C reaches kubectl too, and it can exit before
            // the signal reaches this process: that is not a failure.
            std::thread::sleep(std::time::Duration::from_millis(300));
            if interrupted.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(());
            }
            Err(anyhow::anyhow!(error)).context(format!("Live logs for {} failed", pod.identity()))
        }
    }
}

/// How printing a log stream ended.
#[derive(Debug, PartialEq)]
enum Printed {
    /// The stream ended and every line was printed.
    Done,
    /// Ctrl+C, or the reader of the output went away (for example `| head`).
    Closed,
    /// kubectl failed; the text is its last error line.
    Failed(String),
}

/// Prints the stream's lines that `query` keeps until the stream ends, the
/// output closes or `interrupted` is set. Warns on `errors` when the buffer
/// dropped lines before they could be printed.
fn print_stream(
    stream: &crate::logstream::Stream,
    query: &crate::logstream::Query,
    output: Output,
    interrupted: &AtomicBool,
    out: &mut dyn std::io::Write,
    errors: &mut dyn std::io::Write,
) -> Result<Printed> {
    use crate::logstream::{POLL_LIMIT, Status};
    let mut last = 0;
    loop {
        let (lines, more, status) = {
            let state = stream.state();
            let (lines, more) = state.buffer.since(last, POLL_LIMIT);
            (lines, more, state.status.clone())
        };
        let dropped = lines
            .first()
            .map_or(0, |line| line.seq.saturating_sub(last + 1));
        if dropped > 0 {
            let _ = writeln!(
                errors,
                "kube-commander: {dropped} lines were dropped before they could be printed"
            );
        }
        for line in &lines {
            last = line.seq;
            if !query.keeps(line) {
                continue;
            }
            let written = match output {
                Output::Json => writeln!(out, "{}", serde_json::to_string(line)?),
                Output::Table => match &line.container {
                    Some(container) => writeln!(out, "[{container}] {}", line.text),
                    None => writeln!(out, "{}", line.text),
                },
            };
            if written.is_err() {
                return Ok(Printed::Closed);
            }
        }
        let _ = out.flush();
        if interrupted.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(Printed::Closed);
        }
        if !more && !status.running() {
            return Ok(match status {
                Status::Failed(error) => Printed::Failed(error),
                _ => Printed::Done,
            });
        }
        if !more {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
}

pub fn print_value(value: &Value, output: Output, view: Option<&crate::views::View>) -> Result<()> {
    if matches!(output, Output::Table)
        && let Some(rows) = value.get("rows").and_then(Value::as_array)
    {
        println!(
            "{}",
            view.map_or_else(
                || "NAME / NAMESPACE\tSTATUS\tSUMMARY".into(),
                |view| view
                    .columns
                    .iter()
                    .map(|c| c.header())
                    .collect::<Vec<_>>()
                    .join("\t")
            )
        );
        for row in rows {
            if let Some(view) = view {
                let resource: crate::model::Resource = serde_json::from_value(row.clone())?;
                println!(
                    "{}",
                    view.columns
                        .iter()
                        .map(|c| c.resource(&resource))
                        .collect::<Vec<_>>()
                        .join("\t")
                );
                continue;
            }
            let name = row["name"].as_str().unwrap_or("-");
            let identity = row["namespace"]
                .as_str()
                .map_or_else(|| name.into(), |ns| format!("{ns}/{name}"));
            println!(
                "{}\t{}\t{}",
                crate::model::clean(&identity),
                crate::model::clean(row["status"].as_str().unwrap_or("-")),
                crate::model::clean(row["summary"].as_str().unwrap_or("-"))
            );
        }
        if let Some(warnings) = value.get("warnings").and_then(Value::as_array) {
            for warning in warnings {
                eprintln!("Warning: {warning}");
            }
        }
    } else {
        println!("{}", serde_json::to_string_pretty(value)?);
    }
    Ok(())
}

pub fn run(command: Command, options: Options) -> Result<()> {
    let command = match command {
        Command::Contexts => return emit(contexts_reply(&options)?, None, &options),
        Command::Repo { repo, command } => return run_repo(repo, command, &options),
        Command::Bookmarks(command) => return run_bookmarks(command, &options),
        command => command,
    };
    let context = options
        .context
        .clone()
        .or_else(|| options.demo.then(|| "demo-europe".into()))
        .context("Noninteractive queries require --context CONTEXT (or --demo)")?;
    ensure!(
        !context.trim().is_empty() && !context.chars().any(char::is_control),
        "An explicit context without control characters is required"
    );
    let target = Target {
        context,
        namespace: options.namespace.clone(),
    };
    let backend = make_backend(&options);
    let execute = |request| {
        if options.demo {
            backend::demo(request)
        } else {
            backend.execute(request)
        }
    };
    if let Command::Logs(args) = &command
        && args.streams()
    {
        let pod = find_pod(&args.name, &target, &execute)?;
        return stream_logs(args, &target, pod, &options);
    }
    if !matches!(
        &command,
        Command::Get { .. }
            | Command::Overview
            | Command::Metrics { .. }
            | Command::Events(_)
            | Command::Rbac(_)
            | Command::Logs(_)
            | Command::Diagnostics { .. }
            | Command::Info
            | Command::Benchmark { .. }
    ) {
        return run_extended(command, target, &options, &execute);
    }
    let (request, sort, name, export) = match command {
        Command::Get {
            kind,
            name,
            sort,
            descending,
        } => {
            ensure!(
                !descending || sort.is_some(),
                "--descending requires --sort"
            );
            (
                Request::Fetch {
                    target: target.clone(),
                    kind: kind.kind(),
                },
                sort.map(|column| crate::views::Sort { column, descending }),
                name,
                None,
            )
        }
        Command::Overview => (
            Request::Overview {
                target: target.clone(),
            },
            None,
            None,
            None,
        ),
        Command::Metrics { range } => (
            Request::Metrics {
                target: target.clone(),
                range: range.history(),
            },
            None,
            None,
            None,
        ),
        Command::Events(args) => (
            Request::Events {
                target: target.clone(),
                filter: crate::events::Filter {
                    event_type: args.event_type,
                    resource: args.resource,
                    reason: args.reason,
                    since_seconds: args.since_seconds,
                },
            },
            None,
            None,
            None,
        ),
        Command::Rbac(args) => (
            Request::Rbac {
                target: target.clone(),
                subject: crate::rbac::Subject {
                    kind: args.subject_kind,
                    name: args.subject,
                    namespace: args.subject_namespace,
                    groups: args.groups,
                },
            },
            None,
            None,
            None,
        ),
        Command::Logs(args) => (
            Request::Logs {
                target: target.clone(),
                resource: find_pod(&args.name, &target, &execute)?,
            },
            None,
            None,
            None,
        ),
        Command::Diagnostics {
            select,
            file,
            confirm_export,
            kind,
            subject,
        } => {
            ensure!(
                file.is_none() || confirm_export,
                "Review the preview first; export requires --confirm-export"
            );
            (
                Request::Diagnostics {
                    target: target.clone(),
                    selected: select,
                    kind: kind.kind(),
                    subject: subject.map(|name| crate::rbac::Subject {
                        kind: "User".into(),
                        name,
                        namespace: None,
                        groups: vec![],
                    }),
                },
                None,
                None,
                file,
            )
        }
        Command::Info | Command::Benchmark { .. } => {
            bail!("Command requires the metadata/benchmark dispatcher")
        }
        _ => unreachable!("Extended command dispatched above"),
    };
    let row_kind = match &request {
        Request::Fetch { kind, .. } => Some(*kind),
        _ => None,
    };
    let row_view = match &request {
        Request::Fetch { kind, .. } => options.views.resource(
            *kind,
            &crate::custom::Type {
                group: String::new(),
                version: "v1".into(),
                plural: kind.resource().into(),
                kind: "Resource".into(),
                namespaced: kind.namespaced(),
            },
        ),
        Request::Events { .. } => options.views.named("events"),
        Request::Rbac { .. } => options.views.named("rbac"),
        _ => None,
    };
    let mut reply = execute(request)?;
    let rows = match &mut reply.response {
        Response::Rows(rows) => Some(rows),
        Response::Argo(inventory) => Some(&mut inventory.rows),
        Response::Rbac(inventory) => Some(&mut inventory.rows),
        _ => None,
    };
    if let Some(rows) = rows {
        if row_kind == Some(Kind::Nodes) {
            options.costs.apply(rows);
        }
        {
            let view = row_view;
            if let Some(sort) = &sort {
                ensure!(
                    view.is_some_and(|view| view.columns.iter().any(|c| c.header() == sort.column))
                        || crate::views::default_column(&sort.column).is_some(),
                    "Unknown sort column '{}'",
                    sort.column
                );
            }
            crate::views::sort_resources(view, rows, sort.as_ref());
        }
        if let Some(name) = name {
            rows.retain(|row| row.name == name || row.identity() == name);
            ensure!(!rows.is_empty(), "Resource not found in the selected scope");
        }
    }
    let mut value = backend::response_value(reply.response)?;
    value["context"] = serde_json::json!(target.context);
    value["namespace"] = serde_json::json!(target.namespace);
    value["warnings"] = serde_json::json!(reply.warnings);
    if value["type"] == "rbac" {
        value["rows"] = value["inventory"]["rows"].clone();
        let mut warnings = value["warnings"].as_array().cloned().unwrap_or_default();
        warnings.extend(
            value["inventory"]["warnings"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        value["warnings"] = Value::Array(warnings);
    }
    print_value(&value, options.output, row_view)?;
    if let Some(path) = export {
        let bundle: crate::diagnostics::Bundle = serde_json::from_value(value["bundle"].clone())?;
        crate::diagnostics::write_bundle(&bundle, &path)?;
        eprintln!("Diagnostic bundle saved locally: {}", path.display());
    }
    Ok(())
}

fn make_backend(options: &Options) -> Backend {
    Backend::new(options.kubeconfig.clone(), Arc::new(AtomicBool::new(false)))
        .with_prometheus(options.prometheus.clone())
}

fn contexts_reply(options: &Options) -> Result<backend::Reply> {
    let request = Request::Bootstrap {
        preferred: options.context.clone(),
    };
    if options.demo {
        backend::demo(request)
    } else {
        make_backend(options).execute(request)
    }
}

fn target_for(options: &Options) -> Result<Target> {
    let context = options
        .context
        .clone()
        .or_else(|| options.demo.then(|| "demo-europe".into()))
        .context("This command requires --context CONTEXT (or --demo)")?;
    ensure!(
        !context.trim().is_empty() && !context.chars().any(char::is_control),
        "An explicit context without control characters is required"
    );
    Ok(Target {
        context,
        namespace: options.namespace.clone(),
    })
}

fn authorized(
    confirmation: &Confirmation,
    identity: &str,
    allow_sensitive: bool,
    demo: bool,
) -> Result<bool> {
    if let Some(supplied) = &confirmation.confirm {
        ensure!(
            supplied == identity,
            "Confirmation must exactly match {identity:?}"
        );
    }
    Ok(allow_sensitive && !demo && confirmation.confirm.is_some())
}

fn preview(
    options: &Options,
    confirmation: &Confirmation,
    identity: &str,
    review: impl Into<Value>,
) -> Result<bool> {
    let allowed = authorized(
        confirmation,
        identity,
        options.allow_sensitive,
        options.demo,
    )?;
    if !allowed {
        print_value(
            &serde_json::json!({
                "type": "preview",
                "review": review.into(),
                "confirmation": identity,
                "required": "--allow-sensitive and --confirm with the exact confirmation identity",
                "demo": options.demo,
                "executed": false
            }),
            options.output,
            None,
        )?;
    }
    Ok(allowed)
}

fn emit(reply: backend::Reply, target: Option<&Target>, options: &Options) -> Result<()> {
    let mut value = backend::response_value(reply.response)?;
    value["warnings"] = serde_json::json!(reply.warnings);
    if let Some(target) = target {
        value["context"] = serde_json::json!(target.context);
        value["namespace"] = serde_json::json!(target.namespace);
    }
    if value["inventory"]["rows"].is_array() {
        value["rows"] = value["inventory"]["rows"].clone();
    }
    print_value(&value, options.output, None)?;
    if matches!(options.output, Output::Table) && value["rows"].is_array() {
        for key in ["report", "body"] {
            if let Some(text) = value[key].as_str() {
                println!("\n{}", crate::model::clean(text));
            }
        }
        if value["partial"] == true {
            eprintln!("Warning: Inventory is partial; review the discovery report");
        }
    }
    Ok(())
}

fn select_resource(
    execute: &impl Fn(Request) -> Result<backend::Reply>,
    request: Request,
    name: &str,
) -> Result<crate::model::Resource> {
    let reply = execute(request)?;
    for warning in reply.warnings {
        eprintln!("Warning: {}", crate::model::clean(&warning));
    }
    let rows = match reply.response {
        Response::Rows(rows) => rows,
        Response::Network(inventory) => inventory.rows,
        Response::Argo(inventory) => inventory.rows,
        _ => bail!("No resource list returned"),
    };
    unique_resource(rows, name)
}

fn unique_resource(
    rows: Vec<crate::model::Resource>,
    name: &str,
) -> Result<crate::model::Resource> {
    let mut found = rows
        .into_iter()
        .filter(|row| row.name == name || row.identity() == name);
    let row = found
        .next()
        .context("Resource not found in the selected scope")?;
    ensure!(
        found.next().is_none(),
        "Resource name is ambiguous; specify namespace/name or --namespace"
    );
    Ok(row)
}

fn quota_entries(entries: Vec<String>) -> Result<crate::quota::Limits> {
    let mut hard = crate::quota::Limits::new();
    for entry in entries {
        let (key, value) = entry
            .split_once('=')
            .context("Quota limits must be KEY=QUANTITY")?;
        ensure!(
            hard.insert(key.into(), value.into()).is_none(),
            "Duplicate quota key: {key}"
        );
    }
    crate::quota::validate(&hard)?;
    Ok(hard)
}

fn run_extended(
    command: Command,
    target: Target,
    options: &Options,
    execute: &impl Fn(Request) -> Result<backend::Reply>,
) -> Result<()> {
    let request = match command {
        Command::Network => Request::Network {
            target: target.clone(),
        },
        Command::Permissions => Request::Permissions {
            target: target.clone(),
        },
        Command::Explorer(ExplorerCommand::Discover) => Request::DiscoverTypes {
            target: target.clone(),
        },
        Command::Explorer(ExplorerCommand::Get(args)) => {
            let ty = args.resource_type();
            ty.validate()?;
            let mut reply = execute(Request::Custom {
                target: target.clone(),
                resource_type: ty,
            })?;
            if let Some(name) = args.name {
                let Response::Rows(rows) = reply.response else {
                    bail!("No resource list returned")
                };
                reply.response = Response::Rows(vec![unique_resource(rows, &name)?]);
            }
            return emit(reply, Some(&target), options);
        }
        Command::Explorer(ExplorerCommand::Relations(args)) => {
            let ty = args.resource_type();
            ty.validate()?;
            let name = args.name.context("Explorer relations requires --name")?;
            let resource = select_resource(
                execute,
                Request::Custom {
                    target: target.clone(),
                    resource_type: ty,
                },
                &name,
            )?;
            Request::Relations {
                target: target.clone(),
                resource,
            }
        }
        Command::Relations(selection) => Request::Relations {
            target: target.clone(),
            resource: select_resource(
                execute,
                selection.kind.request(target.clone()),
                &selection.name,
            )?,
        },
        Command::JobLogs { name } => Request::JobLogs {
            target: target.clone(),
            resource: select_resource(execute, SelectionKind::Jobs.request(target.clone()), &name)?,
        },
        Command::Scale {
            name,
            replicas,
            confirmation,
        } => {
            return run_change(
                SelectionKind::Deployments,
                name,
                crate::operations::Change::Scale { replicas },
                confirmation,
                target,
                options,
                execute,
            );
        }
        Command::Suspend { name, confirmation } => {
            return run_change(
                SelectionKind::Cronjobs,
                name,
                crate::operations::Change::Suspend { suspend: true },
                confirmation,
                target,
                options,
                execute,
            );
        }
        Command::Resume { name, confirmation } => {
            return run_change(
                SelectionKind::Cronjobs,
                name,
                crate::operations::Change::Suspend { suspend: false },
                confirmation,
                target,
                options,
                execute,
            );
        }
        Command::Trigger {
            name,
            job_name,
            confirmation,
        } => {
            return run_change(
                SelectionKind::Cronjobs,
                name,
                crate::operations::Change::Trigger { job_name },
                confirmation,
                target,
                options,
                execute,
            );
        }
        Command::Delete {
            selection,
            confirmation,
        } => {
            let kind = match selection.kind {
                SelectionKind::Pods => crate::operations::DeleteKind::Pod,
                SelectionKind::Jobs => crate::operations::DeleteKind::Job,
                SelectionKind::Namespaces => crate::operations::DeleteKind::Namespace,
                _ => bail!("Delete supports only pods, jobs and namespaces"),
            };
            return run_change(
                selection.kind,
                selection.name,
                crate::operations::Change::Delete { kind },
                confirmation,
                target,
                options,
                execute,
            );
        }
        Command::Quota {
            name,
            hard,
            confirmation,
        } => {
            let hard = quota_entries(hard)?;
            let resource = select_resource(
                execute,
                SelectionKind::Resourcequotas.request(target.clone()),
                &name,
            )?;
            let review = crate::quota::review(&resource, &hard)?;
            if !preview(
                options,
                &confirmation,
                &resource.identity(),
                serde_json::json!({
                    "context":target.context,
                    "resource":resource.identity(),
                    "uid":resource.uid,
                    "review":review,
                    "hard":hard
                }),
            )? {
                return Ok(());
            }
            Request::UpdateQuota {
                target: target.clone(),
                resource,
                hard,
            }
        }
        Command::Action {
            action,
            name,
            confirmation,
        } => {
            let (kind, action) = match action {
                KubernetesAction::Cordon => (Kind::Nodes, backend::Action::Cordon),
                KubernetesAction::Uncordon => (Kind::Nodes, backend::Action::Uncordon),
                KubernetesAction::Drain => (Kind::Nodes, backend::Action::Drain),
                KubernetesAction::Restart => (Kind::Deployments, backend::Action::Restart),
            };
            let resource = select_resource(
                execute,
                Request::Fetch {
                    target: target.clone(),
                    kind,
                },
                &name,
            )?;
            let args = backend::action_args(&target, kind, &resource, action)?;
            if !preview(
                options,
                &confirmation,
                &resource.identity(),
                serde_json::json!({"explanation": action.explanation(), "args": args}),
            )? {
                return Ok(());
            }
            Request::Mutate {
                target: target.clone(),
                kind,
                resource,
                action,
            }
        }
        Command::Utility {
            name,
            preset,
            confirmation,
        } => {
            let manifest = crate::utility::manifest(&target, &name, preset)?;
            let identity = format!("{}/{}", target.namespace.as_deref().unwrap_or(""), name);
            if !preview(
                options,
                &confirmation,
                &identity,
                serde_json::json!({
                    "context":target.context,
                    "description":preset.description(),
                    "manifest":manifest
                }),
            )? {
                return Ok(());
            }
            Request::UtilityPod {
                target: target.clone(),
                name,
                preset,
            }
        }
        Command::Session(command) => return run_session(command, target, options, execute),
        _ => bail!("Command is not part of the extended dispatcher"),
    };
    emit(execute(request)?, Some(&target), options)
}

#[allow(clippy::too_many_arguments)]
fn run_change(
    kind: SelectionKind,
    name: String,
    change: crate::operations::Change,
    confirmation: Confirmation,
    target: Target,
    options: &Options,
    execute: &impl Fn(Request) -> Result<backend::Reply>,
) -> Result<()> {
    let resource = select_resource(execute, kind.request(target.clone()), &name)?;
    let review = crate::operations::review(&target, &resource, &change)?;
    if !preview(options, &confirmation, &resource.identity(), review)? {
        return Ok(());
    }
    emit(
        execute(Request::Change {
            target: target.clone(),
            resource,
            change,
        })?,
        Some(&target),
        options,
    )
}

fn run_repo(repo: Option<PathBuf>, command: RepoCommand, options: &Options) -> Result<()> {
    let mut browser = crate::repos::Browser::new(options.repos_dir.clone());
    if let Some(repo) = repo {
        ensure!(
            repo.components().all(|part| matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )),
            "--repo must be relative to --repos-dir, without parent traversal"
        );
        browser.repo = Some(browser.root.join(repo));
    }
    // The demo dispatcher intentionally never invokes local Git, editors or filesystem writes.
    if options.demo {
        return print_value(
            &serde_json::json!({
                "type": "preview", "demo": true, "executed": false,
                "root": browser.root, "repo": browser.repo,
                "warning": "All local repository operations are disabled in offline demo mode"
            }),
            options.output,
            None,
        );
    }
    if browser.repo.is_some() {
        browser.repo_root()?;
    }
    let op = match command {
        RepoCommand::Browse { directory } => {
            ensure!(
                browser.repo.is_some() || directory == std::path::Path::new("."),
                "Choose --repo before browsing a subdirectory"
            );
            browser.directory = directory;
            crate::repos::Op::Browse
        }
        RepoCommand::Read { path } => crate::repos::Op::Read(path),
        RepoCommand::Diff => crate::repos::Op::Diff,
        RepoCommand::Edit { path, confirmation } => {
            let resolved = browser.read(&path)?.0;
            let identity = resolved.to_str().context("File path is not UTF-8")?;
            if !preview(
                options,
                &confirmation,
                identity,
                serde_json::json!({"operation":"Open native editor", "file":resolved}),
            )? {
                return Ok(());
            }
            let reply = make_backend(options).execute(Request::Repos {
                browser: Box::new(browser),
                op: Box::new(crate::repos::Op::Edit(path)),
            })?;
            let Response::RepoEditor(path) = reply.response else {
                bail!("No editor path returned")
            };
            return native_editor(&path);
        }
        command => {
            let (action, values, confirmation) = match command {
                RepoCommand::NewFile { path, confirmation } => (
                    crate::repos::Action::NewFile,
                    vec![path.to_str().context("File path is not UTF-8")?.into()],
                    confirmation,
                ),
                RepoCommand::Stage { path, confirmation } => (
                    crate::repos::Action::Stage,
                    vec![path.to_str().context("File path is not UTF-8")?.into()],
                    confirmation,
                ),
                RepoCommand::Branch { name, confirmation } => {
                    (crate::repos::Action::Branch, vec![name], confirmation)
                }
                RepoCommand::Commit {
                    message,
                    confirmation,
                } => (crate::repos::Action::Commit, vec![message], confirmation),
                RepoCommand::Push {
                    remote,
                    confirmation,
                } => (crate::repos::Action::Push, vec![remote], confirmation),
                RepoCommand::PullRequest {
                    base,
                    title,
                    body,
                    draft,
                    confirmation,
                } => (
                    crate::repos::Action::PullRequest,
                    vec![base, title, body, if draft { "yes" } else { "no" }.into()],
                    confirmation,
                ),
                _ => unreachable!("Read-only repository operations handled above"),
            };
            let root = browser.repo_root()?;
            let identity = root.to_str().context("Repository path is not UTF-8")?;
            let stage_path =
                matches!(action, crate::repos::Action::Stage).then(|| PathBuf::from(&values[0]));
            let mut form = crate::repos::Form::new(browser.clone(), action, stage_path.as_deref())?;
            for ((_, field), value) in form.fields.iter_mut().zip(&values) {
                *field = value.clone();
            }
            form.fields
                .last_mut()
                .context("Missing repository confirmation field")?
                .1 = "RUN".into();
            form.validate()?;
            if !preview(
                options,
                &confirmation,
                identity,
                serde_json::json!({"operation": action.label(), "repo": root, "fields": values}),
            )? {
                return Ok(());
            }
            crate::repos::Op::Apply(form)
        }
    };
    emit(
        make_backend(options).execute(Request::Repos {
            browser: Box::new(browser),
            op: Box::new(op),
        })?,
        None,
        options,
    )
}

fn native_editor(path: &std::path::Path) -> Result<()> {
    require_terminal()?;
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
    let words = shlex::split(&editor).context("EDITOR contains invalid quoting")?;
    let (program, args) = words.split_first().context("EDITOR is empty")?;
    let status = std::process::Command::new(program)
        .args(args)
        .arg(path)
        .status()
        .context("Cannot start native editor")?;
    ensure!(status.success(), "Editor exited unsuccessfully: {status}");
    Ok(())
}

fn bookmark_entries(
    current_context: bool,
    network: bool,
    options: &Options,
) -> Result<Vec<crate::links::Entry>> {
    let context = if current_context || network {
        target_for(options)?.context
    } else {
        String::new()
    };
    let mut entries = options.links.for_context(&context)?;
    if network {
        let target = target_for(options)?;
        let reply = if options.demo {
            backend::demo(Request::Network { target })?
        } else {
            make_backend(options).execute(Request::Network { target })?
        };
        for warning in reply.warnings {
            eprintln!("Warning: {}", crate::model::clean(&warning));
        }
        let Response::Network(inventory) = reply.response else {
            bail!("No network inventory returned")
        };
        if inventory.partial {
            eprintln!(
                "Warning: Network discovery was partial; discovered bookmarks may be incomplete"
            );
        }
        let (links, skipped) = crate::links::from_httpproxies(&inventory.rows);
        if skipped > 0 {
            eprintln!("Warning: {skipped} invalid HTTPProxy links omitted");
        }
        entries.extend(links);
    }
    Ok(entries)
}

fn run_bookmarks(command: BookmarkCommand, options: &Options) -> Result<()> {
    let (current_context, network, selected) = match command {
        BookmarkCommand::List {
            current_context,
            network,
        } => (current_context, network, None),
        BookmarkCommand::Open {
            name,
            current_context,
            network,
            confirmation,
        } => (current_context, network, Some((name, confirmation))),
    };
    let entries = bookmark_entries(current_context, network, options)?;
    if let Some((name, confirmation)) = selected {
        let mut matches = entries.iter().filter(|entry| entry.name == name);
        let entry = matches.next().context("Bookmark not found")?;
        ensure!(matches.next().is_none(), "Bookmark name is ambiguous");
        if !preview(
            options,
            &confirmation,
            &entry.url,
            serde_json::json!({"operation":"Open URL", "name":entry.name, "url":entry.url}),
        )? {
            return Ok(());
        }
        let worker = crate::links::BrowserWorker::start();
        worker.open(entry.clone())?;
        worker
            .results
            .recv_timeout(std::time::Duration::from_secs(12))
            .context("Browser worker did not return a result")?
            .result?;
        return print_value(
            &serde_json::json!({"type":"opened", "url":entry.url}),
            options.output,
            None,
        );
    }
    print_value(
        &serde_json::json!({
            "type":"bookmarks",
            "entries":entries.iter().map(|entry| serde_json::json!({
                "name":entry.name,"url":entry.url,"scope":entry.scope
            })).collect::<Vec<_>>()
        }),
        options.output,
        None,
    )
}

fn run_session(
    command: SessionCommand,
    target: Target,
    options: &Options,
    execute: &impl Fn(Request) -> Result<backend::Reply>,
) -> Result<()> {
    let (plan, confirmation) = match command {
        SessionCommand::Local { confirmation } => {
            if !preview(
                options,
                &confirmation,
                &target.context,
                serde_json::json!({
                    "operation":"Local interactive shell", "context":target.context,
                    "namespace":target.namespace,
                    "warning":"Arbitrary local commands run with your user permissions"
                }),
            )? {
                return Ok(());
            }
            require_terminal()?;
            let reply = execute(Request::LocalShell {
                target: target.clone(),
            })?;
            let Response::LocalShell(context) = reply.response else {
                bail!("No context metadata returned")
            };
            let (cols, rows) = crossterm::terminal::size()?;
            let session = crate::ssh_terminal::Session::local(
                target,
                context,
                options.kubeconfig.as_deref(),
                cols,
                rows,
            )?;
            return native_terminal(session);
        }
        SessionCommand::Ssh {
            name,
            manual,
            command,
            confirmation,
        } => {
            ensure!(
                !manual || command.is_none(),
                "--command requires a Kubernetes node, not --manual"
            );
            if let Some(command) = &command {
                crate::ssh::Plan::validate_command(command)?;
            }
            if options.demo {
                preview(
                    options,
                    &confirmation,
                    &name,
                    serde_json::json!({"operation":"SSH", "target":name, "context":target.context, "command":command}),
                )?;
                return Ok(());
            }
            let route = options.ssh.route(&target.context)?;
            let (resource, plan) = if manual {
                (
                    None,
                    crate::ssh::Plan::manual(target.context.clone(), &name, route.clone())?,
                )
            } else {
                let resource =
                    select_resource(execute, SelectionKind::Nodes.request(target.clone()), &name)?;
                let plan = if let Some(command) = &command {
                    crate::ssh::Plan::remote(
                        target.context.clone(),
                        &resource,
                        route.clone(),
                        command.clone(),
                    )?
                } else {
                    crate::ssh::Plan::new(target.context.clone(), &resource, route.clone())?
                };
                (Some(resource), plan)
            };
            let identity = resource
                .as_ref()
                .map_or_else(|| name.clone(), crate::model::Resource::identity);
            if !preview(
                options,
                &confirmation,
                &identity,
                serde_json::json!({
                    "operation":"SSH", "command":plan.preview(),
                    "warning":"Remote shell; commands run with configured SSH credentials",
                    "forward_agent":plan.forward_agent,
                    "host_key_checking_disabled":plan.host_key_checking_disabled
                }),
            )? {
                return Ok(());
            }
            require_terminal()?;
            let plan = if let Some(resource) = resource {
                let reply = execute(Request::SshNode {
                    target: target.clone(),
                    resource,
                })?;
                let Response::SshNode(resource) = reply.response else {
                    bail!("No verified SSH node returned")
                };
                let verified = if let Some(command) = command {
                    crate::ssh::Plan::remote(target.context, &resource, route, command)?
                } else {
                    crate::ssh::Plan::new(target.context, &resource, route)?
                };
                ensure!(
                    verified.preview() == plan.preview(),
                    "SSH destination changed after review; refresh and confirm again"
                );
                verified
            } else {
                plan
            };
            let (cols, rows) = crossterm::terminal::size()?;
            return native_terminal(crate::ssh_terminal::Session::start(plan, cols, rows)?);
        }
        SessionCommand::Exec {
            name,
            container,
            shell,
            confirmation,
        } => {
            let resource =
                select_resource(execute, SelectionKind::Pods.request(target.clone()), &name)?;
            (
                crate::sessions::Plan {
                    target: Target {
                        context: target.context.clone(),
                        namespace: resource.namespace,
                    },
                    resource_type: "pod".into(),
                    name: resource.name,
                    uid: Some(resource.uid),
                    operation: crate::sessions::Operation::Exec { container, shell },
                },
                confirmation,
            )
        }
        SessionCommand::Forward {
            resource,
            local,
            remote,
            confirmation,
        } => {
            let (resource_type, name) = resource
                .split_once('/')
                .context("Use pod/NAME or service/NAME")?;
            let kind = match resource_type {
                "pod" => SelectionKind::Pods,
                "service" => SelectionKind::Services,
                _ => bail!("Use pod/NAME or service/NAME"),
            };
            let resource = select_resource(execute, kind.request(target.clone()), name)?;
            (
                crate::sessions::Plan {
                    target: Target {
                        context: target.context.clone(),
                        namespace: resource.namespace,
                    },
                    resource_type: resource_type.into(),
                    name: resource.name,
                    uid: Some(resource.uid),
                    operation: crate::sessions::Operation::Forward { local, remote },
                },
                confirmation,
            )
        }
        SessionCommand::Utility {
            name,
            preset,
            confirmation,
        } => (
            crate::sessions::Plan {
                target: target.clone(),
                resource_type: "pod".into(),
                name,
                uid: None,
                operation: crate::sessions::Operation::Utility {
                    image: preset.image().into(),
                },
            },
            confirmation,
        ),
    };
    let args = plan.args()?;
    let identity = format!(
        "{}/{}",
        plan.target.namespace.as_deref().unwrap_or(""),
        plan.name
    );
    if !preview(
        options,
        &confirmation,
        &identity,
        serde_json::json!({
            "operation":plan.label(),"title":plan.title(),"kubectl_args":args,
            "warning":"Real interactive session; Ctrl+] terminates the child. Utility interruption may leave a pod; inspect and delete it explicitly."
        }),
    )? {
        return Ok(());
    }
    require_terminal()?;
    let reply = execute(Request::PrepareSession {
        plan: Box::new(plan),
    })?;
    let Response::Session(plan) = reply.response else {
        bail!("No verified session plan returned")
    };
    let (cols, rows) = crossterm::terminal::size()?;
    native_terminal(crate::ssh_terminal::Session::kubernetes(
        *plan,
        options.kubeconfig.as_deref(),
        cols,
        rows,
    )?)
}

fn require_terminal() -> Result<()> {
    use std::io::IsTerminal;
    ensure!(
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
        "Real sessions/editors require an interactive terminal; omit confirmation for a preview"
    );
    Ok(())
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::cursor::Show,
            crossterm::terminal::LeaveAlternateScreen
        );
    }
}

fn native_terminal(mut session: crate::ssh_terminal::Session) -> Result<()> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use std::{io::Write, time::Duration};
    eprintln!("Interactive terminal. Ctrl+] stops this session; exit requests normal cleanup.");
    crossterm::terminal::enable_raw_mode()?;
    let _guard = TerminalGuard;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    let result = (|| -> Result<()> {
        let mut previous = None;
        let mut exited_at = None;
        let mut stdout = std::io::stdout();
        loop {
            let complete = session.poll()?;
            let screen = session.parser.screen();
            let bytes = previous
                .as_ref()
                .map_or_else(|| screen.state_formatted(), |old| screen.state_diff(old));
            stdout.write_all(&bytes)?;
            stdout.flush()?;
            previous = Some(screen.clone());
            if let Some(error) = &session.error {
                bail!("Terminal session failed: {error}");
            }
            if complete {
                return Ok(());
            }
            if let Some(code) = session.exit_code {
                let exited = exited_at.get_or_insert_with(std::time::Instant::now);
                // Drain final PTY output briefly, but do not wait forever for orphaned descendants.
                if exited.elapsed() >= Duration::from_millis(250) {
                    ensure!(code == 0, "Terminal process exited with status {code}");
                    return Ok(());
                }
            }
            if crossterm::event::poll(Duration::from_millis(20))? {
                match crossterm::event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        if key.code == KeyCode::Char(']')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            return Ok(());
                        }
                        session.key(key)?;
                    }
                    Event::Resize(cols, rows) => {
                        session.resize(cols, rows)?;
                        previous = None;
                    }
                    Event::Paste(text) if !text.is_empty() => {
                        session.write_input(paste_input(
                            text,
                            session.parser.screen().bracketed_paste(),
                        )?)?;
                    }
                    _ => {}
                }
            }
        }
    })();
    let shutdown = session.shutdown();
    result.and(shutdown)
}

fn paste_input(text: String, bracketed: bool) -> Result<Vec<u8>> {
    let mut bytes = text.into_bytes();
    ensure!(
        !bytes.is_empty() && bytes.len() <= 16 * 1024 - 12,
        "Paste exceeds the bounded 16 KiB terminal input limit"
    );
    if bracketed {
        let mut wrapped = b"\x1b[200~".to_vec();
        wrapped.append(&mut bytes);
        wrapped.extend_from_slice(b"\x1b[201~");
        bytes = wrapped;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};
    use std::cell::RefCell;

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: Command,
    }

    fn log_args(arguments: &[&str]) -> LogArgs {
        let mut all = vec!["test", "logs"];
        all.extend_from_slice(arguments);
        match TestCli::try_parse_from(all).unwrap().command {
            Command::Logs(args) => args,
            _ => unreachable!(),
        }
    }

    fn log_pod() -> crate::model::Resource {
        crate::model::Resource {
            name: "api-7d9f".into(),
            namespace: Some("payments".into()),
            uid: "u1".into(),
            status: "Running".into(),
            summary: String::new(),
            raw: serde_json::json!({"kind":"Pod","metadata":{"name":"api-7d9f","namespace":"payments"},
                "spec":{"containers":[{"name":"api"},{"name":"proxy"}]}}),
        }
    }

    fn finished_logs(
        lines: &[&str],
        max_lines: usize,
        status: crate::logstream::Status,
    ) -> crate::logstream::Stream {
        let mut buffer = crate::logstream::Buffer::with_limits(max_lines, 1 << 20);
        for line in lines {
            buffer.push(line, false);
        }
        let target = Target {
            context: "staging".into(),
            namespace: None,
        };
        let spec = crate::logstream::Spec::for_pod(&target, &log_pod(), None, 10).unwrap();
        crate::logstream::Stream::finished(spec, buffer, status)
    }

    fn print(
        stream: &crate::logstream::Stream,
        filter: &str,
        output: Output,
        interrupted: bool,
    ) -> (Printed, String, String) {
        let query = crate::logstream::Query {
            filter: filter.into(),
            search: String::new(),
        };
        let (mut out, mut errors) = (Vec::new(), Vec::new());
        let printed = print_stream(
            stream,
            &query,
            output,
            &AtomicBool::new(interrupted),
            &mut out,
            &mut errors,
        )
        .unwrap();
        (
            printed,
            String::from_utf8(out).unwrap(),
            String::from_utf8(errors).unwrap(),
        )
    }

    const LOG_LINES: [&str; 4] = [
        "[pod/api-7d9f/api] 2026-12-14T10:00:00Z GET /health 200",
        "[pod/api-7d9f/api] 2026-12-14T10:00:01Z ERROR payment declined",
        "[pod/api-7d9f/proxy] 2026-12-14T10:00:02Z upstream error, retrying",
        "[pod/api-7d9f/api] 2026-12-14T10:00:03Z GET /orders 200",
    ];

    #[test]
    fn log_options_switch_from_the_snapshot_to_the_stream() {
        assert!(!log_args(&["gateway"]).streams());
        for extra in [
            &["-f"][..],
            &["--container", "api"],
            &["--tail", "5"],
            &["--grep", "error"],
        ] {
            let mut arguments = vec!["gateway"];
            arguments.extend_from_slice(extra);
            assert!(log_args(&arguments).streams(), "{extra:?}");
        }
        assert!(TestCli::try_parse_from(["test", "logs", "gateway", "--tail", "5001"]).is_err());
    }

    #[test]
    fn printed_logs_are_filtered_prefixed_and_one_json_object_per_line() {
        let stream = finished_logs(&LOG_LINES, 100, crate::logstream::Status::Ended);
        let (printed, out, errors) = print(&stream, "error !payment", Output::Table, false);
        assert_eq!(printed, Printed::Done);
        assert_eq!(
            out,
            "[proxy] 2026-12-14T10:00:02Z upstream error, retrying\n"
        );
        assert!(errors.is_empty());

        let (_, out, _) = print(&stream, "", Output::Json, false);
        let lines = out
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1]["seq"], 2);
        assert_eq!(lines[2]["container"], "proxy");
        assert_eq!(lines[3]["text"], "2026-12-14T10:00:03Z GET /orders 200");
    }

    #[test]
    fn printed_logs_warn_about_dropped_lines_and_report_failure_or_interrupt() {
        let stream = finished_logs(
            &LOG_LINES,
            2,
            crate::logstream::Status::Failed("pods \"api-7d9f\" not found".into()),
        );
        let (printed, out, errors) = print(&stream, "", Output::Table, false);
        assert_eq!(
            printed,
            Printed::Failed("pods \"api-7d9f\" not found".into())
        );
        assert_eq!(out.lines().count(), 2);
        assert_eq!(
            errors,
            "kube-commander: 2 lines were dropped before they could be printed\n"
        );

        let live = finished_logs(&LOG_LINES, 100, crate::logstream::Status::Live);
        let (printed, out, _) = print(&live, "", Output::Table, true);
        assert_eq!(printed, Printed::Closed);
        assert_eq!(out.lines().count(), 4);
    }

    fn options() -> Options {
        Options {
            kubeconfig: None,
            context: None,
            namespace: None,
            demo: false,
            output: Output::Json,
            views: crate::views::Config::default(),
            costs: crate::cost::Config::default(),
            prometheus: crate::prometheus::Config::default(),
            allow_sensitive: false,
            repos_dir: PathBuf::from("target"),
            ssh: crate::ssh::Config::default(),
            links: crate::links::Config::default(),
        }
    }

    fn target() -> Target {
        Target {
            context: "fixture-context".into(),
            namespace: Some("payments".into()),
        }
    }

    fn cronjob() -> crate::model::Resource {
        crate::model::Resource {
            name: "daily".into(),
            namespace: Some("payments".into()),
            uid: "cron-uid".into(),
            status: "Suspended".into(),
            summary: String::new(),
            raw: serde_json::json!({
                "apiVersion":"batch/v1", "kind":"CronJob",
                "metadata":{"name":"daily","namespace":"payments","uid":"cron-uid","resourceVersion":"7"},
                "spec":{"suspend":true}
            }),
        }
    }

    #[test]
    fn complete_command_surface_parses_and_documents_confirmation() {
        TestCli::command().debug_assert();
        for args in [
            vec!["kc", "contexts"],
            vec!["kc", "metrics"],
            vec!["kc", "metrics", "--range", "6h"],
            vec!["kc", "network"],
            vec!["kc", "explorer", "discover"],
            vec![
                "kc", "explorer", "get", "cronjobs", "--kind", "CronJob", "--group", "batch",
            ],
            vec!["kc", "relations", "jobs", "payments/daily"],
            vec!["kc", "permissions"],
            vec!["kc", "job-logs", "daily"],
            vec!["kc", "scale", "web", "0"],
            vec!["kc", "resume", "daily", "--confirm", "payments/daily"],
            vec!["kc", "trigger", "daily", "manual-job"],
            vec!["kc", "delete", "namespaces", "payments"],
            vec!["kc", "quota", "budget", "--hard", "requests.cpu=1"],
            vec!["kc", "action", "drain", "worker"],
            vec!["kc", "utility", "tools", "--preset", "netshoot"],
            vec!["kc", "repo", "--repo", "app", "diff"],
            vec!["kc", "repo", "--repo", "app", "stage", "Cargo.toml"],
            vec!["kc", "bookmarks", "list", "--current-context"],
            vec!["kc", "session", "local"],
            vec!["kc", "session", "ssh", "192.0.2.50", "--manual"],
            vec!["kc", "session", "ssh", "worker", "--command", "uptime"],
            vec!["kc", "session", "exec", "web", "--container", "app"],
            vec![
                "kc",
                "session",
                "forward",
                "service/web",
                "--local",
                "8080",
                "--remote",
                "80",
            ],
            vec!["kc", "session", "utility", "tools"],
        ] {
            assert!(TestCli::try_parse_from(&args).is_ok(), "{args:?}");
        }
        let help = TestCli::command().render_long_help().to_string();
        for command in [
            "network",
            "explorer",
            "repo",
            "bookmarks",
            "session",
            "delete",
            "quota",
        ] {
            assert!(help.contains(command));
        }
        assert!(TestCli::try_parse_from(["kc", "session", "exec", "pod"]).is_err());
        assert!(TestCli::try_parse_from(["kc", "quota", "budget"]).is_err());
        assert!(
            TestCli::try_parse_from([
                "kc", "session", "forward", "pod/web", "--local", "65536", "--remote", "80"
            ])
            .is_err()
        );
    }

    #[test]
    fn sensitive_gate_requires_both_exact_confirmation_and_opt_in_and_never_runs_demo() {
        let exact = Confirmation {
            confirm: Some("payments/web".into()),
        };
        let omitted = Confirmation::default();
        assert!(!authorized(&omitted, "payments/web", true, false).unwrap());
        assert!(!authorized(&exact, "payments/web", false, false).unwrap());
        assert!(!authorized(&exact, "payments/web", true, true).unwrap());
        assert!(authorized(&exact, "payments/web", true, false).unwrap());
        for wrong in ["web", " payments/web", "payments/web ", "payments/other"] {
            assert!(
                authorized(
                    &Confirmation {
                        confirm: Some(wrong.into())
                    },
                    "payments/web",
                    true,
                    false
                )
                .is_err()
            );
        }
    }

    #[test]
    fn resume_is_not_suspend_and_preview_never_dispatches_a_change() {
        for (allow_sensitive, confirm, demo, expected) in [
            (false, None, false, false),
            (true, None, false, false),
            (false, Some("payments/daily"), false, false),
            (true, Some("payments/daily"), true, false),
            (true, Some("payments/daily"), false, true),
        ] {
            let writes = RefCell::new(Vec::new());
            let execute = |request| {
                let response = match request {
                    Request::Custom { resource_type, .. } => {
                        assert_eq!(resource_type.plural, "cronjobs");
                        Response::Rows(vec![cronjob()])
                    }
                    Request::Change { change, .. } => {
                        match change {
                            crate::operations::Change::Suspend { suspend } => {
                                writes.borrow_mut().push(suspend);
                            }
                            _ => panic!("Unexpected change"),
                        }
                        Response::Mutated("accepted".into())
                    }
                    _ => panic!("Unexpected request"),
                };
                Ok(backend::Reply {
                    response,
                    warnings: vec![],
                })
            };
            let mut options = options();
            options.allow_sensitive = allow_sensitive;
            options.demo = demo;
            run_extended(
                Command::Resume {
                    name: "daily".into(),
                    confirmation: Confirmation {
                        confirm: confirm.map(str::to_owned),
                    },
                },
                target(),
                &options,
                &execute,
            )
            .unwrap();
            assert_eq!(
                *writes.borrow(),
                if expected { vec![false] } else { vec![] }
            );
        }
    }

    #[test]
    fn selection_rejects_ambiguity_and_quota_rejects_duplicate_or_invalid_entries() {
        let first = cronjob();
        let mut second = first.clone();
        second.namespace = Some("other".into());
        assert!(unique_resource(vec![first.clone(), second.clone()], "daily").is_err());
        assert_eq!(
            unique_resource(vec![first, second], "payments/daily")
                .unwrap()
                .uid,
            "cron-uid"
        );
        assert!(quota_entries(vec!["requests.cpu=1".into(), "requests.cpu=2".into()]).is_err());
        assert!(quota_entries(vec!["requests.cpu=-1".into()]).is_err());
        assert!(quota_entries(vec!["requests.cpu".into()]).is_err());
        assert_eq!(
            quota_entries(vec![
                "requests.cpu=100m".into(),
                "requests.memory=1Gi".into()
            ])
            .unwrap()
            .len(),
            2
        );
    }

    #[test]
    fn bookmarks_are_local_unless_current_context_or_network_is_requested() {
        let mut options = options();
        options.links = serde_json::from_value(serde_json::json!({
            "personal":[{"name":"Docs","url":"https://example.org/docs"}],
            "contexts":{"fixture-context":[{"name":"Cluster","url":"https://example.org/cluster"}]}
        }))
        .unwrap();
        assert_eq!(bookmark_entries(false, false, &options).unwrap().len(), 1);
        assert!(bookmark_entries(true, false, &options).is_err());
        options.context = Some("fixture-context".into());
        assert_eq!(bookmark_entries(true, false, &options).unwrap().len(), 2);
    }

    #[test]
    fn repository_reads_need_no_context_and_are_confined_to_the_configured_root() {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let fixture = Fixture(PathBuf::from(format!(
            "target/commands-fixture-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        )));
        std::fs::create_dir_all(fixture.0.join("app/.git")).unwrap();
        std::fs::write(fixture.0.join("app/readme.txt"), "fixture contents").unwrap();
        let mut options = options();
        options.repos_dir = fixture.0.clone();
        run(
            Command::Repo {
                repo: Some("app".into()),
                command: RepoCommand::Read {
                    path: "readme.txt".into(),
                },
            },
            options,
        )
        .unwrap();
        let mut options = self::options();
        options.repos_dir = fixture.0.clone();
        assert!(run_repo(Some("../outside".into()), RepoCommand::Diff, &options).is_err());
        assert!(
            run_repo(
                Some("app".into()),
                RepoCommand::Read {
                    path: "../readme.txt".into()
                },
                &options
            )
            .is_err()
        );
    }

    #[test]
    fn demo_repository_and_shell_commands_do_not_touch_real_files_or_spawn_sessions() {
        let mut options = options();
        options.demo = true;
        options.allow_sensitive = true;
        options.repos_dir = PathBuf::from("target/does-not-exist-fixture");
        run_repo(
            Some("missing".into()),
            RepoCommand::Commit {
                message: "never executed".into(),
                confirmation: Confirmation {
                    confirm: Some("anything".into()),
                },
            },
            &options,
        )
        .unwrap();
        let execute = |_| -> Result<backend::Reply> { panic!("No session preflight permitted") };
        run_session(
            SessionCommand::Local {
                confirmation: Confirmation {
                    confirm: Some("fixture-context".into()),
                },
            },
            target(),
            &options,
            &execute,
        )
        .unwrap();
    }

    #[test]
    fn nonlocal_commands_require_explicit_context_without_control_characters() {
        assert!(run(Command::Network, options()).is_err());
        let mut options = options();
        for invalid in ["", "   ", "context\ninjection"] {
            options.context = Some(invalid.into());
            assert!(target_for(&options).is_err());
        }
    }

    #[test]
    fn terminal_paste_preserves_requested_bracketing_and_bounds_input() {
        assert_eq!(paste_input("one\ntwo".into(), false).unwrap(), b"one\ntwo");
        assert_eq!(
            paste_input("one\ntwo".into(), true).unwrap(),
            b"\x1b[200~one\ntwo\x1b[201~"
        );
        assert!(paste_input("x".repeat(16 * 1024), true).is_err());
        assert!(paste_input(String::new(), false).is_err());
    }

    #[test]
    fn metrics_ranges_parse_and_reach_demo_history_with_default_preserved() {
        for (args, expected) in [
            (vec!["kc", "metrics"], "1h"),
            (vec!["kc", "metrics", "--range", "1h"], "1h"),
            (vec!["kc", "metrics", "--range", "6h"], "6h"),
            (vec!["kc", "metrics", "--range", "24h"], "24h"),
        ] {
            let cli = TestCli::try_parse_from(args).unwrap();
            let Command::Metrics { range } = &cli.command else {
                panic!("Expected metrics command")
            };
            let reply = backend::demo(Request::Metrics {
                target: target(),
                range: range.history(),
            })
            .unwrap();
            let Response::Metrics(snapshot) = reply.response else {
                panic!("Expected metrics snapshot")
            };
            assert_eq!(snapshot.history.range.label(), expected);
            let mut options = options();
            options.demo = true;
            run(cli.command, options).unwrap();
        }
        for invalid in ["2h", "hour", "0", ""] {
            assert!(TestCli::try_parse_from(["kc", "metrics", "--range", invalid]).is_err());
        }
    }

    #[test]
    fn demo_contexts_are_metadata_only_and_do_not_require_a_selected_context() {
        let mut options = options();
        options.demo = true;
        let cli = TestCli::try_parse_from(["kc", "contexts"]).unwrap();
        run(
            cli.command,
            Options {
                demo: true,
                ..self::options()
            },
        )
        .unwrap();
        let Response::Bootstrap { contexts, current } = contexts_reply(&options).unwrap().response
        else {
            panic!("Expected context metadata")
        };
        assert_eq!(contexts, ["demo-europe", "demo-americas"]);
        assert!(current.is_empty());
        options.context = Some("demo-americas".into());
        let Response::Bootstrap { current, .. } = contexts_reply(&options).unwrap().response else {
            panic!("Expected selected context metadata")
        };
        assert_eq!(current, "demo-americas");
        options.context = Some("unknown-fixture-context".into());
        assert!(contexts_reply(&options).is_err());
    }
}
