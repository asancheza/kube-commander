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

#[derive(Debug)]
struct CommandInterrupted(&'static str);

impl std::fmt::Display for CommandInterrupted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for CommandInterrupted {}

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
    Events {
        target: Target,
        #[serde(default)]
        filter: crate::events::Filter,
    },
    Rbac {
        target: Target,
        subject: crate::rbac::Subject,
    },
    Diagnostics {
        target: Target,
        selected: Vec<String>,
        #[serde(default)]
        kind: Kind,
        subject: Option<crate::rbac::Subject>,
    },
    UtilityPod {
        target: Target,
        name: String,
        preset: crate::utility::Preset,
    },
    ViewConfig {
        #[serde(default)]
        reload: bool,
        source: Option<String>,
    },
    #[serde(skip)]
    Repos {
        browser: Box<crate::repos::Browser>,
        op: Box<crate::repos::Op>,
    },
    Network {
        target: Target,
    },
    DiscoverTypes {
        target: Target,
    },
    JobLogs {
        target: Target,
        resource: Resource,
    },
    #[serde(skip)]
    PrepareSession {
        plan: Box<crate::sessions::Plan>,
    },
    Custom {
        target: Target,
        resource_type: crate::custom::Type,
    },
    Relations {
        target: Target,
        resource: Resource,
    },
    Permissions {
        target: Target,
    },
    Change {
        target: Target,
        resource: Resource,
        change: crate::operations::Change,
    },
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
    Rbac(Box<crate::rbac::Inventory>),
    Diagnostics(Box<crate::diagnostics::Bundle>),
    RepoRows(Vec<Resource>, String),
    RepoEditor(PathBuf),
    Network(Box<crate::network::Inventory>),
    DiscoveredTypes {
        context: String,
        types: Vec<crate::custom::Type>,
        error: Option<String>,
    },
    Session(Box<crate::sessions::Plan>),
    Report {
        title: String,
        body: String,
    },
    Relations {
        context: String,
        uid: String,
        body: String,
    },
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
    pub command_log: crate::command_log::Log,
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
        let command_log = crate::command_log::Log::default();
        let backend_log = command_log.clone();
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
            backend.command_log = backend_log;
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
            command_log,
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
    command_log: crate::command_log::Log,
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
    ensure!(kind != Kind::Custom, "Choose an explicit Explorer API type");
    let resource_type = if kind == Kind::Argo {
        crate::argo::resource_name(resource)?
    } else {
        kind.resource()
    };
    prepared_resource_commands(
        target,
        kind,
        resource,
        resource_type,
        kind.namespaced(),
        kubeconfig,
    )
}

pub fn prepared_custom_commands(
    target: &Target,
    ty: &crate::custom::Type,
    resource: &Resource,
    kubeconfig: Option<&std::path::Path>,
) -> Result<Vec<(String, String)>> {
    ty.validate()?;
    let qualified = if ty.group.is_empty() {
        ty.plural.clone()
    } else {
        format!("{}.{}", ty.plural, ty.group)
    };
    prepared_resource_commands(
        target,
        Kind::Custom,
        resource,
        &qualified,
        ty.namespaced,
        kubeconfig,
    )
}

fn prepared_resource_commands(
    target: &Target,
    kind: Kind,
    resource: &Resource,
    resource_type: &str,
    namespaced: bool,
    kubeconfig: Option<&std::path::Path>,
) -> Result<Vec<(String, String)>> {
    ensure!(!target.context.is_empty(), "Choose a context first");
    ensure!(
        !resource.name.is_empty() && !resource.name.starts_with('-'),
        "Invalid resource name"
    );
    let mut scope = vec![format!("--context={}", target.context)];
    if namespaced {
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

fn demo_explorer(ty: &crate::custom::Type, namespace: Option<&str>) -> Result<Vec<Resource>> {
    use serde_json::json;
    let ns = namespace.unwrap_or("default");
    let shared = match ty.kind.as_str() {
        "StatefulSet" => Some(metrics::demo_statefulsets()),
        "DaemonSet" => Some(metrics::demo_daemonsets()),
        _ => None,
    };
    if let Some(list) = shared {
        let mut rows = crate::custom::rows(ty, list)?;
        rows.retain(|row| namespace.is_none() || row.namespace.as_deref() == namespace);
        return Ok(rows);
    }
    let items = match ty.kind.as_str() {
        "CustomResourceDefinition" => crate::custom::demo_types().iter().map(|item| json!({
            "metadata":{"name":format!("{}.{}",item.plural,item.group),"uid":format!("demo-crd-{}",item.plural)},
            "spec":{"group":item.group,"scope":if item.namespaced {"Namespaced"} else {"Cluster"},
                "names":{"plural":item.plural,"kind":item.kind},
                "versions":[{"name":item.version,"served":true,"storage":true}]},
            "status":{"conditions":[{"type":"Established","status":"True"}]}
        })).collect(),
        "Job" => vec![json!({"metadata":{"name":"report-example","namespace":ns,"uid":"demo-job"},
            "spec":{"completions":1},"status":{"failed":1,"conditions":[{"type":"Failed","status":"True","reason":"BackoffLimitExceeded"}]}})],
        "CronJob" => vec![json!({"metadata":{"name":"report-schedule","namespace":ns,"uid":"demo-cronjob","resourceVersion":"1"},
            "spec":{"schedule":"*/5 * * * *","suspend":false},"status":{}})],
        "Service" => vec![json!({"metadata":{"name":"gateway","namespace":ns,"uid":"demo-service"},
            "spec":{"type":"ClusterIP","clusterIP":"198.51.100.40","selector":{"app":"gateway"},"ports":[{"port":80,"targetPort":8080,"protocol":"TCP"}]}})],
        "PersistentVolumeClaim" => vec![json!({"metadata":{"name":"data","namespace":ns,"uid":"demo-pvc"},
            "spec":{"volumeName":"demo-volume","storageClassName":"standard","accessModes":["ReadWriteOnce"],"resources":{"requests":{"storage":"10Gi"}}},
            "status":{"phase":"Bound","capacity":{"storage":"10Gi"}}})],
        "PersistentVolume" => vec![json!({"metadata":{"name":"demo-volume","uid":"demo-pv"},
            "spec":{"storageClassName":"standard","capacity":{"storage":"10Gi"},"persistentVolumeReclaimPolicy":"Retain","claimRef":{"name":"data","namespace":ns,"uid":"demo-pvc"}},
            "status":{"phase":"Bound"}})],
        "StorageClass" => vec![json!({"metadata":{"name":"standard","uid":"demo-storageclass"},
            "provisioner":"example.invalid/csi","reclaimPolicy":"Retain","volumeBindingMode":"WaitForFirstConsumer","allowVolumeExpansion":true})],
        "ReplicaSet" => vec![json!({"metadata":{"name":"gateway-7cf8d","namespace":"default","uid":"demo-rs-gateway",
            "ownerReferences":[{"apiVersion":"apps/v1","kind":"Deployment","name":"gateway","uid":"demo-deploy-1","controller":true}]}})],
        _ => return Ok(crate::custom::demo_rows(ty).into_iter()
            .filter(|row| !ty.namespaced || namespace.is_none() || row.namespace.as_deref() == namespace).collect()),
    };
    crate::custom::rows(ty, json!({"items":items}))
}

pub fn demo(request: Request) -> Result<Reply> {
    let response = match request {
        Request::Events { target, filter } => {
            Response::Rows(crate::events::demo(&filter, target.namespace.as_deref())?)
        }
        Request::Rbac { target, subject } => Response::Rbac(Box::new(crate::rbac::demo(
            &subject,
            target.namespace.as_deref(),
        )?)),
        Request::Diagnostics {
            target,
            selected,
            kind,
            subject,
        } => {
            crate::diagnostics::validate_selection(&selected)?;
            let mut entries = std::collections::BTreeMap::new();
            for name in &selected {
                let value = match name.as_str() {
                    "info" => crate::info::snapshot(None, crate::theme::Theme::Linear),
                    "config" => {
                        serde_json::json!({"context":target.context,"namespace":target.namespace,"mode":"demo"})
                    }
                    _ => response_value(
                        demo(diagnostic_request(name, &target, kind, subject.as_ref())?)?.response,
                    )?,
                };
                entries.insert(name.clone(), value);
            }
            let mut bundle = crate::diagnostics::preview(entries, &selected)?;
            bundle.push_warning(format!(
                "Context {} · namespace {} · OFFLINE DEMO",
                target.context,
                target.namespace.as_deref().unwrap_or("all")
            ));
            Response::Diagnostics(Box::new(bundle))
        }
        Request::ViewConfig { .. } => bail!("View configuration requires an interface"),
        Request::UtilityPod { .. } => bail!("Mutations are disabled in offline demo mode"),
        Request::Repos { .. } => {
            bail!("Local repository operations are disabled in offline demo mode")
        }
        Request::Network { target } => Response::Network(Box::new(crate::network::inventory(
            &target,
            Ok(crate::network::demo_types()),
            |ty, scope| Ok(crate::network::demo_list(ty, scope)),
        )?)),
        Request::DiscoverTypes { target } => Response::DiscoveredTypes {
            context: target.context,
            types: crate::custom::demo_types(),
            error: None,
        },
        Request::Custom {
            target,
            resource_type,
        } => {
            resource_type.validate()?;
            Response::Rows(demo_explorer(&resource_type, target.namespace.as_deref())?)
        }
        Request::Relations { target, resource } => {
            let body = crate::relations::report(&target, &resource, |ty, scope| {
                if resource.uid.starts_with("demo-network-") {
                    return Ok(crate::network::demo_list(ty, scope));
                }
                let rows = match ty.kind.as_str() {
                    "Pod" => demo_resources(Kind::Pods, scope.namespace.as_deref()),
                    "Node" => demo_resources(Kind::Nodes, None),
                    _ => demo_explorer(ty, scope.namespace.as_deref())?,
                };
                Ok(
                    serde_json::json!({"items":rows.into_iter().map(|row| row.raw).collect::<Vec<_>>()}),
                )
            })?;
            Response::Relations {
                context: target.context,
                uid: resource.uid,
                body,
            }
        }
        Request::Permissions { target } => Response::Report {
            title: "Effective permissions · OFFLINE DEMO".into(),
            body: format!(
                "Context: {}\nNo authorization was evaluated. Use a live context and F4 to query kubectl auth can-i --list.",
                target.context
            ),
        },
        Request::JobLogs { resource, .. } => Response::Report {
            title: "Job logs · OFFLINE DEMO".into(),
            body: format!(
                "[DEMO / {}] Example Job output. No cluster was contacted.",
                resource.identity()
            ),
        },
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
            ensure!(
                kind != Kind::Network,
                "Network inventory requires the dedicated TUI request"
            );
            ensure!(
                kind != Kind::Custom,
                "Explorer requires an explicit API type (TUI only)"
            );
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
        | Request::PrepareSession { .. }
        | Request::Change { .. }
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
            command_log: crate::command_log::Log::default(),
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

    pub fn with_command_log(mut self, log: crate::command_log::Log) -> Self {
        self.command_log = log;
        self
    }

    pub(crate) fn for_benchmark(executable: PathBuf, cancelled: Arc<AtomicBool>) -> Self {
        let mut backend = Self::new(None, cancelled);
        backend.executable = executable.into_os_string();
        backend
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
            Request::PrepareSession { plan } => plan.validate()?,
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
            Request::Events { target, .. }
            | Request::Rbac { target, .. }
            | Request::Diagnostics { target, .. }
            | Request::UtilityPod { target, .. } => {
                ensure!(
                    !target.context.is_empty(),
                    "An explicit context is required"
                );
            }
            Request::ViewConfig { .. } => {}
            Request::Repos { .. } => {}
            Request::Custom { target, .. }
            | Request::Network { target }
            | Request::DiscoverTypes { target }
            | Request::Relations { target, .. }
            | Request::Permissions { target }
            | Request::JobLogs { target, .. }
            | Request::Change { target, .. } => {
                ensure!(
                    !target.context.is_empty(),
                    "An explicit context is required"
                );
            }
        }
        let response = self.execute_inner(request)?;
        let mut warnings = self.warnings.take();
        if matches!(&response, Response::Diagnostics(_)) {
            warnings = warnings
                .iter()
                .map(|warning| crate::diagnostics::redact_text(warning))
                .collect();
        }
        Ok(Reply { response, warnings })
    }

    fn discover_types(&self, target: &Target) -> Result<Vec<crate::custom::Type>> {
        let mut args = scoped_args(target, false);
        args.extend([
            "api-resources".into(),
            "--verbs=list".into(),
            "--no-headers=true".into(),
            "-o=wide".into(),
        ]);
        self.run(&args, Duration::from_secs(60))
            .and_then(|output| crate::custom::Type::discovered(&output))
    }

    fn execute_inner(&self, request: Request) -> Result<Response> {
        if let Request::Diagnostics { selected, .. } = &request {
            crate::diagnostics::validate_selection(selected)?;
        }
        match request {
            Request::Events { target, filter } => {
                filter.validate()?;
                let value = self.read_filtered_api_list_pages(
                    &target,
                    "events",
                    true,
                    "/api/v1",
                    false,
                    |_| Ok(()),
                )?;
                Ok(Response::Rows(crate::events::list(
                    value,
                    &filter,
                    time::OffsetDateTime::now_utc(),
                )?))
            }
            Request::Rbac { target, subject } => {
                subject.validate()?;
                let mut warnings = Vec::new();
                let mut read = |kind, namespaced| match self.read_api_list_pages(
                    &target,
                    kind,
                    namespaced,
                    "/apis/rbac.authorization.k8s.io/v1",
                    |_| Ok(()),
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        warnings.push(format!("{kind} unavailable: {error:#}"));
                        serde_json::json!({"items":[]})
                    }
                };
                let roles = read("roles", true);
                let cluster_roles = read("clusterroles", false);
                let bindings = read("rolebindings", true);
                let cluster_bindings = read("clusterrolebindings", false);
                ensure!(
                    warnings.len() < 4,
                    "RBAC inventory unavailable:\n{}",
                    warnings.join("\n")
                );
                let mut inventory = crate::rbac::inventory(
                    &roles,
                    &cluster_roles,
                    &bindings,
                    &cluster_bindings,
                    &subject,
                    target.namespace.as_deref(),
                )?;
                inventory.warnings.extend(warnings);
                Ok(Response::Rbac(Box::new(inventory)))
            }
            Request::Diagnostics {
                target,
                selected,
                kind,
                subject,
            } => {
                let mut entries = std::collections::BTreeMap::new();
                for name in &selected {
                    let value = match name.as_str() {
                        "info" => crate::info::snapshot(
                            self.kubeconfig.as_deref(),
                            crate::theme::Theme::Linear,
                        ),
                        "config" => {
                            serde_json::json!({"context":target.context,"namespace":target.namespace})
                        }
                        _ => response_value(self.execute_inner(diagnostic_request(
                            name,
                            &target,
                            kind,
                            subject.as_ref(),
                        )?)?)?,
                    };
                    entries.insert(name.clone(), value);
                }
                let mut bundle = crate::diagnostics::preview(entries, &selected)?;
                bundle.push_warning(format!(
                    "Context {} · namespace {}",
                    target.context,
                    target.namespace.as_deref().unwrap_or("all")
                ));
                for warning in self.warnings.borrow().iter() {
                    bundle.push_warning(warning.clone());
                }
                Ok(Response::Diagnostics(Box::new(bundle)))
            }
            Request::UtilityPod {
                target,
                name,
                preset,
            } => {
                let manifest = crate::utility::manifest(&target, &name, preset)?;
                let file = write_private_json(&manifest)?;
                let mut args = scoped_args(&target, true);
                args.extend([
                    "create".into(),
                    format!("--filename={}", file.path().display()),
                    "-o=json".into(),
                ]);
                let mut dry_run = args.clone();
                dry_run.push("--dry-run=server".into());
                self.run(&dry_run, Duration::from_secs(30))
                    .context("Utility pod dry-run rejected")?;
                self.run(&args, Duration::from_secs(30))
                    .map(Response::Mutated)
            }
            Request::ViewConfig { .. } => bail!("View configuration requires an interface"),
            Request::Repos { browser, op } => {
                self.report("Reading local repository...");
                let output = crate::repos::execute(&browser, *op, |program, args, directory| {
                    let mut command = Command::new(program);
                    command
                        .args(args)
                        .current_dir(directory)
                        .env("GIT_TERMINAL_PROMPT", "0")
                        .env("GH_PROMPT_DISABLED", "1");
                    self.run_command(&mut command, program, Duration::from_secs(120))
                })?;
                Ok(match output {
                    crate::repos::Output::Rows(rows, detail) => Response::RepoRows(rows, detail),
                    crate::repos::Output::Text(body) => Response::Report {
                        title: "Repository details / diff".into(),
                        body,
                    },
                    crate::repos::Output::Editor(path) => Response::RepoEditor(path),
                    crate::repos::Output::Changed(text) => Response::Mutated(text),
                })
            }
            Request::Network { target } => {
                self.report("Discovering network APIs in the selected context...");
                let mut first = true;
                let inventory = crate::network::inventory_pages(
                    &target,
                    self.discover_types(&target),
                    |ty, scope, page| {
                        self.report(format!(
                            "Network: reading {} in selected namespace scope...",
                            ty.label()
                        ));
                        self.read_api_list_pages(
                            scope,
                            &ty.plural,
                            ty.namespaced,
                            &ty.api(),
                            |items| page(items),
                        )
                        .map(|_| ())
                    },
                    |rows| {
                        if let Some(pages) = &self.resource_pages {
                            pages
                                .send(ResourcePage {
                                    target: target.clone(),
                                    kind: Kind::Network,
                                    rows,
                                    first,
                                    argo_source: None,
                                })
                                .context("Network resource page receiver disconnected")?;
                        }
                        first = false;
                        Ok(())
                    },
                )?;
                ensure!(
                    !self.request_cancelled.load(Ordering::Relaxed)
                        && !self.cancelled.load(Ordering::Relaxed),
                    "Read cancelled"
                );
                Ok(Response::Network(Box::new(inventory)))
            }
            Request::DiscoverTypes { target } => {
                self.report("Discovering listable API resources (CRD-definition permission is not required)…");
                let result = self.discover_types(&target);
                let (types, error) = match result {
                    Ok(types) => (types, None),
                    Err(error) => (vec![], Some(format!("{error:#}"))),
                };
                Ok(Response::DiscoveredTypes {
                    context: target.context,
                    types,
                    error,
                })
            }
            Request::JobLogs { target, resource } => {
                ensure!(
                    resource.raw["kind"] == "Job"
                        && !resource.name.is_empty()
                        && !resource.name.starts_with('-'),
                    "Select a valid Job"
                );
                let namespace = resource
                    .namespace
                    .as_deref()
                    .context("Job namespace is missing")?;
                validate_namespace(namespace)?;
                let exact = Target {
                    context: target.context,
                    namespace: Some(namespace.into()),
                };
                let mut args = scoped_args(&exact, true);
                args.extend([
                    "get".into(),
                    "jobs.batch".into(),
                    resource.name.clone(),
                    "-o=json".into(),
                ]);
                let current: Value =
                    serde_json::from_str(&self.run(&args, Duration::from_secs(25))?)?;
                ensure!(
                    current["metadata"]["uid"].as_str() == Some(&resource.uid),
                    "Job was replaced; refresh before retrying"
                );
                let mut args = scoped_args(&exact, true);
                args.extend([
                    "logs".into(),
                    format!("job/{}", resource.name),
                    "--all-containers=true".into(),
                    "--tail=300".into(),
                    "--limit-bytes=262144".into(),
                    "--timestamps=true".into(),
                    "--prefix=true".into(),
                    "--pod-running-timeout=15s".into(),
                ]);
                let logs = self.run(&args, Duration::from_secs(30))?;
                Ok(Response::Report {
                    title: format!("Job logs · {} · snapshot", resource.identity()),
                    body: format!(
                        "One kubectl-selected Pod, not all Job Pods. Up to 300 lines / 256 KiB per container.\nUse the Relationships inspector to identify other owned Pods.\n\n{logs}"
                    ),
                })
            }
            Request::PrepareSession { plan } => {
                plan.validate()?;
                if matches!(plan.operation, crate::sessions::Operation::Utility { .. }) {
                    return Ok(Response::Session(plan));
                }
                let mut args = scoped_args(&plan.target, true);
                args.extend([
                    "get".into(),
                    format!("{}/{}", plan.resource_type, plan.name),
                    "-o=json".into(),
                ]);
                let current: Value =
                    serde_json::from_str(&self.run(&args, Duration::from_secs(25))?)?;
                plan.verify(&current)?;
                Ok(Response::Session(plan))
            }
            Request::Custom {
                target,
                resource_type,
            } => {
                resource_type.validate()?;
                let mut first = true;
                let value = self.read_api_list_pages(
                    &target,
                    &resource_type.plural,
                    resource_type.namespaced,
                    &resource_type.api(),
                    |items| {
                        if let Some(pages) = &self.resource_pages {
                            pages
                                .send(ResourcePage {
                                    target: target.clone(),
                                    kind: Kind::Custom,
                                    rows: crate::custom::rows(
                                        &resource_type,
                                        serde_json::json!({"items":items}),
                                    )?,
                                    first,
                                    argo_source: None,
                                })
                                .context("Resource page receiver disconnected")?;
                        }
                        first = false;
                        Ok(())
                    },
                )?;
                Ok(Response::Rows(crate::custom::rows(&resource_type, value)?))
            }
            Request::Relations { target, resource } => {
                let body = crate::relations::report(&target, &resource, |ty, scope| {
                    ty.validate()?;
                    self.read_api_list_pages(
                        scope,
                        &ty.plural,
                        ty.namespaced,
                        &ty.api(),
                        |_| Ok(()),
                    )
                })?;
                Ok(Response::Relations {
                    context: target.context,
                    uid: resource.uid,
                    body,
                })
            }
            Request::Permissions { mut target } => {
                let namespace = target.namespace.clone().unwrap_or_else(|| "default".into());
                validate_namespace(&namespace)?;
                target.namespace = Some(namespace.clone());
                let mut args = scoped_args(&target, true);
                args.extend(["auth".into(), "can-i".into(), "--list".into()]);
                let rules = self.run(&args, Duration::from_secs(25))?;
                Ok(Response::Report {
                    title: format!(
                        "Effective permissions · {} · namespace {namespace}",
                        target.context
                    ),
                    body: format!(
                        "Rules reported by kubectl auth can-i --list.\nNamespace: {namespace} (not all namespaces).\nExternal authorizers may make this list incomplete; individual operations remain subject to server authorization.\n\n{rules}"
                    ),
                })
            }
            Request::Change {
                target,
                resource,
                change,
            } => {
                crate::operations::review(&target, &resource, &change)?;
                let kind = resource.raw["kind"]
                    .as_str()
                    .context("Resource kind is missing")?;
                let qualified = match kind {
                    "Deployment" => "deployments.apps",
                    "CronJob" => "cronjobs.batch",
                    "Pod" => "pods",
                    "Job" => "jobs.batch",
                    "Namespace" => "namespaces",
                    _ => bail!("This resource has no supported workload change"),
                };
                let exact = Target {
                    context: target.context.clone(),
                    namespace: resource.namespace.clone(),
                };
                let mut args = scoped_args(&exact, kind != "Namespace");
                args.extend([
                    "get".into(),
                    qualified.into(),
                    resource.name.clone(),
                    "-o=json".into(),
                ]);
                let current: Value =
                    serde_json::from_str(&self.run(&args, Duration::from_secs(25))?)?;
                if let crate::operations::Change::Delete { kind } = change {
                    let (args, options) =
                        crate::operations::deletion(&target, &resource, &current, kind)?;
                    let mut dry_run = options.clone();
                    dry_run["dryRun"] = serde_json::json!(["All"]);
                    self.delete_with_options(&args, &dry_run)
                        .context("Deletion dry-run failed; no real DELETE was sent")?;
                    let output = self.delete_with_options(&args, &options)
                        .context("DELETE failed or its response was lost. It may have been accepted; refresh before retrying. No force/finalizer removal was attempted.")?;
                    return Ok(Response::Mutated(format!(
                        "Deletion requested for {}. Acceptance is not completion; finalizers may delay termination.\n\n{output}",
                        resource.identity()
                    )));
                }
                let args = crate::operations::args(&target, &resource, &current, &change)?;
                let mut dry_run = args.clone();
                dry_run.push("--dry-run=server".into());
                self.run(&dry_run, Duration::from_secs(30))
                    .context("Server validation failed; no change was requested")?;
                self.run(&args, Duration::from_secs(30)).map(Response::Mutated)
                    .context("Workload change failed; it may have applied before a transport failure. Refresh before retrying.")
            }
            Request::LocalShell { target } => self
                .context_config(&target, Duration::from_secs(25))
                .map(Response::LocalShell),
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
                let output = self
                    .run(
                        &[
                            "config".into(),
                            "get-contexts".into(),
                            "-o".into(),
                            "name".into(),
                        ],
                        Duration::from_secs(20),
                    )
                    .with_context(|| {
                        format!(
                            "Cannot read kubeconfig contexts.\n\n{}\n\nkubectl error",
                            crate::config::kubeconfig_help(self.kubeconfig.as_deref())
                        )
                    })?;
                let mut contexts: Vec<String> = output
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect();
                contexts.sort();
                ensure!(
                    !contexts.is_empty(),
                    "No contexts in kubeconfig.\n\n{}",
                    crate::config::kubeconfig_help(self.kubeconfig.as_deref())
                );
                let current = preferred.unwrap_or_default();
                ensure!(
                    current.is_empty() || contexts.contains(&current),
                    "Context '{current}' is not in kubeconfig. Choose one with --context.\n\n{}",
                    crate::config::kubeconfig_help(self.kubeconfig.as_deref())
                );
                Ok(Response::Bootstrap { contexts, current })
            }
            Request::Fetch {
                target,
                kind: Kind::Argo,
            } => Ok(Response::Argo(Box::new(self.read_argo(&target)?))),
            Request::Fetch { target, kind } => {
                ensure!(
                    kind != Kind::Network,
                    "Network inventory requires the dedicated TUI request"
                );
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
                self.overview_events(&target, &mut overview)?;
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
                self.overview_tally(
                    &target,
                    &mut overview,
                    &OverviewTally {
                        resource: "statefulsets",
                        api: "/apis/apps/v1",
                        namespaced: true,
                        summarize: metrics::statefulset_summary,
                        absorb: metrics::ReplicaSummary::absorb,
                        slot: |o| &mut o.statefulsets,
                    },
                )?;
                self.overview_tally(
                    &target,
                    &mut overview,
                    &OverviewTally {
                        resource: "daemonsets",
                        api: "/apis/apps/v1",
                        namespaced: true,
                        summarize: metrics::daemonset_summary,
                        absorb: metrics::ReplicaSummary::absorb,
                        slot: |o| &mut o.daemonsets,
                    },
                )?;
                self.overview_tally(
                    &target,
                    &mut overview,
                    &OverviewTally {
                        resource: "replicasets",
                        api: "/apis/apps/v1",
                        namespaced: true,
                        summarize: metrics::replicaset_summary,
                        absorb: metrics::ReplicaSummary::absorb,
                        slot: |o| &mut o.replicasets,
                    },
                )?;
                self.overview_tally(
                    &target,
                    &mut overview,
                    &OverviewTally {
                        resource: "jobs",
                        api: "/apis/batch/v1",
                        namespaced: true,
                        summarize: metrics::job_summary,
                        absorb: metrics::JobSummary::absorb,
                        slot: |o| &mut o.jobs,
                    },
                )?;
                self.overview_tally(
                    &target,
                    &mut overview,
                    &OverviewTally {
                        resource: "persistentvolumeclaims",
                        api: "/api/v1",
                        namespaced: true,
                        summarize: metrics::claim_summary,
                        absorb: metrics::ClaimSummary::absorb,
                        slot: |o| &mut o.volume_claims,
                    },
                )?;
                self.overview_tally(
                    &target,
                    &mut overview,
                    &OverviewTally {
                        resource: "persistentvolumes",
                        api: "/api/v1",
                        namespaced: false,
                        summarize: metrics::volume_summary,
                        absorb: metrics::VolumeSummary::absorb,
                        slot: |o| &mut o.volumes,
                    },
                )?;
                overview.live.pods = Availability::from_result(
                    self.raw_metrics(&target, true)
                        .and_then(|v| metrics::parse_usage(&v, true)),
                );
                self.report_overview(&overview)?;
                self.report("Reading cluster identity from the selected kubeconfig…");
                overview.cluster.name = Availability::from_result(
                    self.context_config(&target, Duration::from_secs(5))
                        .and_then(|context| Self::info_text(&context, "cluster")),
                );
                self.report_overview(&overview)?;
                self.report("Reading Kubernetes API server version…");
                overview.cluster.version = Availability::from_result(self.server_version(&target));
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

    fn delete_with_options(&self, args: &[String], options: &Value) -> Result<String> {
        use std::io::Write;
        let mut file = tempfile::Builder::new()
            .prefix("kube-commander-delete-")
            .tempfile()?;
        serde_json::to_writer(file.as_file_mut(), options)?;
        file.as_file_mut().flush()?;
        let mut args = args.to_vec();
        args.push(format!("--filename={}", file.path().display()));
        self.run(&args, Duration::from_secs(30))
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

    fn context_config(&self, target: &Target, timeout: Duration) -> Result<Value> {
        let output = self.run(
            &[
                format!("--context={}", target.context),
                "config".into(),
                "view".into(),
                "--minify".into(),
                "-o".into(),
                "json".into(),
            ],
            timeout,
        )?;
        let config: Value =
            serde_json::from_str(&output).context("Cannot parse selected kubeconfig context")?;
        let context = config["contexts"]
            .as_array()
            .context("Kubeconfig has no contexts")?
            .iter()
            .find(|context| context["name"].as_str() == Some(target.context.as_str()))
            .and_then(|context| context["context"].as_object())
            .context("Selected context is missing from kubeconfig")?;
        Ok(Value::Object(context.clone()))
    }

    fn info_text(value: &Value, key: &str) -> Result<String> {
        let text = value[key]
            .as_str()
            .with_context(|| format!("Missing {key}"))?;
        ensure!(
            !text.trim().is_empty() && !text.chars().any(char::is_control),
            "Invalid {key}"
        );
        Ok(text.to_owned())
    }

    fn server_version(&self, target: &Target) -> Result<String> {
        let mut args = scoped_args(target, false);
        args.extend(["get".into(), "--raw=/version".into()]);
        let output = self.run(&args, Duration::from_secs(8))?;
        let version: Value =
            serde_json::from_str(&output).context("Invalid Kubernetes API server version")?;
        Self::info_text(&version, "gitVersion")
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
                Kind::Namespaces
                | Kind::ResourceQuotas
                | Kind::Argo
                | Kind::Custom
                | Kind::Network => {
                    bail!("Resource has no Overview summary")
                }
            }
            self.report_overview(overview)
        })
    }

    /// Reads one Overview inventory page by page, publishing a `Partial` running
    /// total after each page. A read failure only marks this card unavailable.
    fn overview_tally<T>(
        &self,
        target: &Target,
        overview: &mut Overview,
        tally: &OverviewTally<T>,
    ) -> Result<()> {
        let streaming = self.overview_updates.is_some();
        let result = self.read_api_list_pages(
            target,
            tally.resource,
            tally.namespaced,
            tally.api,
            |items| {
                if !streaming {
                    return Ok(());
                }
                let mut data = (tally.summarize)(&serde_json::json!({"items":items}))?;
                if let Some(previous) = (tally.slot)(overview).data() {
                    (tally.absorb)(&mut data, previous);
                }
                *(tally.slot)(overview) = Availability::Partial { data };
                self.report_overview(overview)
            },
        );
        *(tally.slot)(overview) =
            Availability::from_result(result.and_then(|value| (tally.summarize)(&value)));
        self.report_overview(overview)
    }

    fn overview_events(&self, target: &Target, overview: &mut Overview) -> Result<()> {
        let mut recent = Vec::new();
        let result = self.read_list_pages(target, "events", true, |items| {
            recent.extend(metrics::events(serde_json::json!({"items":items}))?);
            recent.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
            recent.truncate(20);
            overview.events = Availability::Partial {
                data: recent.clone(),
            };
            self.report_overview(overview)
        });
        overview.events = match result {
            Ok(_) => Availability::Available { data: recent },
            Err(error) if !recent.is_empty() => {
                self.warnings.borrow_mut().push(format!(
                    "Warning events incomplete; completed pages retained: {error:#}"
                ));
                Availability::Partial { data: recent }
            }
            Err(error) => Availability::Unavailable {
                reason: format!("{error:#}"),
            },
        };
        self.report_overview(overview)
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
        on_page: impl FnMut(&[Value]) -> Result<()>,
    ) -> Result<Value> {
        self.read_filtered_api_list_pages(target, kind, namespaced, api, kind == "events", on_page)
    }

    fn read_filtered_api_list_pages(
        &self,
        target: &Target,
        kind: &str,
        namespaced: bool,
        api: &str,
        warning_events_only: bool,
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
            if warning_events_only {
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
        self.run_command(&mut command, "kubectl", timeout)
    }

    fn run_command(
        &self,
        command: &mut Command,
        program: &str,
        timeout: Duration,
    ) -> Result<String> {
        let span = self.command_log.start(command);
        let result = self.run_command_inner(command, program, timeout);
        let outcome = match &result {
            Ok(_) => "OK",
            Err(error) => error
                .downcast_ref::<CommandInterrupted>()
                .map_or("ERROR", |reason| reason.0),
        };
        span.complete(outcome);
        result
    }

    fn run_command_inner(
        &self,
        command: &mut Command,
        program: &str,
        timeout: Duration,
    ) -> Result<String> {
        if self.cancelled.load(Ordering::Relaxed) || self.request_cancelled.load(Ordering::Relaxed)
        {
            return Err(anyhow::Error::new(CommandInterrupted("CANCEL")))
                .context("Request cancelled");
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
            .with_context(|| {
                format!("Cannot start {program}. Install it and ensure it is in PATH.")
            })?;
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
            return Err(anyhow::Error::new(CommandInterrupted(
                if reason == "cancelled" {
                    "CANCEL"
                } else {
                    "TIMEOUT"
                },
            )))
            .with_context(|| {
                format!(
                    "{program} {reason} after {}s. {error_text}",
                    started.elapsed().as_secs()
                )
            });
        }
        let status = status.context("Cannot wait for kubectl")?;
        ensure!(
            status.success(),
            "{program} exited with {status}:\n{error_text}\n{}",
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

pub(crate) fn stop_child(child: &mut std::process::Child) {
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

fn diagnostic_request(
    name: &str,
    target: &Target,
    kind: Kind,
    subject: Option<&crate::rbac::Subject>,
) -> Result<Request> {
    Ok(match name {
        "overview" => Request::Overview {
            target: target.clone(),
        },
        "resources" => Request::Fetch {
            target: target.clone(),
            kind,
        },
        "events" => Request::Events {
            target: target.clone(),
            filter: crate::events::Filter::default(),
        },
        "metrics" => Request::Metrics {
            target: target.clone(),
            range: HistoryRange::Hour,
        },
        "rbac" => Request::Rbac {
            target: target.clone(),
            subject: subject
                .context("Choose an RBAC subject before including RBAC diagnostics")?
                .clone(),
        },
        _ => bail!("Unknown diagnostic selection '{name}'"),
    })
}

pub fn response_value(response: Response) -> Result<Value> {
    Ok(match response {
        Response::Rows(rows) => serde_json::json!({"type":"rows","rows":rows}),
        Response::Rbac(inventory) => serde_json::json!({"type":"rbac","inventory":inventory}),
        Response::Diagnostics(bundle) => serde_json::json!({"type":"diagnostics","bundle":bundle}),
        Response::Overview(overview) => serde_json::json!({"type":"overview","overview":overview}),
        Response::Metrics(metrics) => serde_json::json!({"type":"metrics","metrics":metrics}),
        Response::Argo(inventory) => {
            let partial = inventory.partial();
            serde_json::json!({"type":"argo","rows":inventory.rows,"partial":partial,"sources":inventory.sources})
        }
        Response::Namespaces(namespaces) => {
            serde_json::json!({"type":"namespaces","namespaces":namespaces})
        }
        Response::Bootstrap { contexts, current } => {
            serde_json::json!({"type":"bootstrap","contexts":contexts,"current":current})
        }
        Response::Text(text) | Response::Mutated(text) => {
            serde_json::json!({"type":"text","text":text})
        }
        Response::Report { title, body } => {
            serde_json::json!({"type":"report","title":title,"body":body})
        }
        Response::Network(inventory) => serde_json::json!({
            "type":"network","rows":inventory.rows,"report":inventory.report,"partial":inventory.partial
        }),
        Response::DiscoveredTypes {
            context,
            types,
            error,
        } => serde_json::json!({"type":"types","context":context,"types":types,"error":error}),
        Response::Relations { context, uid, body } => {
            serde_json::json!({"type":"relations","context":context,"uid":uid,"body":body})
        }
        Response::RepoRows(rows, body) => {
            serde_json::json!({"type":"repos","rows":rows,"body":body})
        }
        _ => bail!("Response requires its interactive interface"),
    })
}

fn write_private_json(value: &Value) -> Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new()?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    Ok(file)
}

/// One Overview inventory card: where to list it and how to count it.
struct OverviewTally<T> {
    resource: &'static str,
    api: &'static str,
    namespaced: bool,
    summarize: fn(&Value) -> Result<T>,
    absorb: fn(&mut T, &T),
    slot: fn(&mut Overview) -> &mut Availability<T>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[cfg(unix)]
    fn diagnostic_warnings_are_redacted_and_invalid_selection_precedes_collection() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let script = format!(
            "printf 'read\\n' >> {}; printf 'Warning: token=synthetic-value\\n' >&2; printf '%s' '{{\"items\":[]}}'",
            shell_quote(log.path().to_str().unwrap())
        );
        let (_dir, backend) = fake_backend(&script);
        let request = |selected| Request::Diagnostics {
            target: Target {
                context: "chosen".into(),
                namespace: None,
            },
            selected,
            kind: Kind::Nodes,
            subject: None,
        };
        let error = backend
            .execute(request(vec!["resources".into(), "unknown".into()]))
            .err()
            .expect("Invalid selection must fail");
        assert!(error.to_string().contains("unknown"));
        assert!(std::fs::read(log.path()).unwrap().is_empty());
        let reply = backend.execute(request(vec!["events".into()])).unwrap();
        assert!(!reply.warnings.is_empty());
        assert!(!reply.warnings.join("\n").contains("synthetic-value"));
        let Response::Diagnostics(bundle) = reply.response else {
            panic!("Expected diagnostic bundle")
        };
        assert!(
            !serde_json::to_string(&bundle)
                .unwrap()
                .contains("synthetic-value")
        );
        assert!(bundle.warnings.join("\n").contains("[REDACTED]"));
    }

    #[test]
    #[cfg(unix)]
    fn dedicated_events_include_normal_and_do_not_reuse_warning_selector() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let source = json!({"items":[
            {"metadata":{"name":"normal","namespace":"payments","uid":"normal"},"type":"Normal","reason":"Scheduled","involvedObject":{"kind":"Pod","name":"api"}},
            {"metadata":{"name":"warning","namespace":"payments","uid":"warning"},"type":"Warning","reason":"BackOff","involvedObject":{"kind":"Pod","name":"api"}}
        ]});
        let script = format!(
            "printf '%s\\n' \"$*\" >> {}; printf '%s' {}",
            shell_quote(log.path().to_str().unwrap()),
            shell_quote(&source.to_string())
        );
        let (_dir, backend) = fake_backend(&script);
        let Response::Rows(rows) = backend
            .execute(Request::Events {
                target: Target {
                    context: "chosen".into(),
                    namespace: Some("payments".into()),
                },
                filter: crate::events::Filter::default(),
            })
            .unwrap()
            .response
        else {
            panic!("Expected events")
        };
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.status == "Normal"));
        let args = std::fs::read_to_string(log.path()).unwrap();
        assert!(args.contains("/api/v1/namespaces/payments/events?"));
        assert!(!args.contains("fieldSelector"));
    }

    #[test]
    fn utility_preparation_does_not_read_or_mutate_a_cluster_resource() {
        let mut backend = Backend::new(None, Arc::new(AtomicBool::new(false)));
        backend.executable = "/nonexistent-kubectl-must-not-run".into();
        let mut editor = crate::sessions::Editor::utility(&Target {
            context: "chosen".into(),
            namespace: Some("tools".into()),
        })
        .unwrap();
        editor.fields[3].value = "RUN".into();
        let plan = editor.plan().unwrap();
        let reply = backend
            .execute(Request::PrepareSession {
                plan: Box::new(plan),
            })
            .unwrap();
        assert!(
            matches!(reply.response, Response::Session(plan) if matches!(plan.operation, crate::sessions::Operation::Utility { .. }))
        );
        assert!(serde_json::from_value::<Request>(json!({"op":"prepare_session"})).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn job_log_snapshot_pins_object_namespace_and_rejects_replaced_jobs() {
        let ty = crate::custom::Type {
            group: "batch".into(),
            version: "v1".into(),
            plural: "jobs".into(),
            kind: "Job".into(),
            namespaced: true,
        };
        let resource = demo_explorer(&ty, Some("apps")).unwrap().remove(0);
        let log = tempfile::NamedTempFile::new().unwrap();
        let (_dir, backend) = fake_backend(&format!(
            "printf '%s\\n' \"$*\" >> {}\ncase \" $* \" in *' get '*) printf '%s' {};; *' logs '*) printf 'job output\\n';; *) exit 2;; esac",
            shell_quote(log.path().to_str().unwrap()),
            shell_quote(&resource.raw.to_string())
        ));
        let reply = backend
            .execute(Request::JobLogs {
                target: Target {
                    context: "chosen".into(),
                    namespace: None,
                },
                resource: resource.clone(),
            })
            .unwrap();
        assert!(
            matches!(reply.response, Response::Report { body, .. } if body.contains("job output") && body.contains("not all Job Pods"))
        );
        let recorded = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(recorded.lines().count(), 2);
        assert!(recorded.lines().all(|line| line.contains("--namespace=apps") && !line.contains("--all-namespaces")));
        let (_dir, replaced) =
            fake_backend("printf '%s' '{\"metadata\":{\"uid\":\"replacement\"}}'");
        assert!(
            replaced
                .execute(Request::JobLogs {
                    target: Target {
                        context: "chosen".into(),
                        namespace: None
                    },
                    resource
                })
                .is_err()
        );
    }

    #[test]
    #[cfg(unix)]
    fn permission_rules_use_an_explicit_namespace_and_surface_denials() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (_dir, backend) = fake_backend(&format!(
            "printf '%s\\n' \"$*\" > {}\nprintf 'pods get,list\\n'",
            shell_quote(log.path().to_str().unwrap())
        ));
        let reply = backend
            .execute(Request::Permissions {
                target: Target {
                    context: "chosen".into(),
                    namespace: None,
                },
            })
            .unwrap();
        let Response::Report { title, body } = reply.response else {
            panic!("Expected permission report")
        };
        assert!(title.contains("namespace default"));
        assert!(body.contains("External authorizers"));
        let args = std::fs::read_to_string(log.path()).unwrap();
        assert!(args.contains("auth can-i --list"));
        assert!(args.contains("--context=chosen") && args.contains("--namespace=default"));
        assert!(!args.contains("--all-namespaces"));
        let (_dir, denied) = fake_backend("printf 'Forbidden' >&2; exit 1");
        assert!(
            denied
                .execute(Request::Permissions {
                    target: Target {
                        context: "chosen".into(),
                        namespace: Some("apps".into())
                    },
                })
                .is_err()
        );
    }

    #[test]
    #[cfg(unix)]
    fn discovery_uses_api_resources_without_listing_crd_definitions_and_surfaces_failure() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let script = format!(
            "printf '%s\\n' \"$*\" > {}\ncase \"$1\" in api-resources) printf 'nodepools np karpenter.sh/v1 false NodePool [get list watch] []\\n';; *) printf 'Forbidden CRD definitions' >&2; exit 1;; esac",
            shell_quote(log.path().to_str().unwrap())
        );
        let (_dir, backend) = fake_backend(&script);
        let request = || Request::DiscoverTypes {
            target: Target {
                context: "chosen".into(),
                namespace: Some("ignored".into()),
            },
        };
        let Response::DiscoveredTypes {
            types,
            error,
            context,
        } = backend.execute(request()).unwrap().response
        else {
            panic!("Expected discovery");
        };
        assert_eq!(context, "chosen");
        assert!(error.is_none() && types[0].plural == "nodepools" && !types[0].namespaced);
        let args = std::fs::read_to_string(log.path()).unwrap();
        assert!(args.contains("--context=chosen") && args.contains("--verbs=list"));
        assert!(!args.contains("customresourcedefinitions") && !args.contains("--namespace"));
        let (_dir, denied) = fake_backend("printf 'Discovery Forbidden' >&2; exit 1");
        let Response::DiscoveredTypes { error, .. } = denied.execute(request()).unwrap().response
        else {
            panic!("Expected discovery failure");
        };
        assert!(error.unwrap().contains("Forbidden"));
        assert!(
            serde_json::from_value::<Request>(
                json!({"op":"discover_types","target":{"context":"chosen","namespace":null}})
            )
            .is_ok()
        );
    }

    #[test]
    #[cfg(unix)]
    fn network_streams_first_page_before_completion_and_retains_it_on_late_failure() {
        let gate = tempfile::tempdir().unwrap();
        let release = gate.path().join("release");
        let first = json!({"metadata":{"continue":"next"},"items":[
            {"metadata":{"name":"gateway","namespace":"payments","uid":"first-service"},
             "spec":{"ports":[{"port":80,"targetPort":8080}]}}
        ]});
        let discovery = "services v1 true Service [get list]\nhttpproxies projectcontour.io/v1 true HTTPProxy [get list]";
        let script = format!(
            r#"case "$1" in
                api-resources) printf '%s' {discovery} ;;
                get) case "$*" in
                    *continue=next*)
                        while [ ! -f {release} ]; do sleep 0.02; done
                        printf 'Second network page denied' >&2; exit 1 ;;
                    */services*) printf '%s' {first} ;;
                    *) printf '%s' '{{"items":[]}}' ;;
                esac ;;
                *) exit 2 ;;
            esac"#,
            discovery = shell_quote(discovery),
            release = shell_quote(release.to_str().unwrap()),
            first = shell_quote(&first.to_string()),
        );
        let (_dir, mut backend) = fake_backend(&script);
        let (sender, pages) = mpsc::channel();
        backend.resource_pages = Some(sender);
        let target = Target {
            context: "chosen".into(),
            namespace: Some("payments".into()),
        };
        let request_target = target.clone();
        let handle = thread::spawn(move || {
            backend.execute(Request::Network {
                target: request_target,
            })
        });
        let page = pages.recv_timeout(Duration::from_secs(10));
        let still_loading = !handle.is_finished();
        std::fs::write(release, b"continue").unwrap();
        let reply = handle.join().unwrap().unwrap();
        let page = page.expect("Network must publish its first page before completion");
        assert!(still_loading && page.first);
        assert_eq!(page.target, target);
        assert_eq!(page.kind, Kind::Network);
        assert_eq!(page.rows.len(), 1);
        let Response::Network(inventory) = reply.response else {
            panic!("Expected network inventory");
        };
        assert!(inventory.partial);
        assert_eq!(inventory.rows.len(), 1);
        assert_eq!(inventory.rows[0].uid, page.rows[0].uid);
        assert!(inventory.report.contains("Second network page denied"));
    }

    #[test]
    #[cfg(unix)]
    fn network_queries_are_discovered_namespace_scoped_and_read_only() {
        let log = tempfile::NamedTempFile::new().unwrap();
        let discovery = "services v1 true Service [get list]\nhttpproxies projectcontour.io/v1 true HTTPProxy [get list]";
        let script = format!(
            "printf '%s\\n' \"$*\" >> {}\ncase \"$1\" in\napi-resources) printf '%s' {};;\nget) printf '%s' '{{\"items\":[]}}';;\n*) exit 2;;\nesac",
            shell_quote(log.path().to_str().unwrap()),
            shell_quote(discovery),
        );
        let (_dir, backend) = fake_backend(&script);
        let Response::Network(inventory) = backend
            .execute(Request::Network {
                target: Target {
                    context: "chosen".into(),
                    namespace: Some("payments".into()),
                },
            })
            .unwrap()
            .response
        else {
            panic!("Expected network inventory");
        };
        assert!(!inventory.partial && inventory.rows.is_empty());
        let args = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(args.lines().count(), 3);
        assert!(args.lines().all(|line| line.contains("--context=chosen")));
        assert!(args.contains("/api/v1/namespaces/payments/services"));
        assert!(args.contains("/apis/projectcontour.io/v1/namespaces/payments/httpproxies"));
        assert!(!args.contains("secrets") && !args.contains("--all-namespaces"));
        assert!(
            serde_json::from_value::<Request>(
                json!({"op":"network","target":{"context":"chosen","namespace":"payments"}})
            )
            .is_ok()
        );
    }

    #[test]
    #[cfg(unix)]
    fn delete_sends_preconditioned_private_bodies_only_after_successful_dry_run() {
        for outcome in ["success", "dry-run-denied", "uid-changed"] {
            let log = tempfile::NamedTempFile::new().unwrap();
            let bodies = tempfile::NamedTempFile::new().unwrap();
            let mut resource = demo_resources(Kind::Pods, None).remove(0);
            resource.raw["metadata"]["resourceVersion"] = json!("17");
            let mut current = resource.raw.clone();
            if outcome == "uid-changed" {
                current["metadata"]["uid"] = json!("replacement");
            }
            let script = format!(
                "printf '%s\\n' \"$*\" >> {}\ncase \"$1\" in\nget) printf '%s' {};;\ndelete)\n for arg do case \"$arg\" in --filename=*) file=\"${{arg#--filename=}}\";; esac; done\n cat \"$file\" >> {}; printf '\\n' >> {}\n if grep -q '\"dryRun\"' \"$file\"; then {}; fi\n printf 'accepted';;\n*) exit 2;; esac",
                shell_quote(log.path().to_str().unwrap()),
                shell_quote(&current.to_string()),
                shell_quote(bodies.path().to_str().unwrap()),
                shell_quote(bodies.path().to_str().unwrap()),
                if outcome == "dry-run-denied" {
                    "printf 'Forbidden delete' >&2; exit 1"
                } else {
                    ":"
                }
            );
            let (_dir, backend) = fake_backend(&script);
            let uid = resource.uid.clone();
            let result = backend.execute(Request::Change {
                target: Target {
                    context: "chosen".into(),
                    namespace: Some("ignored".into()),
                },
                resource,
                change: crate::operations::Change::Delete {
                    kind: crate::operations::DeleteKind::Pod,
                },
            });
            let args = std::fs::read_to_string(log.path()).unwrap();
            assert!(
                !args.contains("--namespace=ignored")
                    && !args.contains("--all-namespaces")
                    && !args.contains("--force")
            );
            let bodies: Vec<Value> = std::fs::read_to_string(bodies.path())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(
                bodies.len(),
                match outcome {
                    "success" => 2,
                    "dry-run-denied" => 1,
                    _ => 0,
                }
            );
            for (index, body) in bodies.iter().enumerate() {
                assert_eq!(
                    body["preconditions"],
                    json!({"uid":uid,"resourceVersion":"17"})
                );
                assert_eq!(body["propagationPolicy"], "Background");
                assert_eq!(
                    body.get("dryRun").cloned(),
                    if index == 0 {
                        Some(json!(["All"]))
                    } else {
                        None
                    }
                );
            }
            for filename in args
                .split_whitespace()
                .filter_map(|arg| arg.strip_prefix("--filename="))
            {
                assert!(
                    !std::path::Path::new(filename).exists(),
                    "DeleteOptions tempfile leaked"
                );
            }
            if outcome == "success" {
                assert!(
                    matches!(result.unwrap().response, Response::Mutated(message) if message.contains("not completion"))
                );
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn failed_workload_dry_run_never_executes_the_real_change() {
        let mut resource = demo_resources(Kind::Deployments, None).remove(0);
        resource.raw["metadata"]["resourceVersion"] = json!("17");
        let log = tempfile::NamedTempFile::new().unwrap();
        let script = format!(
            "printf '%s\\n' \"$*\" >> {}\ncase \" $* \" in\n*' get '*) printf '%s' {};;\n*' --dry-run=server '*) printf 'Rejected by policy' >&2; exit 1;;\n*) printf 'UNEXPECTED REAL CHANGE' >&2; exit 2;;\nesac",
            shell_quote(log.path().to_str().unwrap()),
            shell_quote(&resource.raw.to_string())
        );
        let (_dir, backend) = fake_backend(&script);
        let result = backend.execute(Request::Change {
            target: Target {
                context: "chosen".into(),
                namespace: None,
            },
            resource,
            change: crate::operations::Change::Scale { replicas: 5 },
        });
        assert!(format!("{:#}", result.err().unwrap()).contains("Server validation failed"));
        let lines = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(lines.lines().count(), 2);
        assert!(
            lines
                .lines()
                .all(|line| line.contains("--namespace=default")
                    && !line.contains("--all-namespaces"))
        );
        assert!(lines.contains("--replicas=5") && lines.contains("--resource-version=17"));
    }

    #[test]
    fn new_tui_operations_cannot_be_deserialized_as_http_requests() {
        for operation in [
            "prepare_session",
            "custom",
            "relations",
            "permissions",
            "change",
            "job_logs",
        ] {
            assert!(
                serde_json::from_value::<Request>(json!({"op":operation})).is_err(),
                "{operation}"
            );
        }
    }

    #[test]
    fn explorer_commands_use_the_actual_group_and_scope() {
        let ty = crate::custom::demo_types().remove(0);
        let resource = crate::custom::demo_rows(&ty).remove(0);
        let commands = prepared_custom_commands(
            &Target {
                context: "chosen".into(),
                namespace: Some("ignored".into()),
            },
            &ty,
            &resource,
            None,
        )
        .unwrap();
        assert!(commands[0].1.contains("'nodepools.karpenter.sh'"));
        assert!(!commands[0].1.contains("--namespace"));
    }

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
    fn command_log_reports_running_and_completion_without_subprocess_output() {
        let gate = tempfile::tempdir().unwrap();
        let release = gate.path().join("release");
        let calls = gate.path().join("calls");
        let (_dir, backend) = fake_backend(&format!(
            "printf '%s\\n' \"$1\" >> '{}'; while [ ! -f '{}' ]; do sleep 0.01; done; printf sensitive-output; sleep 0.1; exit \"$1\"",
            calls.display(),
            release.display()
        ));
        let log = backend.command_log.clone();
        let task = thread::spawn(move || {
            backend.run(&["0".into()], Duration::from_secs(2)).unwrap();
            assert!(backend.run(&["7".into()], Duration::from_secs(2)).is_err());
            assert!(
                backend
                    .run(&["0".into()], Duration::from_millis(1))
                    .is_err()
            );
            backend.request_cancelled.store(true, Ordering::Relaxed);
            assert!(backend.run(&["0".into()], Duration::from_secs(1)).is_err());
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if log
                .records()
                .front()
                .is_some_and(|record| record.outcome == "RUN")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "RUN was not published before subprocess completion"
            );
            thread::sleep(Duration::from_millis(1));
        }
        std::fs::write(&release, "").unwrap();
        task.join().unwrap();
        let records = log.records();
        assert_eq!(
            records
                .iter()
                .map(|record| record.outcome)
                .collect::<Vec<_>>(),
            ["OK", "ERROR", "TIMEOUT", "CANCEL"]
        );
        assert!(records[0].duration >= Duration::from_millis(90));
        assert_eq!(std::fs::read_to_string(calls).unwrap(), "0\n7\n0\n");
        assert!(
            records
                .iter()
                .all(|record| !record.command.contains("sensitive-output"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn bootstrap_errors_include_kubeconfig_paths_and_recovery_steps() {
        for (script, preferred, expected) in [
            ("printf ''", None, "No contexts in kubeconfig"),
            (
                "printf 'permission denied' >&2; exit 1",
                None,
                "permission denied",
            ),
            (
                "printf 'available-context\\n'",
                Some("missing-context".to_owned()),
                "not in kubeconfig",
            ),
        ] {
            let (_dir, mut backend) = fake_backend(script);
            let config = tempfile::tempdir().unwrap();
            let missing = config.path().join("missing-config");
            backend.kubeconfig = Some(missing.clone());
            let error = backend
                .execute(Request::Bootstrap { preferred })
                .err()
                .unwrap();
            let report = format!("{error:#}");
            assert!(report.contains(expected), "{report}");
            assert!(report.contains(&missing.display().to_string()));
            assert!(report.contains("[not found]"));
            assert!(report.contains("KUBECONFIG does not need to be exported"));
            assert!(report.contains("kube-commander --kubeconfig /path/to/config"));
        }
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
        assert!(matches!(partial.events, Availability::Available { .. }));
        assert_eq!(partial.progress(), (3, 14));
        let Response::Overview(final_snapshot) = reply.response else {
            panic!("Expected overview");
        };
        assert_eq!(final_snapshot.progress(), (14, 14));
    }

    #[cfg(unix)]
    #[test]
    fn overview_cluster_info_uses_selected_context_and_does_not_delay_health_panels() {
        let gate = tempfile::tempdir().unwrap();
        let started = gate.path().join("version-started");
        let release = gate.path().join("release");
        let calls = gate.path().join("calls");
        let script = format!(
            r#"printf '%s\n' "$*" >> '{calls}'
            case "$*" in
                *'config view --minify'*)
                    printf '%s' '{{"contexts":[{{"name":"other","context":{{"cluster":"wrong-cluster"}}}},{{"name":"chosen","context":{{"cluster":"actual-cluster"}}}}]}}' ;;
                *'--raw=/version'*)
                    touch '{started}'
                    while [ ! -f '{release}' ]; do sleep 0.02; done
                    printf '%s' '{{"gitVersion":"v1.35.4-provider.1"}}' ;;
                *) printf '%s' '{{"items":[]}}' ;;
            esac"#,
            calls = calls.display(),
            started = started.display(),
            release = release.display(),
        );
        let (_dir, mut backend) = fake_backend(&script);
        backend.kubeconfig = Some("/selected/config".into());
        let (sender, updates) = tokio::sync::watch::channel(None);
        backend.overview_updates = Some(sender);
        let handle = thread::spawn(move || {
            backend.execute(Request::Overview {
                target: Target {
                    context: "chosen".into(),
                    namespace: Some("apps".into()),
                },
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        let partial = updates.borrow().clone();
        let waiting_for_version = !handle.is_finished();
        std::fs::write(&release, b"continue").unwrap();
        let reply = handle.join().unwrap().unwrap();
        assert!(waiting_for_version);
        let partial =
            partial.expect("Health panels must publish before the version query completes");
        assert_eq!(partial.cluster.name.data().unwrap(), "actual-cluster");
        assert!(partial.cluster.version.is_loading());
        assert!(matches!(partial.nodes, Availability::Available { .. }));
        assert!(matches!(partial.pods, Availability::Available { .. }));
        assert!(matches!(partial.events, Availability::Available { .. }));
        assert!(matches!(partial.live.nodes, Availability::Available { .. }));
        assert!(matches!(partial.live.pods, Availability::Available { .. }));
        assert_eq!(partial.progress(), (13, 14));
        let Response::Overview(snapshot) = reply.response else {
            panic!("Expected Overview");
        };
        assert_eq!(
            snapshot.cluster.version.data().unwrap(),
            "v1.35.4-provider.1"
        );
        let calls = std::fs::read_to_string(calls).unwrap();
        let metadata: Vec<_> = calls
            .lines()
            .filter(|line| line.starts_with("config ") || line.contains("--raw=/version"))
            .collect();
        assert_eq!(metadata.len(), 2);
        assert!(metadata.iter().all(|line| line.contains("--context=chosen")
            && line.contains("--kubeconfig /selected/config")
            && !line.contains("--namespace")
            && !line.contains("--all-namespaces")));
        assert!(!calls.contains("version -o"));
    }

    #[cfg(unix)]
    #[test]
    fn overview_counts_controllers_and_storage_across_pages_and_isolates_failures() {
        let gate = tempfile::tempdir().unwrap();
        let calls = gate.path().join("calls");
        let first = json!({"metadata":{"continue":"next"},"items":[
            {"metadata":{"name":"db"},"spec":{"replicas":3},"status":{"readyReplicas":3}},
            {"metadata":{"name":"queue"},"spec":{"replicas":3},"status":{"readyReplicas":1}}
        ]});
        let second =
            json!({"items":[{"metadata":{"name":"old"},"spec":{"replicas":0},"status":{}}]});
        let jobs = json!({"items":[{"metadata":{"name":"migrate"},"status":{"conditions":[{"type":"Failed","status":"True"}]}}]});
        let claims = json!({"items":[{"metadata":{"name":"data"},"status":{"phase":"Pending"}}]});
        let script = format!(
            r#"printf '%s\n' "$*" >> '{calls}'
            case "$*" in
                *--raw=/apis/apps/v1/namespaces/apps/statefulsets*continue=next*) printf '%s' '{second}' ;;
                *--raw=/apis/apps/v1/namespaces/apps/statefulsets*) printf '%s' '{first}' ;;
                *--raw=/apis/batch/v1/namespaces/apps/jobs*) printf '%s' '{jobs}' ;;
                *--raw=/api/v1/namespaces/apps/persistentvolumeclaims*) printf '%s' '{claims}' ;;
                *--raw=/api/v1/persistentvolumes*) printf 'Forbidden persistentvolumes' >&2; exit 1 ;;
                *) printf '%s' '{{"items":[]}}' ;;
            esac"#,
            calls = calls.display(),
        );
        let (_dir, mut backend) = fake_backend(&script);
        let (sender, updates) = tokio::sync::watch::channel(None);
        backend.overview_updates = Some(sender);
        let reply = backend
            .execute(Request::Overview {
                target: Target {
                    context: "test".into(),
                    namespace: Some("apps".into()),
                },
            })
            .unwrap();
        let Response::Overview(snapshot) = reply.response else {
            panic!("Expected Overview")
        };
        assert_eq!(
            snapshot.statefulsets.data().unwrap(),
            &metrics::ReplicaSummary {
                total: 3,
                ready: 1,
                degraded: 1,
                idle: 1
            }
        );
        assert!(matches!(
            snapshot.statefulsets,
            Availability::Available { .. }
        ));
        assert_eq!(snapshot.daemonsets.data().unwrap().total, 0);
        assert_eq!(snapshot.jobs.data().unwrap().failed, 1);
        assert_eq!(snapshot.volume_claims.data().unwrap().pending, 1);
        assert!(
            snapshot
                .volumes
                .reason()
                .unwrap()
                .contains("Forbidden persistentvolumes")
        );
        assert!(matches!(
            snapshot.deployments,
            Availability::Available { .. }
        ));
        assert_eq!(snapshot.progress(), (14, 14));
        assert!(updates.borrow().is_some());
        let calls = std::fs::read_to_string(calls).unwrap();
        assert!(calls.contains("--raw=/apis/apps/v1/namespaces/apps/daemonsets?"));
        assert!(calls.contains("--raw=/apis/apps/v1/namespaces/apps/replicasets?"));
        assert!(
            calls.contains("--raw=/api/v1/persistentvolumes?"),
            "PersistentVolumes are cluster-scoped and must ignore the namespace"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unavailable_api_server_version_keeps_cluster_identity_and_health_data() {
        let (_dir, backend) = fake_backend(
            r#"case "$*" in
                *'config view --minify'*)
                    printf '%s' '{"contexts":[{"name":"chosen","context":{"cluster":"actual-cluster"}}]}' ;;
                *'--raw=/version'*) printf 'Forbidden version endpoint' >&2; exit 1 ;;
                *) printf '%s' '{"items":[]}' ;;
            esac"#,
        );
        let reply = backend
            .execute(Request::Overview {
                target: Target {
                    context: "chosen".into(),
                    namespace: None,
                },
            })
            .unwrap();
        let Response::Overview(snapshot) = reply.response else {
            panic!("Expected Overview")
        };
        assert_eq!(snapshot.cluster.name.data().unwrap(), "actual-cluster");
        assert!(
            snapshot
                .cluster
                .version
                .reason()
                .unwrap()
                .contains("Forbidden version endpoint")
        );
        assert!(matches!(snapshot.nodes, Availability::Available { .. }));
        assert!(matches!(snapshot.events, Availability::Available { .. }));
        assert_eq!(snapshot.progress(), (14, 14));
    }

    #[cfg(unix)]
    #[test]
    fn api_server_version_requires_a_nonempty_server_git_version() {
        let target = Target {
            context: "chosen".into(),
            namespace: None,
        };
        for output in [
            "{}",
            r#"{"clientVersion":{"gitVersion":"v9.9.9"}}"#,
            r#"{"gitVersion":42}"#,
            r#"{"gitVersion":""}"#,
            r#"{"gitVersion":"v1.2\n3"}"#,
            "not json",
        ] {
            let (_dir, backend) = fake_backend(&format!("printf '%s' '{output}'"));
            assert!(
                backend.server_version(&target).is_err(),
                "Accepted {output}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn overview_events_publish_pages_and_retain_sample_on_late_failure() {
        for fail in [false, true] {
            let gate = tempfile::tempdir().unwrap();
            let started = gate.path().join("events-started");
            let release = gate.path().join("release");
            let event = |index: u8| {
                json!({
                    "metadata":{"namespace":"test","name":format!("event-{index}")},
                    "involvedObject":{"name":format!("pod-{index}")},
                    "reason":"FailedScheduling","message":"pending",
                    "lastTimestamp":format!("2026-01-01T00:00:{index:02}Z")
                })
            };
            let first = json!({"metadata":{"continue":"next"},"items":(0..25).map(event).collect::<Vec<_>>()});
            let second = json!({"items":[event(30)]});
            let finish = if fail {
                "printf '%s' 'event page denied' >&2; exit 1".into()
            } else {
                format!("printf '%s' '{second}'")
            };
            let script = format!(
                r#"case "$*" in
                *continue=next*)
                    touch '{}'
                    while [ ! -f '{}' ]; do sleep 0.02; done
                    {finish} ;;
                *) printf '%s' '{first}' ;;
            esac"#,
                started.display(),
                release.display()
            );
            let (_dir, mut backend) = fake_backend(&script);
            let (sender, updates) = tokio::sync::watch::channel(None);
            backend.overview_updates = Some(sender);
            let handle = thread::spawn(move || {
                let mut overview = Overview::loading();
                backend
                    .overview_events(
                        &Target {
                            context: "test".into(),
                            namespace: None,
                        },
                        &mut overview,
                    )
                    .unwrap();
                (overview, backend.warnings.into_inner())
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !started.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            let partial = updates.borrow().clone();
            let pending = !handle.is_finished();
            std::fs::write(&release, b"continue").unwrap();
            let (overview, warnings) = handle.join().unwrap();
            assert!(pending);
            let partial =
                partial.expect("First event page must be visible while the next is pending");
            assert!(partial.events.is_partial());
            assert_eq!(partial.events.data().unwrap().len(), 20);
            assert_eq!(partial.events.data().unwrap()[0].object, "pod-24");
            assert_eq!(overview.events.data().unwrap().len(), 20);
            if fail {
                assert!(overview.events.is_partial());
                assert_eq!(overview.events.data().unwrap()[0].object, "pod-24");
                assert!(
                    warnings
                        .iter()
                        .any(|warning| warning.contains("completed pages retained"))
                );
            } else {
                assert!(matches!(overview.events, Availability::Available { .. }));
                assert_eq!(overview.events.data().unwrap()[0].object, "pod-30");
                assert!(warnings.is_empty());
            }
        }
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
