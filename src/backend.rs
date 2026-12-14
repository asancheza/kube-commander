use std::{
    cell::RefCell,
    ffi::OsString,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

use crate::model::{Kind, Resource, clean, demo_resources, resources};
use crate::{
    metrics::{self, Availability, HistoryRange, MetricsSnapshot, Overview},
    prometheus,
};

const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Debug)]
struct OutputTooLarge;

impl std::fmt::Display for OutputTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "kubectl response exceeds the 4 MiB per-response limit"
        )
    }
}
impl std::error::Error for OutputTooLarge {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Cordon,
    Uncordon,
    Drain,
    Restart,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cordon => "Cordon",
            Self::Uncordon => "Uncordon",
            Self::Drain => "Drain",
            Self::Restart => "Rollout restart",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Cordon => "Prevents new pods from being scheduled on this node.",
            Self::Uncordon => "Allows new pods to be scheduled on this node.",
            Self::Drain => {
                "Cordons and evicts pods. Respects PDBs. Ignores DaemonSets.\nNo --force or --delete-emptydir-data. Timeout: 120s.\nA failure may leave the node cordoned and some pods evicted."
            }
            Self::Restart => {
                "Requests a rolling restart of this deployment.\nSuccess means accepted, not that the rollout has completed."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Target {
    pub context: String,
    pub namespace: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    #[serde(skip)]
    LocalShell {
        target: Target,
    },
    #[serde(skip)]
    SshNode {
        target: Target,
        resource: Resource,
    },
    Bootstrap {
        preferred: Option<String>,
    },
    Fetch {
        target: Target,
        kind: Kind,
    },
    Overview {
        target: Target,
    },
    Metrics {
        target: Target,
        #[serde(default)]
        range: HistoryRange,
    },
    Namespaces {
        target: Target,
    },
    Logs {
        target: Target,
        resource: Resource,
    },
    Mutate {
        target: Target,
        kind: Kind,
        resource: Resource,
        action: Action,
    },
    UpdateQuota {
        target: Target,
        resource: Resource,
        hard: crate::quota::Limits,
    },
}

pub enum Response {
    Argo(Box<crate::argo::Inventory>),
    LocalShell(Value),
    SshNode(Box<Resource>),
    Bootstrap {
        contexts: Vec<String>,
        current: String,
    },
    Rows(Vec<Resource>),
    Overview(Box<Overview>),
    Metrics(Box<MetricsSnapshot>),
    Namespaces(Vec<String>),
    Text(String),
    Mutated(String),
}

pub struct Reply {
    pub response: Response,
    pub warnings: Vec<String>,
}

pub struct Worker {
    sender: Option<mpsc::Sender<Request>>,
    pub receiver: mpsc::Receiver<Result<Reply>>,
    pub progress: tokio::sync::watch::Receiver<String>,
    pub overview_updates: tokio::sync::watch::Receiver<Option<Box<Overview>>>,
    pub resource_pages: mpsc::Receiver<ResourcePage>,
    overview_sender: tokio::sync::watch::Sender<Option<Box<Overview>>>,
    request_cancelled: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

pub struct ResourcePage {
    pub target: Target,
    pub kind: Kind,
    pub rows: Vec<Resource>,
    pub first: bool,
    pub argo_source: Option<(String, usize)>,
}

impl Worker {
    pub fn start(kubeconfig: Option<PathBuf>, prometheus: prometheus::Config) -> Self {
        let (sender, jobs) = mpsc::channel();
        let (results, receiver) = mpsc::channel();
        let (progress_sender, progress) = tokio::sync::watch::channel(String::new());
        let (page_sender, resource_pages) = mpsc::channel();
        let (overview_sender, overview_updates) = tokio::sync::watch::channel(None);
        let backend_overview = overview_sender.clone();
        let request_cancelled = Arc::new(AtomicBool::new(false));
        let request_stop = request_cancelled.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let handle = thread::spawn(move || {
            let mut backend = Backend::new(kubeconfig, stop)
                .with_prometheus(prometheus)
                .with_progress(progress_sender, request_stop);
            backend.overview_updates = Some(backend_overview);
            backend.resource_pages = Some(page_sender);
            while let Ok(request) = jobs.recv() {
                if backend.cancelled.load(Ordering::Relaxed) {
                    break;
                }
                if results.send(backend.execute(request)).is_err() {
                    break;
                }
            }
        });
        Self {
            sender: Some(sender),
            receiver,
            progress,
            overview_updates,
            overview_sender,
            resource_pages,
            request_cancelled,
            cancelled,
            handle: Some(handle),
        }
    }

    pub fn send(&self, request: Request) -> Result<()> {
        while self.resource_pages.try_recv().is_ok() {}
        self.overview_sender.send_replace(None);
        self.request_cancelled.store(false, Ordering::Relaxed);
        self.sender
            .as_ref()
            .context("Worker stopped")?
            .send(request)
            .context("Kubernetes worker disconnected")
    }

    pub fn cancel_read(&self) {
        self.request_cancelled.store(true, Ordering::Relaxed);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.request_cancelled.store(true, Ordering::Relaxed);
        self.sender.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub struct Backend {
    executable: OsString,
    kubeconfig: Option<PathBuf>,
    cancelled: Arc<AtomicBool>,
    warnings: RefCell<Vec<String>>,
    prometheus: prometheus::Config,
    progress: Option<tokio::sync::watch::Sender<String>>,
    overview_updates: Option<tokio::sync::watch::Sender<Option<Box<Overview>>>>,
    resource_pages: Option<mpsc::Sender<ResourcePage>>,
    request_cancelled: Arc<AtomicBool>,
}

pub fn scoped_args(target: &Target, namespaced: bool) -> Vec<String> {
    let mut args = vec![
        format!("--context={}", target.context),
        "--request-timeout=15s".into(),
    ];
    if namespaced {
        match &target.namespace {
            Some(namespace) => args.push(format!("--namespace={namespace}")),
            None => args.push("--all-namespaces".into()),
        }
    }
    args
}

pub fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

pub fn prepared_commands(
    target: &Target,
    kind: Kind,
    resource: &Resource,
    kubeconfig: Option<&std::path::Path>,
) -> Result<Vec<(String, String)>> {
    ensure!(!target.context.is_empty(), "Choose a context first");
    ensure!(
        !resource.name.is_empty() && !resource.name.starts_with('-'),
        "Invalid resource name"
    );
    let mut scope = vec![format!("--context={}", target.context)];
    if kind.namespaced() {
        let namespace = resource
            .namespace
            .as_deref()
            .filter(|ns| !ns.is_empty())
            .context("Resource has no namespace")?;
        scope.push(format!("--namespace={namespace}"));
    }
    if let Some(path) = kubeconfig {
        scope.push(format!(
            "--kubeconfig={}",
            path.to_str().context("Kubeconfig path is not UTF-8")?
        ));
    }
    let resource_type = if kind == Kind::Argo {
        crate::argo::resource_name(resource)?
    } else {
        kind.resource()
    };
    let mut commands = vec![
        ("Describe", vec!["describe", resource_type, &resource.name]),
        (
            "Get YAML",
            vec!["get", resource_type, &resource.name, "-o", "yaml"],
        ),
        (
            "Watch",
            vec!["get", resource_type, &resource.name, "--watch"],
        ),
    ];
    if matches!(kind, Kind::Nodes | Kind::Pods) {
        commands.push(("Top", vec!["top", kind.resource(), &resource.name]));
    }
    if kind == Kind::Pods {
        commands.push((
            "Logs",
            vec![
                "logs",
                &resource.name,
                "--all-containers=true",
                "--tail=100",
            ],
        ));
    }
    Ok(commands
        .into_iter()
        .map(|(label, args)| {
            let words = args
                .into_iter()
                .map(str::to_owned)
                .chain(scope.iter().cloned())
                .map(|word| shell_quote(&word))
                .collect::<Vec<_>>()
                .join(" ");
            (label.into(), format!("kubectl {words}"))
        })
        .collect())
}

pub fn action_args(
    target: &Target,
    kind: Kind,
    resource: &Resource,
    action: Action,
) -> Result<Vec<String>> {
    ensure!(
        !target.context.is_empty(),
        "An explicit context is required"
    );
    ensure!(
        !resource.name.is_empty() && !resource.name.starts_with('-'),
        "Invalid resource name"
    );
    ensure!(
        matches!(
            (kind, action),
            (
                Kind::Nodes,
                Action::Cordon | Action::Uncordon | Action::Drain
            ) | (Kind::Deployments, Action::Restart)
        ),
        "Action is not valid for this resource type"
    );
    let mut exact = target.clone();
    exact.namespace = resource.namespace.clone();
    if kind.namespaced() {
        ensure!(
            exact.namespace.as_ref().is_some_and(|ns| !ns.is_empty()),
            "Resource has no namespace"
        );
    }
    let mut args = scoped_args(&exact, kind.namespaced());
    match action {
        Action::Cordon => args.extend(["cordon".into(), resource.name.clone()]),
        Action::Uncordon => args.extend(["uncordon".into(), resource.name.clone()]),
        Action::Drain => args.extend([
            "drain".into(),
            resource.name.clone(),
            "--ignore-daemonsets".into(),
            "--timeout=120s".into(),
        ]),
        Action::Restart => args.extend([
            "rollout".into(),
            "restart".into(),
            format!("deployment/{}", resource.name),
        ]),
    }
    Ok(args)
}

pub fn demo(request: Request) -> Result<Reply> {
    let response = match request {
        Request::Bootstrap { preferred } => {
            let contexts = vec!["demo-europe".to_owned(), "demo-americas".to_owned()];
            let current = preferred.unwrap_or_default();
            ensure!(
                current.is_empty() || contexts.contains(&current),
                "Unknown demo context"
            );
            Response::Bootstrap { contexts, current }
        }
        Request::Fetch {
            target,
            kind: Kind::Argo,
        } => {
            let rows = demo_resources(Kind::Argo, target.namespace.as_deref());
            let sources = crate::argo::TYPES
                .iter()
                .map(|(name, kind)| crate::argo::Source {
                    resource: (*name).into(),
                    state: crate::argo::State::Available {
                        count: rows.iter().filter(|row| row.raw["kind"] == *kind).count(),
                    },
                })
                .collect();
            Response::Argo(Box::new(crate::argo::Inventory { rows, sources }))
        }
        Request::Fetch { target, kind } => {
            Response::Rows(demo_resources(kind, target.namespace.as_deref()))
        }
        Request::Overview { target } => Response::Overview(Box::new(metrics::demo_overview(
            target.namespace.as_deref(),
        ))),
        Request::Metrics { target, range } => Response::Metrics(Box::new(MetricsSnapshot {
            live: metrics::demo_overview(target.namespace.as_deref()).live,
            history: metrics::demo_history(range),
        })),
        Request::Namespaces { .. } => Response::Namespaces(vec![
            "default".into(),
            "kube-system".into(),
            "payments".into(),
        ]),
        Request::Logs { resource, .. } => Response::Text(format!(
            "[DEMO / {}] 2026-12-14T10:00:00Z server listening on :8080\n[DEMO] GET /health 200\n[DEMO] GET /ready 200\n\nOffline sample. No cluster was contacted.",
            resource.name
        )),
        Request::Mutate { .. }
        | Request::SshNode { .. }
        | Request::UpdateQuota { .. }
        | Request::LocalShell { .. } => {
            bail!("Actions are disabled in demo mode. No cluster was contacted.")
        }
    };
    Ok(Reply {
        response,
        warnings: vec![],
    })
}

impl Backend {
    pub fn new(kubeconfig: Option<PathBuf>, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            executable: "kubectl".into(),
            kubeconfig,
            cancelled,
            warnings: RefCell::new(Vec::new()),
            prometheus: prometheus::Config::default(),
            progress: None,
            overview_updates: None,
            resource_pages: None,
            request_cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_prometheus(mut self, config: prometheus::Config) -> Self {
        self.prometheus = config;
        self
    }

    fn with_progress(
        mut self,
        progress: tokio::sync::watch::Sender<String>,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        self.progress = Some(progress);
        self.request_cancelled = cancelled;
        self
    }

    fn report(&self, message: impl Into<String>) {
        if let Some(progress) = &self.progress {
            progress.send_replace(message.into());
        }
    }

    fn report_overview(&self, overview: &Overview) -> Result<()> {
        ensure!(
            !self.request_cancelled.load(Ordering::Relaxed)
                && !self.cancelled.load(Ordering::Relaxed),
            "Request cancelled"
        );
        if let Some(updates) = &self.overview_updates {
            updates.send_replace(Some(Box::new(overview.clone())));
        }
        Ok(())
    }

    pub fn execute(&self, request: Request) -> Result<Reply> {
        self.warnings.borrow_mut().clear();
        match &request {
            Request::Bootstrap { .. } => {}
            Request::Fetch { target, .. }
            | Request::Overview { target }
            | Request::Metrics { target, .. }
            | Request::Namespaces { target }
            | Request::Logs { target, .. }
            | Request::SshNode { target, .. }
            | Request::LocalShell { target }
            | Request::UpdateQuota { target, .. }
            | Request::Mutate { target, .. } => {
                ensure!(
                    !target.context.is_empty(),
                    "An explicit context is required"
                );
            }
        }
        let response = self.execute_inner(request)?;
        Ok(Reply {
            response,
            warnings: self.warnings.take(),
        })
    }

    fn execute_inner(&self, request: Request) -> Result<Response> {
        match request {
            Request::LocalShell { target } => {
                let output = self.run(
                    &[
                        format!("--context={}", target.context),
                        "config".into(),
                        "view".into(),
                        "--minify".into(),
                        "-o".into(),
                        "json".into(),
                    ],
                    Duration::from_secs(25),
                )?;
                let config: Value = serde_json::from_str(&output)
                    .context("Cannot parse selected kubeconfig context")?;
                let contexts = config["contexts"]
                    .as_array()
                    .context("Kubeconfig has no contexts")?;
                let context = contexts
                    .iter()
                    .find(|context| context["name"].as_str() == Some(target.context.as_str()))
                    .and_then(|context| context["context"].as_object())
                    .context("Selected context is missing from kubeconfig")?;
                Ok(Response::LocalShell(Value::Object(context.clone())))
            }
            Request::SshNode { target, resource } => {
                ensure!(
                    !resource.name.is_empty() && !resource.name.starts_with('-'),
                    "Invalid node name"
                );
                self.report("Checking node identity and SSH address… · Esc cancel");
                let current = self.verify_resource(&target, Kind::Nodes, &resource)?;
                let mut rows = resources(Kind::Nodes, serde_json::json!({"items":[current]}))?;
                Ok(Response::SshNode(Box::new(rows.remove(0))))
            }
            Request::Bootstrap { preferred } => {
                self.report("Reading kubeconfig contexts…");
                let output = self.run(
                    &[
                        "config".into(),
                        "get-contexts".into(),
                        "-o".into(),
                        "name".into(),
                    ],
                    Duration::from_secs(20),
                )?;
                let mut contexts: Vec<String> = output
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect();
                contexts.sort();
                ensure!(
                    !contexts.is_empty(),
                    "No contexts in kubeconfig. Configure kubectl or pass --kubeconfig."
                );
                let current = preferred.unwrap_or_default();
                ensure!(
                    current.is_empty() || contexts.contains(&current),
                    "Context '{current}' is not in kubeconfig. Choose one with --context."
                );
                Ok(Response::Bootstrap { contexts, current })
            }
            Request::Fetch {
                target,
                kind: Kind::Argo,
            } => Ok(Response::Argo(Box::new(self.read_argo(&target)?))),
            Request::Fetch { target, kind } => {
                let mut first = true;
                let value =
                    self.read_list_pages(&target, kind.resource(), kind.namespaced(), |items| {
                        if let Some(pages) = &self.resource_pages {
                            pages
                                .send(ResourcePage {
                                    target: target.clone(),
                                    kind,
                                    rows: resources(kind, serde_json::json!({"items":items}))?,
                                    first,
                                    argo_source: None,
                                })
                                .context("Resource page receiver disconnected")?;
                        }
                        first = false;
                        Ok(())
                    })?;
                Ok(Response::Rows(resources(kind, value)?))
            }
            Request::Overview { target } => {
                let mut overview = Overview::loading();
                self.report_overview(&overview)?;
                let nodes = self.overview_inventory(&target, Kind::Nodes, &mut overview);
                overview.nodes = match &nodes {
                    Ok(value) => Availability::from_result(metrics::node_summary(value)),
                    Err(error) => Availability::Unavailable {
                        reason: format!("{error:#}"),
                    },
                };
                self.report_overview(&overview)?;
                overview.live = metrics::node_live(&nodes, self.raw_metrics(&target, false));
                self.report_overview(&overview)?;
                let pods = self.overview_inventory(&target, Kind::Pods, &mut overview);
                overview.components = match &pods {
                    Ok(value) => Availability::from_result(crate::components::scan(value)),
                    Err(error) => Availability::Unavailable {
                        reason: format!("{error:#}"),
                    },
                };
                overview.pods =
                    Availability::from_result(pods.and_then(|v| metrics::pod_summary(&v)));
                self.report_overview(&overview)?;
                overview.deployments = Availability::from_result(
                    self.overview_inventory(&target, Kind::Deployments, &mut overview)
                        .and_then(|v| metrics::deployment_summary(&v)),
                );
                self.report_overview(&overview)?;
                overview.events = Availability::from_result(
                    self.read_list(&target, "events", true)
                        .and_then(metrics::events),
                );
                self.report_overview(&overview)?;
                overview.live.pods = Availability::from_result(
                    self.raw_metrics(&target, true)
                        .and_then(|v| metrics::parse_usage(&v, true)),
                );
                self.report_overview(&overview)?;
                Ok(Response::Overview(Box::new(overview)))
            }
            Request::Metrics { target, range } => {
                let nodes = self.read_list(&target, "nodes", false);
                let live = self.live_metrics(&target, &nodes);
                ensure!(
                    !self.request_cancelled.load(Ordering::Relaxed),
                    "Read cancelled"
                );
                self.report(
                    "Querying Prometheus history · up to five bounded requests · Esc cancel",
                );
                Ok(Response::Metrics(Box::new(MetricsSnapshot {
                    live,
                    history: self.prometheus.history(
                        &target.context,
                        range,
                        &self.request_cancelled,
                    ),
                })))
            }
            Request::Namespaces { target } => {
                let rows = resources(
                    Kind::Namespaces,
                    self.read_list(&target, "namespaces", false)?,
                )?;
                Ok(Response::Namespaces(
                    rows.into_iter().map(|r| r.name).collect(),
                ))
            }
            Request::Logs {
                mut target,
                resource,
            } => {
                self.report("Reading pod log snapshot… · Esc cancel");
                target.namespace = resource.namespace;
                ensure!(
                    target.namespace.as_ref().is_some_and(|ns| !ns.is_empty()),
                    "Pod has no namespace"
                );
                ensure!(
                    !resource.name.is_empty() && !resource.name.starts_with('-'),
                    "Invalid pod name"
                );
                let mut args = scoped_args(&target, true);
                args.extend([
                    "logs".into(),
                    resource.name,
                    "--all-containers=true".into(),
                    "--prefix=true".into(),
                    "--timestamps=true".into(),
                    "--tail=300".into(),
                    "--limit-bytes=262144".into(),
                ]);
                Ok(Response::Text(self.run(&args, Duration::from_secs(25))?))
            }
            Request::UpdateQuota {
                mut target,
                resource,
                hard,
            } => {
                crate::quota::validate(&hard)?;
                target.namespace = resource.namespace.clone();
                validate_namespace(
                    target
                        .namespace
                        .as_deref()
                        .context("Quota has no namespace")?,
                )?;
                ensure!(
                    !resource.name.is_empty() && !resource.name.starts_with('-'),
                    "Invalid quota name"
                );
                let current = self.verify_resource(&target, Kind::ResourceQuotas, &resource)?;
                ensure!(
                    current["spec"] == resource.raw["spec"],
                    "Quota spec changed while editing; refresh before retrying"
                );
                let version = current["metadata"]["resourceVersion"]
                    .as_str()
                    .context("Quota has no resourceVersion")?;
                ensure!(current["spec"].is_object(), "Quota spec is missing");
                let patch = serde_json::json!([
                    {"op":"test","path":"/metadata/uid","value":resource.uid},
                    {"op":"test","path":"/metadata/resourceVersion","value":version},
                    {"op":"add","path":"/spec/hard","value":hard}
                ]);
                let mut args = scoped_args(&target, true);
                args.extend([
                    "patch".into(),
                    "resourcequota".into(),
                    resource.name,
                    "--type=json".into(),
                    "--patch".into(),
                    patch.to_string(),
                    "-o".into(),
                    "json".into(),
                ]);
                let mut dry_run = args.clone();
                dry_run.push("--dry-run=server".into());
                self.report("Validating ResourceQuota with server dry-run…");
                self.run(&dry_run, Duration::from_secs(30))
                    .context("Quota validation failed; no patch was applied")?;
                self.report("Applying ResourceQuota limits…");
                self.run(&args, Duration::from_secs(30))
                    .map(Response::Mutated)
                    .context("Quota update failed; refresh before retrying. The object may have changed or the request may have applied before a transport failure.")
            }
            Request::Mutate {
                target,
                kind,
                resource,
                action,
            } => {
                self.report(format!(
                    "{} running · wait for the command result",
                    action.label()
                ));
                let args = action_args(&target, kind, &resource, action)?;
                self.verify_resource(&target, kind, &resource)?;
                let timeout = if action == Action::Drain { 140 } else { 30 };
                self.run(&args, Duration::from_secs(timeout)).map(Response::Mutated)
                    .with_context(|| format!("{} failed. The operation may have partially applied; refresh and inspect the resource before retrying.", action.label()))
            }
        }
    }

    fn verify_resource(&self, target: &Target, kind: Kind, resource: &Resource) -> Result<Value> {
        let mut exact = target.clone();
        exact.namespace = resource.namespace.clone();
        let mut args = scoped_args(&exact, kind.namespaced());
        args.extend([
            "get".into(),
            kind.resource().into(),
            resource.name.clone(),
            "-o".into(),
            "json".into(),
        ]);
        let current: Value = serde_json::from_str(&self.run(&args, Duration::from_secs(25))?)?;
        ensure!(
            current["metadata"]["uid"].as_str() == Some(&resource.uid),
            "Resource was replaced since the last refresh; refresh before retrying"
        );
        Ok(current)
    }

    fn overview_inventory(
        &self,
        target: &Target,
        kind: Kind,
        overview: &mut Overview,
    ) -> Result<Value> {
        if self.overview_updates.is_none() {
            return self.read_list(target, kind.resource(), kind.namespaced());
        }
        self.read_list_pages(target, kind.resource(), kind.namespaced(), |items| {
            let page = serde_json::json!({"items":items});
            match kind {
                Kind::Nodes => {
                    let mut data = metrics::node_summary(&page)?;
                    if let Some(previous) = overview.nodes.data() {
                        data.total += previous.total;
                        data.ready += previous.ready;
                        data.cordoned += previous.cordoned;
                    }
                    overview.nodes = Availability::Partial { data };
                }
                Kind::Pods => {
                    let mut data = metrics::pod_summary(&page)?;
                    if let Some(previous) = overview.pods.data() {
                        data.total += previous.total;
                        data.pending += previous.pending;
                        data.failed += previous.failed;
                        data.unhealthy += previous.unhealthy;
                    }
                    overview.pods = Availability::Partial { data };
                    let mut detected = overview.components.data().cloned().unwrap_or_default();
                    crate::components::merge(&mut detected, crate::components::scan(&page)?);
                    overview.components = Availability::Partial { data: detected };
                }
                Kind::Deployments => {
                    let mut data = metrics::deployment_summary(&page)?;
                    if let Some(previous) = overview.deployments.data() {
                        data.total += previous.total;
                        data.progressing += previous.progressing;
                    }
                    overview.deployments = Availability::Partial { data };
                }
                Kind::Namespaces | Kind::ResourceQuotas | Kind::Argo => {
                    bail!("Resource has no Overview summary")
                }
            }
            self.report_overview(overview)
        })
    }

    fn read_list(&self, target: &Target, kind: &str, namespaced: bool) -> Result<Value> {
        self.read_list_pages(target, kind, namespaced, |_| Ok(()))
    }

    fn read_argo(&self, target: &Target) -> Result<crate::argo::Inventory> {
        use crate::argo::{Inventory, Source, State, TYPES};
        let discover = |path: &str| -> Result<Value> {
            let mut args = scoped_args(target, false);
            args.extend(["get".into(), format!("--raw={path}")]);
            serde_json::from_str(&self.run(&args, Duration::from_secs(25))?)
                .context("Invalid Argo API discovery response")
        };
        self.report("Discovering Argo APIs in the selected context…");
        let groups = discover("/apis")?;
        let groups = groups["groups"]
            .as_array()
            .context("API discovery returned no groups list")?;
        let group = groups.iter().find(|group| group["name"] == "argoproj.io");
        let served = if let Some(group) = group {
            ensure!(
                group["versions"].as_array().is_some_and(|versions| versions
                    .iter()
                    .any(|version| version["groupVersion"] == "argoproj.io/v1alpha1")),
                "Argo API group exists but supported v1alpha1 version is not advertised"
            );
            let discovery = discover(crate::argo::API)?;
            discovery["resources"]
                .as_array()
                .context("Argo discovery returned no resources list")?
                .clone()
        } else {
            vec![]
        };
        let mut inventory = Inventory {
            rows: vec![],
            sources: vec![],
        };
        let mut first = true;
        for (resource, kind) in TYPES {
            let state = match served
                .iter()
                .find(|entry| entry["name"] == resource && entry["namespaced"] == true)
            {
                None => State::NotServed,
                Some(_) => {
                    let mut received = vec![];
                    let result = self.read_api_list_pages(
                        target,
                        resource,
                        true,
                        crate::argo::API,
                        |items| {
                            let rows =
                                crate::argo::normalize(kind, serde_json::json!({"items":items}))?;
                            let count = received.len() + rows.len();
                            if let Some(pages) = &self.resource_pages {
                                pages
                                    .send(ResourcePage {
                                        target: target.clone(),
                                        kind: Kind::Argo,
                                        rows: rows.clone(),
                                        first,
                                        argo_source: Some((resource.into(), count)),
                                    })
                                    .context("Argo resource page receiver disconnected")?;
                            }
                            first = false;
                            received.extend(rows);
                            Ok(())
                        },
                    );
                    let count = received.len();
                    inventory.rows.extend(received);
                    match result {
                        Ok(_) => State::Available { count },
                        Err(error) => {
                            ensure!(
                                !self.request_cancelled.load(Ordering::Relaxed)
                                    && !self.cancelled.load(Ordering::Relaxed),
                                "Read cancelled"
                            );
                            State::Unavailable {
                                reason: format!("{error:#}"),
                                loaded: count,
                            }
                        }
                    }
                }
            };
            inventory.sources.push(Source {
                resource: resource.into(),
                state,
            });
        }
        Ok(inventory)
    }

    fn read_list_pages(
        &self,
        target: &Target,
        kind: &str,
        namespaced: bool,
        on_page: impl FnMut(&[Value]) -> Result<()>,
    ) -> Result<Value> {
        let api = if kind == "deployments" {
            "/apis/apps/v1"
        } else {
            "/api/v1"
        };
        self.read_api_list_pages(target, kind, namespaced, api, on_page)
    }

    fn read_api_list_pages(
        &self,
        target: &Target,
        kind: &str,
        namespaced: bool,
        api: &str,
        mut on_page: impl FnMut(&[Value]) -> Result<()>,
    ) -> Result<Value> {
        let namespace = if namespaced {
            target.namespace.as_deref()
        } else {
            None
        };
        if let Some(namespace) = namespace {
            validate_namespace(namespace)?;
        }
        let path = namespace.map_or_else(
            || format!("{api}/{kind}"),
            |ns| format!("{api}/namespaces/{ns}/{kind}"),
        );
        let mut limit = 100;
        let mut continuation = String::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut all = Vec::new();
        let mut total_bytes = 0usize;
        loop {
            self.report(format!(
                "Reading {kind} · {} loaded · page size {limit} · Esc cancel",
                all.len()
            ));
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.append_pair("limit", &limit.to_string());
            if !continuation.is_empty() {
                query.append_pair("continue", &continuation);
            }
            if kind == "events" {
                query.append_pair("fieldSelector", "type=Warning");
            }
            let mut args = scoped_args(target, false);
            args.extend(["get".into(), format!("--raw={path}?{}", query.finish())]);
            let output = match self.run(&args, Duration::from_secs(25)) {
                Err(error) if error.downcast_ref::<OutputTooLarge>().is_some() && limit > 1 => {
                    limit = (limit / 2).max(1);
                    continue;
                }
                result => result?,
            };
            let mut page: Value =
                serde_json::from_str(&output).context("Invalid Kubernetes list JSON")?;
            total_bytes += output.len();
            ensure!(
                total_bytes <= 128 * 1024 * 1024,
                "List exceeds 128 MiB across pages; select a namespace to narrow the scope"
            );
            let next = page
                .pointer("/metadata/continue")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let items = page["items"]
                .as_array_mut()
                .context("Kubernetes returned no items list")?;
            for item in items.iter_mut() {
                if let Some(metadata) = item["metadata"].as_object_mut() {
                    metadata.remove("managedFields");
                }
            }
            ensure!(
                all.len() + items.len() <= 100_000,
                "List exceeds 100,000 resources; select a namespace to narrow the scope"
            );
            if !next.is_empty() {
                ensure!(
                    seen.insert(next.clone()),
                    "Kubernetes returned a repeated pagination token"
                );
            }
            on_page(items)?;
            all.append(items);
            if next.is_empty() {
                break;
            }
            continuation = next;
        }
        Ok(serde_json::json!({"items":all}))
    }

    fn raw_metrics(&self, target: &Target, pods: bool) -> Result<Value> {
        self.report(format!(
            "Reading Metrics Server {} · Esc cancel",
            if pods { "pod samples" } else { "node samples" }
        ));
        let path = metrics_path(target.namespace.as_deref(), pods)?;
        let mut args = scoped_args(target, false);
        args.extend(["get".into(), format!("--raw={path}")]);
        let output = self
            .run(&args, Duration::from_secs(25))
            .context("Metrics Server unavailable. Check metrics.k8s.io installation and RBAC.")?;
        serde_json::from_str(&output).context("Invalid Metrics Server JSON")
    }

    fn live_metrics(&self, target: &Target, nodes: &Result<Value>) -> metrics::LiveMetrics {
        metrics::live(
            nodes,
            self.raw_metrics(target, false),
            self.raw_metrics(target, true),
        )
    }

    fn run(&self, args: &[String], timeout: Duration) -> Result<String> {
        ensure!(
            !self.cancelled.load(Ordering::Relaxed)
                && !self.request_cancelled.load(Ordering::Relaxed),
            "Request cancelled"
        );
        let mut command = Command::new(&self.executable);
        // kubectl's plugin dispatcher requires the command before global flags.
        let command_start = args
            .iter()
            .position(|arg| !arg.starts_with('-'))
            .unwrap_or(args.len());
        command
            .args(&args[command_start..])
            .args(&args[..command_start]);
        if let Some(path) = &self.kubeconfig {
            command.arg("--kubeconfig").arg(path);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("Cannot start kubectl. Install it and ensure it is in PATH.")?;
        let stdout = child.stdout.take().context("No kubectl stdout")?;
        let stderr = child.stderr.take().context("No kubectl stderr")?;
        let out = thread::spawn(move || capture(stdout));
        let err = thread::spawn(move || capture(stderr));
        let started = Instant::now();
        let mut interrupted = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(error) => {
                    stop_child(&mut child);
                    let _ = child.wait();
                    break Err(error);
                }
            }
            if self.cancelled.load(Ordering::Relaxed)
                || self.request_cancelled.load(Ordering::Relaxed)
                || started.elapsed() > timeout
            {
                interrupted = Some(
                    if self.cancelled.load(Ordering::Relaxed)
                        || self.request_cancelled.load(Ordering::Relaxed)
                    {
                        "cancelled"
                    } else {
                        "timed out"
                    },
                );
                stop_child(&mut child);
                break child.wait();
            }
            thread::sleep(Duration::from_millis(40));
        };
        let stdout = out
            .join()
            .map_err(|_| anyhow::anyhow!("stdout reader failed"))??;
        let stderr = err
            .join()
            .map_err(|_| anyhow::anyhow!("stderr reader failed"))??;
        let error_text = clean(&String::from_utf8_lossy(&stderr.0));
        if let Some(reason) = interrupted {
            bail!(
                "kubectl {reason} after {}s. {error_text}",
                started.elapsed().as_secs()
            );
        }
        let status = status.context("Cannot wait for kubectl")?;
        ensure!(
            status.success(),
            "kubectl exited with {status}:\n{error_text}\n{}",
            clean(&String::from_utf8_lossy(&stdout.0))
        );
        if stdout.1 || stderr.1 {
            return Err(OutputTooLarge.into());
        }
        if !error_text.trim().is_empty() {
            self.warnings.borrow_mut().push(error_text);
        }
        Ok(clean(&String::from_utf8_lossy(&stdout.0)))
    }
}

fn metrics_path(namespace: Option<&str>, pods: bool) -> Result<String> {
    let base = "/apis/metrics.k8s.io/v1beta1";
    if !pods {
        return Ok(format!("{base}/nodes"));
    }
    match namespace {
        None => Ok(format!("{base}/pods")),
        Some(namespace) => {
            validate_namespace(namespace)?;
            Ok(format!("{base}/namespaces/{namespace}/pods"))
        }
    }
}

fn validate_namespace(namespace: &str) -> Result<()> {
    ensure!(
        !namespace.is_empty()
            && namespace.len() <= 63
            && namespace
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !namespace.starts_with('-')
            && !namespace.ends_with('-'),
        "Invalid Kubernetes namespace"
    );
    Ok(())
}

fn stop_child(child: &mut std::process::Child) {
    // Credential plugins can inherit pipes; stop the whole command group on timeout.
    #[cfg(unix)]
    {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        if let Ok(pid) = i32::try_from(child.id()) {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
    let _ = child.kill();
}

fn capture(mut reader: impl Read) -> std::io::Result<(Vec<u8>, bool)> {
    let mut data = Vec::new();
    let mut buffer = [0; 8192];
    let mut truncated = false;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let remaining = OUTPUT_LIMIT.saturating_sub(data.len());
        data.extend_from_slice(&buffer[..count.min(remaining)]);
        truncated |= count > remaining;
    }
    Ok((data, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[cfg(unix)]
    fn argo_discovery_keeps_denied_lists_partial_and_separate_from_missing_apis() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let item = crate::argo::demo_items().remove(0);
        let script = format!(
            r#"printf '%s\n' "$*" >> {log}
case " $* " in
 *' --raw=/apis '*) printf '%s' '{{"groups":[{{"name":"argoproj.io","versions":[{{"groupVersion":"argoproj.io/v1alpha1"}}]}}]}}';;
 *' --raw=/apis/argoproj.io/v1alpha1 '*) printf '%s' '{{"resources":[{{"name":"applications","namespaced":true}},{{"name":"applicationsets","namespaced":true}}]}}';;
 *'/namespaces/argocd/applications?'*) printf '%s' {list};;
 *'/namespaces/argocd/applicationsets?'*) printf 'Forbidden: list applicationsets' >&2; exit 1;;
 *) printf 'Unexpected request' >&2; exit 2;;
esac"#,
            log = shell_quote(&log.path().to_string_lossy()),
            list = shell_quote(&json!({"items":[item]}).to_string()),
        );
        let (_dir, backend) = fake_backend(&script);
        let reply = backend
            .execute(Request::Fetch {
                target: Target {
                    context: "fixture".into(),
                    namespace: Some("argocd".into()),
                },
                kind: Kind::Argo,
            })
            .unwrap();
        let Response::Argo(data) = reply.response else {
            panic!("Argo inventory expected")
        };
        assert!(data.partial());
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0].status, "Synced / Healthy");
        assert!(matches!(
            data.sources[0].state,
            crate::argo::State::Available { count: 1 }
        ));
        assert!(
            matches!(&data.sources[1].state,crate::argo::State::Unavailable{reason,..} if reason.contains("Forbidden"))
        );
        assert!(matches!(
            data.sources[2].state,
            crate::argo::State::NotServed
        ));
        let calls = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(calls.lines().count(), 4);
        assert!(
            calls
                .lines()
                .all(|line| line.contains("--context=fixture") && line.contains("get --raw="))
        );
        assert!(!calls.contains("/workflows?"));
    }

    #[test]
    #[cfg(unix)]
    fn argo_discovery_reports_absent_group_but_never_turns_discovery_denial_into_absence() {
        let target = Target {
            context: "fixture".into(),
            namespace: None,
        };
        let (_dir, backend) = fake_backend("printf '%s' '{\"groups\":[]}'");
        let reply = backend
            .execute(Request::Fetch {
                target: target.clone(),
                kind: Kind::Argo,
            })
            .unwrap();
        let Response::Argo(data) = reply.response else {
            panic!("Argo inventory expected")
        };
        assert!(!data.partial());
        assert!(data.rows.is_empty());
        assert!(
            data.sources
                .iter()
                .all(|source| matches!(source.state, crate::argo::State::NotServed))
        );
        let (_dir, backend) = fake_backend("printf 'Forbidden: discovery denied' >&2; exit 1");
        let error = backend
            .execute(Request::Fetch {
                target,
                kind: Kind::Argo,
            })
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("discovery denied"));
    }

    #[test]
    #[cfg(unix)]
    fn workflow_lists_reuse_pagination_with_all_namespace_scope() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let mut first = crate::argo::demo_items().pop().unwrap();
        first["metadata"]["uid"] = json!("first");
        let mut second = first.clone();
        second["metadata"]["uid"] = json!("second");
        second["status"]["phase"] = json!("Succeeded");
        let script = format!(
            r#"printf '%s\n' "$*" >> {log}
case " $* " in
 *' --raw=/apis '*) printf '%s' '{{"groups":[{{"name":"argoproj.io","versions":[{{"groupVersion":"argoproj.io/v1alpha1"}}]}}]}}';;
 *' --raw=/apis/argoproj.io/v1alpha1 '*) printf '%s' '{{"resources":[{{"name":"workflows","namespaced":true}}]}}';;
 *'/workflows?'*'continue=next'*) printf '%s' {second};;
 *'/workflows?'*) printf '%s' {first};;
 *) exit 2;;
esac"#,
            log = shell_quote(&log.path().to_string_lossy()),
            first =
                shell_quote(&json!({"metadata":{"continue":"next"},"items":[first]}).to_string()),
            second = shell_quote(&json!({"items":[second]}).to_string()),
        );
        let (_dir, backend) = fake_backend(&script);
        let reply = backend
            .execute(Request::Fetch {
                target: Target {
                    context: "fixture".into(),
                    namespace: None,
                },
                kind: Kind::Argo,
            })
            .unwrap();
        let Response::Argo(data) = reply.response else {
            panic!("Argo inventory expected")
        };
        assert!(!data.partial());
        assert_eq!(data.rows.len(), 2);
        assert!(matches!(
            data.sources[2].state,
            crate::argo::State::Available { count: 2 }
        ));
        let calls = std::fs::read_to_string(log.path()).unwrap();
        assert!(!calls.contains("/namespaces/"));
        assert!(calls.contains("continue=next"));
    }

    #[test]
    fn argo_prepared_commands_use_each_objects_qualified_type_and_namespace() {
        let target = Target {
            context: "fixture".into(),
            namespace: Some("wrong-namespace".into()),
        };
        for resource in demo_resources(Kind::Argo, None) {
            let commands = prepared_commands(&target, Kind::Argo, &resource, None).unwrap();
            let kind = crate::argo::resource_name(&resource).unwrap();
            assert!(commands.iter().all(|(_, command)| command.contains(kind)
                && command.contains(&format!(
                    "--namespace={}",
                    resource.namespace.as_deref().unwrap()
                ))));
            assert_eq!(commands.len(), 3);
        }
    }

    #[test]
    #[cfg(unix)]
    fn argo_publishes_the_first_page_before_completion_and_retains_it_on_later_failure() {
        for fail in [false, true] {
            let gate_dir = tempfile::tempdir().unwrap();
            let gate = gate_dir.path().join("release-second-page");
            let item = crate::argo::demo_items().pop().unwrap();
            let second = if fail {
                "printf 'Forbidden on next page' >&2; exit 1".into()
            } else {
                "printf '%s' '{\"items\":[]}'".to_string()
            };
            let script = format!(
                r#"case " $* " in
 *' --raw=/apis '*) printf '%s' '{{"groups":[{{"name":"argoproj.io","versions":[{{"groupVersion":"argoproj.io/v1alpha1"}}]}}]}}';;
 *' --raw=/apis/argoproj.io/v1alpha1 '*) printf '%s' '{{"resources":[{{"name":"workflows","namespaced":true}}]}}';;
 *'continue=next'*) while [ ! -f {gate} ]; do sleep 0.02; done; {second};;
 *'/workflows?'*) printf '%s' {first};;
 *) exit 2;;
esac"#,
                gate = shell_quote(&gate.to_string_lossy()),
                second = second,
                first = shell_quote(
                    &json!({"metadata":{"continue":"next"},"items":[item]}).to_string()
                ),
            );
            let (_dir, mut backend) = fake_backend(&script);
            let (sender, receiver) = mpsc::channel();
            backend.resource_pages = Some(sender);
            let handle = thread::spawn(move || {
                backend.execute(Request::Fetch {
                    target: Target {
                        context: "fixture".into(),
                        namespace: None,
                    },
                    kind: Kind::Argo,
                })
            });
            let page = receiver.recv_timeout(Duration::from_secs(5));
            let completed_before_first_page = handle.is_finished();
            std::fs::write(&gate, b"continue").unwrap();
            let reply = handle.join().unwrap().unwrap();
            let page =
                page.expect("No first Argo page was published before finishing the collection");
            assert!(!completed_before_first_page);
            assert!(page.first);
            assert_eq!(page.rows.len(), 1);
            assert_eq!(page.argo_source, Some(("workflows".into(), 1)));
            let Response::Argo(inventory) = reply.response else {
                panic!("Argo inventory expected")
            };
            assert_eq!(inventory.rows.len(), 1);
            assert_eq!(inventory.partial(), fail);
            if fail {
                assert!(
                    matches!(&inventory.sources[2].state,crate::argo::State::Unavailable{loaded:1,reason} if reason.contains("Forbidden on next page"))
                );
            }
        }
    }

    fn resource(namespace: Option<&str>) -> Resource {
        Resource {
            name: "api".into(),
            namespace: namespace.map(str::to_owned),
            uid: "uid".into(),
            status: String::new(),
            summary: String::new(),
            raw: json!({}),
        }
    }

    #[test]
    #[cfg(unix)]
    fn local_shell_preparation_only_reads_the_selected_context_metadata() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let script = format!(
            "printf '%s\\n' \"$@\" > {}; printf '%s' '{{\"contexts\":[{{\"name\":\"fixture\",\"context\":{{\"cluster\":\"fixture-cluster\",\"user\":\"fixture-user\"}}}}],\"users\":[{{\"token\":\"not-returned\"}}]}}'",
            shell_quote(&log.path().to_string_lossy())
        );
        let (_dir, backend) = fake_backend(&script);
        let reply = backend
            .execute(Request::LocalShell {
                target: Target {
                    context: "fixture".into(),
                    namespace: Some("payments".into()),
                },
            })
            .unwrap();
        let Response::LocalShell(context) = reply.response else {
            panic!("context metadata expected")
        };
        assert_eq!(
            context,
            json!({"cluster":"fixture-cluster","user":"fixture-user"})
        );
        let args = std::fs::read_to_string(log.path()).unwrap();
        assert!(args.contains("--context=fixture"));
        assert!(args.contains("--minify"));
        assert!(!args.lines().any(|arg| arg == "--raw" || arg == "get"));
        assert!(
            serde_json::from_value::<Request>(
                json!({"op":"local_shell","target":{"context":"fixture","namespace":null}})
            )
            .is_err()
        );
    }

    #[test]
    #[cfg(unix)]
    fn quota_patch_pins_namespace_validates_and_guards_fresh_resource_version() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let mut quota = demo_resources(Kind::ResourceQuotas, None).remove(0);
        quota.raw["spec"]["scopes"] = json!(["NotTerminating"]);
        let mut current = quota.raw.clone();
        current["metadata"]["resourceVersion"] = json!("2");
        let script = format!(
            "printf 'CALL\\n' >> {log}; for arg do printf '%s\\n' \"$arg\" >> {log}; done\ncase \" $* \" in *' get '*) printf '%s' {current};; *) printf 'updated';; esac",
            log = shell_quote(&log.path().to_string_lossy()),
            current = shell_quote(&current.to_string())
        );
        let (_dir, backend) = fake_backend(&script);
        let hard = crate::quota::Limits::from([("requests.cpu".into(), "8".into())]);
        let reply = backend
            .execute(Request::UpdateQuota {
                target: Target {
                    context: "fixture".into(),
                    namespace: Some("wrong-namespace".into()),
                },
                resource: quota,
                hard: hard.clone(),
            })
            .unwrap();
        assert!(matches!(reply.response, Response::Mutated(_)));
        let record = std::fs::read_to_string(log.path()).unwrap();
        let calls: Vec<Vec<&str>> = record
            .split("CALL\n")
            .filter(|s| !s.is_empty())
            .map(|s| s.lines().collect())
            .collect();
        assert_eq!(calls.len(), 3);
        assert!(calls[1].contains(&"--dry-run=server"));
        assert!(!calls[2].contains(&"--dry-run=server"));
        assert!(
            calls
                .iter()
                .all(|args| args.contains(&"--namespace=payments")
                    && args.contains(&"--context=fixture"))
        );
        let index = calls[2].iter().position(|arg| *arg == "--patch").unwrap();
        let patch: Value = serde_json::from_str(calls[2][index + 1]).unwrap();
        assert_eq!(patch[0]["path"], "/metadata/uid");
        assert_eq!(patch[1]["value"], "2");
        assert_eq!(patch[2]["path"], "/spec/hard");
        assert_eq!(patch[2]["value"], serde_json::to_value(hard).unwrap());
        assert_eq!(patch.as_array().unwrap().len(), 3);
    }

    #[test]
    #[cfg(unix)]
    fn quota_spec_conflicts_and_failed_dry_runs_never_send_a_real_patch() {
        for conflict in [true, false] {
            let log = tempfile::NamedTempFile::new().unwrap();
            let quota = demo_resources(Kind::ResourceQuotas, None).remove(0);
            let mut current = quota.raw.clone();
            if conflict {
                current["spec"]["hard"]["pods"] = json!("30");
            }
            let script = format!(
                "printf 'CALL\\n' >> {log}\ncase \" $* \" in *' get '*) printf '%s' {current};; *' --dry-run=server '*) printf 'validation denied' >&2; exit 1;; *) printf 'REAL PATCH' >> {log};; esac",
                log = shell_quote(&log.path().to_string_lossy()),
                current = shell_quote(&current.to_string())
            );
            let (_dir, backend) = fake_backend(&script);
            let error = backend
                .execute(Request::UpdateQuota {
                    target: Target {
                        context: "fixture".into(),
                        namespace: None,
                    },
                    resource: quota,
                    hard: crate::quota::Limits::from([("pods".into(), "40".into())]),
                })
                .err()
                .unwrap();
            assert!(format!("{error:#}").contains(if conflict {
                "spec changed"
            } else {
                "validation denied"
            }));
            let record = std::fs::read_to_string(log.path()).unwrap();
            assert!(!record.contains("REAL PATCH"));
            assert_eq!(record.matches("CALL").count(), if conflict { 1 } else { 2 });
        }
    }

    #[test]
    #[cfg(unix)]
    fn ssh_uses_fresh_node_details_and_rejects_replaced_nodes() {
        let target = Target {
            context: "fixture".into(),
            namespace: None,
        };
        let (_dir, backend) = fake_backend(
            "printf '%s' '{\"metadata\":{\"name\":\"api\",\"uid\":\"uid\"},\"status\":{\"addresses\":[{\"type\":\"InternalIP\",\"address\":\"192.0.2.90\"}]}}'",
        );
        let reply = backend
            .execute(Request::SshNode {
                target: target.clone(),
                resource: resource(None),
            })
            .unwrap();
        let Response::SshNode(node) = reply.response else {
            panic!("fresh node expected")
        };
        assert_eq!(node.raw["status"]["addresses"][0]["address"], "192.0.2.90");
        let mut stale = resource(None);
        stale.uid = "old-uid".into();
        assert!(
            backend
                .execute(Request::SshNode {
                    target,
                    resource: stale
                })
                .err()
                .unwrap()
                .to_string()
                .contains("replaced")
        );
    }

    #[test]
    fn prepared_commands_quote_scope_and_use_the_selected_resources_namespace() {
        let target = Target {
            context: "prod'west".into(),
            namespace: None,
        };
        let commands = prepared_commands(
            &target,
            Kind::Pods,
            &resource(Some("payments")),
            Some(std::path::Path::new("/tmp/kube config")),
        )
        .unwrap();
        for (_, command) in &commands {
            assert!(command.contains("'--context=prod'\\''west'"));
            assert!(command.contains("'--namespace=payments'"));
            assert!(command.contains("'--kubeconfig=/tmp/kube config'"));
            assert!(!command.contains("--all-namespaces"));
        }
        assert!(
            commands
                .iter()
                .any(|(label, command)| label == "Logs" && command.contains("'logs' 'api'"))
        );
        let mut invalid = resource(None);
        invalid.name = "--invalid".into();
        assert!(prepared_commands(&target, Kind::Nodes, &invalid, None).is_err());
    }

    #[test]
    fn drain_is_pinned_and_does_not_bypass_eviction_safeguards() {
        let target = Target {
            context: "production".into(),
            namespace: None,
        };
        let args = action_args(&target, Kind::Nodes, &resource(None), Action::Drain).unwrap();
        assert_eq!(
            args,
            [
                "--context=production",
                "--request-timeout=15s",
                "drain",
                "api",
                "--ignore-daemonsets",
                "--timeout=120s"
            ]
        );
    }

    #[test]
    fn restart_from_all_namespaces_uses_selected_namespace() {
        let target = Target {
            context: "stage".into(),
            namespace: None,
        };
        let args = action_args(
            &target,
            Kind::Deployments,
            &resource(Some("payments")),
            Action::Restart,
        )
        .unwrap();
        assert!(args.contains(&"--namespace=payments".to_owned()));
        assert!(!args.contains(&"--all-namespaces".to_owned()));
        assert!(action_args(&target, Kind::Deployments, &resource(None), Action::Restart).is_err());
        assert!(action_args(&target, Kind::Pods, &resource(Some("apps")), Action::Drain).is_err());
    }

    #[cfg(unix)]
    fn fake_backend(script: &str) -> (tempfile::TempDir, Backend) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kubectl");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut backend = Backend::new(None, Arc::new(AtomicBool::new(false)));
        backend.executable = path.into();
        (dir, backend)
    }

    #[cfg(unix)]
    #[test]
    fn overview_publishes_nodes_and_capacity_before_workloads_finish() {
        let gate = tempfile::tempdir().unwrap();
        let started = gate.path().join("pods-started");
        let release = gate.path().join("release");
        let inventory = json!({"items":[{"metadata":{"name":"first-node","uid":"n1"},"status":{"conditions":[{"type":"Ready","status":"True"}],"allocatable":{"cpu":"2","memory":"4Gi"}}}]});
        let samples = json!({"items":[{"metadata":{"name":"first-node"},"timestamp":"2026-01-01T00:00:00Z","window":"30s","usage":{"cpu":"500m","memory":"1Gi"}}]});
        let pods = json!({"metadata":{"continue":"next"},"items":(0..100).map(|i|json!({"metadata":{"name":format!("pod-{i}"),"namespace":"test","uid":format!("p{i}")},"status":{"phase":"Running"}})).collect::<Vec<_>>()});
        let script = format!(
            r#"case "$*" in
            */metrics.k8s.io/v1beta1/nodes*) printf '%s' '{samples}' ;;
            *--raw=/api/v1/nodes*) printf '%s' '{inventory}' ;;
            *--raw=/api/v1/pods*continue=next*)
                touch '{started}'
                while [ ! -f '{release}' ]; do sleep 0.02; done
                printf '%s' '{{"items":[]}}' ;;
            *--raw=/api/v1/pods*) printf '%s' '{pods}' ;;
            *) printf '%s' '{{"items":[]}}' ;;
        esac"#,
            started = started.display(),
            release = release.display()
        );
        let (_dir, mut backend) = fake_backend(&script);
        let (sender, updates) = tokio::sync::watch::channel(None);
        backend.overview_updates = Some(sender);
        let handle = thread::spawn(move || {
            backend.execute(Request::Overview {
                target: Target {
                    context: "test".into(),
                    namespace: None,
                },
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let partial = updates.borrow().clone();
        let still_loading = !handle.is_finished();
        std::fs::write(&release, b"continue").unwrap();
        let reply = handle.join().unwrap().unwrap();
        assert!(
            still_loading,
            "Overview must not have finished while pods are blocked"
        );
        let partial = partial.expect("A partial snapshot must precede the final response");
        assert_eq!(partial.nodes.data().unwrap().ready, 1);
        assert_eq!(partial.live.total.data().unwrap().cpu_cores, 0.5);
        assert!(partial.pods.is_loading());
        assert!(partial.pods.is_partial());
        assert_eq!(partial.pods.data().unwrap().total, 100);
        assert_eq!(partial.progress(), (2, 6));
        let Response::Overview(final_snapshot) = reply.response else {
            panic!("Expected overview");
        };
        assert_eq!(final_snapshot.progress(), (6, 6));
    }

    #[cfg(unix)]
    #[test]
    fn resource_pages_arrive_before_the_final_list_response() {
        let gate = tempfile::tempdir().unwrap();
        let release = gate.path().join("release");
        let first = json!({"metadata":{"continue":"next"},"items":[{"metadata":{"name":"first-pod","uid":"p1","namespace":"test"},"status":{"phase":"Running"}}]});
        let script = format!(
            r#"case "$*" in
            *continue=next*)
                while [ ! -f '{}' ]; do sleep 0.02; done
                printf '%s' '{{"items":[]}}' ;;
            *) printf '%s' '{first}' ;;
        esac"#,
            release.display()
        );
        let (_dir, mut backend) = fake_backend(&script);
        let (sender, pages) = mpsc::channel();
        backend.resource_pages = Some(sender);
        let handle = thread::spawn(move || {
            backend.execute(Request::Fetch {
                target: Target {
                    context: "test".into(),
                    namespace: None,
                },
                kind: Kind::Pods,
            })
        });
        let page = pages.recv_timeout(Duration::from_secs(5));
        let still_loading = !handle.is_finished();
        std::fs::write(&release, b"continue").unwrap();
        let reply = handle.join().unwrap().unwrap();
        assert!(still_loading);
        let page = page.unwrap();
        assert!(page.first);
        assert_eq!(page.rows[0].name, "first-pod");
        assert!(matches!(reply.response,Response::Rows(rows) if rows.len()==1));
    }

    #[cfg(unix)]
    #[test]
    fn propagates_command_failure_and_keeps_warnings() {
        let (_dir, backend) = fake_backend("printf 'Forbidden' >&2; exit 1");
        assert!(
            backend
                .run(&[], Duration::from_secs(5))
                .unwrap_err()
                .to_string()
                .contains("Forbidden")
        );
        let (_dir, backend) = fake_backend("printf '{}'; printf 'warning' >&2");
        assert_eq!(backend.run(&[], Duration::from_secs(5)).unwrap(), "{}");
        assert_eq!(*backend.warnings.borrow(), ["warning"]);
    }

    #[cfg(unix)]
    #[test]
    fn replaced_resource_is_not_mutated() {
        let (_dir, backend) = fake_backend("printf '{\"metadata\":{\"uid\":\"new-uid\"}}'");
        let error = backend
            .execute(Request::Mutate {
                target: Target {
                    context: "test".into(),
                    namespace: None,
                },
                kind: Kind::Nodes,
                resource: resource(None),
                action: Action::Drain,
            })
            .err()
            .unwrap();
        assert!(error.to_string().contains("replaced"));
    }

    #[cfg(unix)]
    #[test]
    fn times_out_a_hung_command() {
        let (_dir, backend) = fake_backend("sleep 10 & wait");
        let start = Instant::now();
        assert!(
            backend
                .run(&[], Duration::from_millis(60))
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn demo_rejects_all_mutations() {
        assert!(
            demo(Request::Mutate {
                target: Target {
                    context: "demo".into(),
                    namespace: None
                },
                kind: Kind::Nodes,
                resource: resource(None),
                action: Action::Drain,
            })
            .is_err()
        );
    }

    #[test]
    fn output_limit_is_exact_and_excess_bytes_are_drained() {
        let (output, truncated) = capture(std::io::Cursor::new(vec![b'x'; OUTPUT_LIMIT])).unwrap();
        assert_eq!(output.len(), OUTPUT_LIMIT);
        assert!(!truncated);
        let (output, truncated) =
            capture(std::io::Cursor::new(vec![b'x'; OUTPUT_LIMIT + 10])).unwrap();
        assert_eq!(output.len(), OUTPUT_LIMIT);
        assert!(truncated);
    }

    #[cfg(unix)]
    #[test]
    fn command_precedes_context_and_kubeconfig_flags() {
        let (_dir, mut backend) = fake_backend("printf '%s\\n' \"$@\"");
        backend.kubeconfig = Some("/offline/config".into());
        let output = backend
            .run(
                &[
                    "--context=test".into(),
                    "--request-timeout=15s".into(),
                    "get".into(),
                    "nodes".into(),
                ],
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(
            output.lines().collect::<Vec<_>>(),
            [
                "get",
                "nodes",
                "--context=test",
                "--request-timeout=15s",
                "--kubeconfig",
                "/offline/config"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn paginated_lists_can_exceed_four_mib_without_truncating_resources() {
        let (dir, backend) = fake_backend(
            r#"case "$*" in
            *continue=next%2B%2F*) cat "$(dirname "$0")/second.json" ;;
            *) cat "$(dirname "$0")/first.json" ;;
        esac"#,
        );
        for (file, name, token) in [("first.json", "one", "next+/"), ("second.json", "two", "")] {
            std::fs::write(dir.path().join(file),serde_json::to_vec(&json!({
                "metadata":{"continue":token},
                "items":[{"metadata":{"name":name,"uid":name},"padding":"x".repeat(3*1024*1024)}]
            })).unwrap()).unwrap();
        }
        let value = backend
            .read_list(
                &Target {
                    context: "offline".into(),
                    namespace: None,
                },
                "nodes",
                false,
            )
            .unwrap();
        assert_eq!(value["items"].as_array().unwrap().len(), 2);
        assert!(serde_json::to_vec(&value).unwrap().len() > OUTPUT_LIMIT);
        assert_eq!(value["items"][1]["metadata"]["name"], "two");
    }

    #[cfg(unix)]
    #[test]
    fn oversized_pages_are_retried_with_a_smaller_page_size() {
        let (_dir, backend) = fake_backend(
            r#"case "$*" in
            *limit=100*) head -c 4194305 /dev/zero | tr '\000' x ;;
            *limit=50*) printf '{"metadata":{},"items":[]}' ;;
            *) exit 3 ;;
        esac"#,
        );
        let value = backend
            .read_list(
                &Target {
                    context: "offline".into(),
                    namespace: Some("apps".into()),
                },
                "pods",
                true,
            )
            .unwrap();
        assert!(value["items"].as_array().unwrap().is_empty());
        assert!(metrics_path(Some("../nodes"), true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_read_can_be_cancelled_without_waiting_for_its_timeout() {
        let (dir, backend) = fake_backend(r#"touch "$(dirname "$0")/started"; exec sleep 10"#);
        let cancelled = backend.request_cancelled.clone();
        let handle = std::thread::spawn(move || backend.run(&[], Duration::from_secs(10)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.path().join("started").exists() {
            assert!(Instant::now() < deadline, "fake read did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
        let start = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        assert!(
            handle
                .join()
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
