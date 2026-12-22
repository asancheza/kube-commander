use std::{collections::VecDeque, sync::mpsc::TryRecvError, time::Instant};

use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    backend::{self, Action, Reply, Request, Response, Target, Worker},
    metrics::{HistoryRange, MetricsSnapshot, Overview},
    model::{Kind, Resource},
};

/// Overview cards that open a resource list, in Left/Right selection order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DashboardCard {
    Nodes,
    Pods,
    Deployments,
    StatefulSets,
    DaemonSets,
    ReplicaSets,
    Jobs,
    VolumeClaims,
    Volumes,
}

impl DashboardCard {
    pub const ALL: [Self; 9] = [
        Self::Nodes,
        Self::Pods,
        Self::Deployments,
        Self::StatefulSets,
        Self::DaemonSets,
        Self::ReplicaSets,
        Self::Jobs,
        Self::VolumeClaims,
        Self::Volumes,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Overview,
    Resources,
    Metrics,
    Repos,
    Events,
    Rbac,
}

#[derive(Clone, Copy)]
pub enum FormAction {
    Events,
    Rbac,
    Sort,
    Diagnostics,
    Export,
}

pub struct Form {
    pub action: FormAction,
    pub title: String,
    pub fields: Vec<(&'static str, String)>,
    pub selected: usize,
    pub error: String,
    pub preview: String,
    pub scroll: u16,
}

pub enum Modal {
    Form(Form),
    /// Live, followed container logs. Dropping it stops kubectl.
    LogStream(Box<crate::logstream::Viewer>),
    Themes {
        selected: usize,
        original: crate::theme::Theme,
    },
    SshConnect {
        context: String,
        resource: Option<Box<Resource>>,
        manual: bool,
        input: String,
        error: String,
    },
    Links {
        items: Vec<crate::links::Entry>,
        tab: crate::links::Tab,
        query: String,
        selected: usize,
        notice: String,
    },
    SshCommand {
        context: String,
        resource: Box<Resource>,
        input: String,
        error: String,
    },
    RepoForm(crate::repos::Form),
    Session {
        editor: crate::sessions::Editor,
    },
    Sessions {
        selected: usize,
    },
    Types {
        items: Vec<crate::custom::Type>,
        selected: usize,
        query: String,
        loading: bool,
        error: String,
    },
    ChangeInput {
        resource: Box<Resource>,
        scale: bool,
        input: String,
        error: String,
    },
    ChangeConfirm {
        resource: Box<Resource>,
        change: crate::operations::Change,
        review: String,
        input: String,
        scroll: u16,
    },
    QuotaEdit {
        resource: Box<Resource>,
        editor: crate::quota::Editor,
    },
    QuotaConfirm {
        resource: Box<Resource>,
        hard: crate::quota::Limits,
        input: String,
        review: String,
        scroll: u16,
    },
    Picker {
        title: String,
        items: Vec<String>,
        selected: usize,
        query: String,
        contexts: bool,
    },
    Confirm {
        action: Action,
        resource: Box<Resource>,
        input: String,
    },
    Text {
        title: String,
        body: String,
        scroll: u16,
    },
    Actions {
        items: Vec<(String, QuickAction)>,
        selected: usize,
    },
    Commands {
        items: Vec<(String, String)>,
        selected: usize,
    },
}

#[derive(Clone, Copy)]
pub enum QuickAction {
    Utility,
    SshCommand,
    RepoAction(crate::repos::Action),
    NetworkFilter(crate::network::Filter),
    Mutate(Action),
    Ssh,
    Logs,
    Exec,
    Forward,
    Quota,
    Namespace,
    Json,
    Browse,
    Scale,
    Suspend(bool),
    Trigger,
    Delete(crate::operations::DeleteKind),
}

pub struct ClipboardNotice {
    pub message: String,
    pub error: bool,
    pub at: Instant,
}

pub struct App {
    pub preferences: crate::preferences::Preferences,
    pub preferences_path: Option<std::path::PathBuf>,
    pub views_path: Option<std::path::PathBuf>,
    pub inspector_percent: u16,
    pub costs: crate::cost::Config,
    pub events_filter: crate::events::Filter,
    pub rbac_subject: crate::rbac::Subject,
    pub diagnostic_preview: Option<Box<crate::diagnostics::Bundle>>,
    pub dashboard_selected: Option<usize>,
    pub theme: crate::theme::Theme,
    pub command_log: crate::command_log::Log,
    pub show_command_log: bool,
    pub links_config: crate::links::Config,
    pub views_config: crate::views::Config,
    browser: Option<crate::links::BrowserWorker>,
    opening_link: bool,
    pub repos: crate::repos::Browser,
    pub repo_details: String,
    pub pending_editor: Option<std::path::PathBuf>,
    pub ssh_config: crate::ssh::Config,
    pub pending_ssh: Option<crate::ssh::Plan>,
    pub terminals: Vec<crate::ssh_terminal::Session>,
    pub terminal_selected: usize,
    pub terminal_focused: bool,
    local_shell_target: Option<Target>,
    pending_local: Option<(Target, serde_json::Value)>,
    pending_session: Option<crate::sessions::Plan>,
    pending_type: Option<crate::custom::Type>,
    discovered_types: Option<(String, Vec<crate::custom::Type>)>,
    ssh_route: Option<(String, crate::ssh::Route, Option<String>)>,
    pub target: Target,
    pub contexts: Vec<String>,
    pub kind: Kind,
    pub view: View,
    pub overview: Option<Box<Overview>>,
    pub metrics: Option<Box<MetricsSnapshot>>,
    pub argo_sources: Vec<crate::argo::Source>,
    pub network_report: String,
    pub network_filter: crate::network::Filter,
    pub history_range: HistoryRange,
    pub metric_group: usize,
    pub metric_chart: usize,
    pub metric_sort_memory: bool,
    pub rows: Vec<Resource>,
    pub rows_partial: bool,
    pub preserving_rows: bool,
    rows_loaded: bool,
    rows_updated: Instant,
    resource_cache: VecDeque<CachedResources>,
    overview_updated: Option<Instant>,
    metrics_updated: Option<Instant>,
    refresh_selection: Option<String>,
    pub selected: usize,
    pub filter: String,
    pub filtering: bool,
    pub modal: Option<Modal>,
    /// A dialog that a reply brought while the live log viewer was open;
    /// it is shown when the viewer closes.
    held_modal: Option<Modal>,
    pub busy: bool,
    pub cancelling: bool,
    pub mutating: bool,
    pub status: String,
    pub warning: String,
    pub failed: bool,
    pub demo: bool,
    pub last_refresh: Instant,
    pub request_started: Instant,
    pub details_scroll: u16,
    pub inspector_focused: bool,
    pub inspector_raw: bool,
    pub inspector_relations: bool,
    pub relations: Option<(String, String, String)>,
    pub custom_type: crate::custom::Type,
    pub should_quit: bool,
    pub tick: usize,
    pub kubeconfig: Option<std::path::PathBuf>,
    pub clipboard_notice: Option<ClipboardNotice>,
    clipboard: Option<crate::clipboard::ClipboardWorker>,
    pending_navigation: Option<KeyEvent>,
    worker: Option<Worker>,
}

impl App {
    pub fn view_key(&self) -> String {
        match self.view {
            View::Metrics => {
                ["metrics/nodes", "metrics/namespaces", "metrics/pods"][self.metric_group].into()
            }
            View::Events => "events".into(),
            View::Rbac => "rbac".into(),
            _ if self.kind == Kind::Custom => format!(
                "{}/{}/{}",
                self.custom_type.group, self.custom_type.version, self.custom_type.plural
            ),
            _ => self.kind.resource().into(),
        }
    }
    pub fn configured_view(&self) -> Option<&crate::views::View> {
        match self.view {
            View::Metrics => self.views_config.metrics(self.metric_group),
            View::Events => self.views_config.named("events"),
            View::Rbac => self.views_config.named("rbac"),
            _ => self.views_config.resource(self.kind, &self.custom_type),
        }
    }
    fn sort_current_rows(&mut self) {
        let identity = self.current().map(|row| row.uid.clone());
        let view = self.configured_view().cloned();
        let key = self.view_key();
        crate::views::sort_resources(
            view.as_ref(),
            &mut self.rows,
            self.preferences.sorts.get(&key),
        );
        if let Some(uid) = identity {
            self.selected = self
                .visible()
                .iter()
                .position(|r| r.uid == uid)
                .unwrap_or(0);
        }
    }
    pub fn save_preferences(&mut self) {
        self.preferences.theme = Some(self.theme);
        self.preferences.views = self.views_config.clone();
        self.preferences.inspector_raw = self.inspector_raw;
        self.preferences.inspector_percent = Some(self.inspector_percent);
        self.preferences.show_command_log = self.show_command_log;
        if let Some(path) = &self.preferences_path
            && let Err(error) = self.preferences.save(path)
        {
            self.warning = format!("{error:#}");
            self.status = "UI changed but preferences could not be saved · ! details".into();
        }
    }
    fn open_form(&mut self, action: FormAction) {
        let fields = match action {
            FormAction::Events => vec![
                (
                    "Type (empty / Normal / Warning)",
                    self.events_filter.event_type.clone().unwrap_or_default(),
                ),
                (
                    "Resource (kind/name substring)",
                    self.events_filter.resource.clone().unwrap_or_default(),
                ),
                (
                    "Reason (substring)",
                    self.events_filter.reason.clone().unwrap_or_default(),
                ),
                (
                    "Since seconds (empty = all)",
                    self.events_filter
                        .since_seconds
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                ),
            ],
            FormAction::Rbac => vec![
                (
                    "Kind (User / Group / ServiceAccount)",
                    self.rbac_subject.kind.clone(),
                ),
                ("Subject name", self.rbac_subject.name.clone()),
                (
                    "Subject namespace (ServiceAccount)",
                    self.rbac_subject.namespace.clone().unwrap_or_default(),
                ),
                (
                    "Groups (comma-separated; never inferred)",
                    self.rbac_subject.groups.join(","),
                ),
            ],
            FormAction::Sort => {
                if !matches!(
                    self.view,
                    View::Resources | View::Events | View::Rbac | View::Metrics
                ) {
                    self.status = "Choose a resource list before configuring column sorting".into();
                    return;
                }
                let sort = self.preferences.sorts.get(&self.view_key()).cloned();
                vec![
                    (
                        "Column header",
                        sort.as_ref().map(|s| s.column.clone()).unwrap_or_else(|| {
                            if self.view == View::Metrics {
                                "CPU cores".into()
                            } else {
                                "NAME".into()
                            }
                        }),
                    ),
                    (
                        "Direction (asc / desc)",
                        if sort.is_some_and(|s| s.descending) {
                            "desc".into()
                        } else {
                            "asc".into()
                        },
                    ),
                ]
            }
            FormAction::Diagnostics => vec![(
                "Selected (comma-separated)",
                "info,overview,resources".into(),
            )],
            FormAction::Export => return,
        };
        let title = match action {
            FormAction::Events => "EVENT FILTERS · namespace: n",
            FormAction::Rbac => "RBAC SUBJECT · RBAC grants only",
            FormAction::Sort => "COLUMN SORT · numeric aware",
            FormAction::Diagnostics => "SELECT DIAGNOSTICS · redacted preview",
            FormAction::Export => "",
        };
        self.modal = Some(Modal::Form(Form {
            action,
            title: title.into(),
            fields,
            selected: 0,
            error: String::new(),
            preview: if matches!(action, FormAction::Diagnostics) {
                "Available: info, overview, resources, events, rbac, config, metrics.\nNo kubeconfig contents or logs are exported. RBAC requires a selected subject.\nReview the redacted preview before writing a new local JSON file.".into()
            } else {
                String::new()
            },
            scroll: 0,
        }));
    }
    fn apply_form(&mut self, form: &Form) -> Result<()> {
        let value = |i: usize| form.fields[i].1.trim();
        let optional = |i| (!value(i).is_empty()).then(|| value(i).to_owned());
        match form.action {
            FormAction::Events => {
                let filter = crate::events::Filter {
                    event_type: optional(0),
                    resource: optional(1),
                    reason: optional(2),
                    since_seconds: optional(3)
                        .map(|s| s.parse())
                        .transpose()
                        .context("Since must be seconds")?,
                };
                filter.validate()?;
                self.events_filter = filter;
                self.refresh();
            }
            FormAction::Rbac => {
                let subject = crate::rbac::Subject {
                    kind: value(0).into(),
                    name: value(1).into(),
                    namespace: optional(2),
                    groups: value(3)
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect(),
                };
                subject.validate()?;
                self.rbac_subject = subject;
                self.refresh();
            }
            FormAction::Sort => {
                ensure!(
                    matches!(value(1), "asc" | "desc"),
                    "Direction must be asc or desc"
                );
                ensure!(
                    self.configured_view()
                        .is_some_and(|v| v.columns.iter().any(|c| c.header() == value(0)))
                        || (if self.view == View::Metrics {
                            crate::views::default_usage_column(value(0))
                        } else {
                            crate::views::default_column(value(0))
                        })
                        .is_some(),
                    "Unknown column header"
                );
                self.preferences.sorts.insert(
                    self.view_key(),
                    crate::views::Sort {
                        column: value(0).into(),
                        descending: value(1) == "desc",
                    },
                );
                self.sort_current_rows();
                self.save_preferences();
            }
            FormAction::Diagnostics => {
                let selected = value(0)
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                self.dispatch(
                    Request::Diagnostics {
                        target: self.target.clone(),
                        selected,
                        kind: if self.kind == Kind::Custom || self.kind == Kind::Network {
                            Kind::Nodes
                        } else {
                            self.kind
                        },
                        subject: (!self.rbac_subject.name.is_empty())
                            .then(|| self.rbac_subject.clone()),
                    },
                    "Collecting selected diagnostics…",
                );
            }
            FormAction::Export => {
                ensure!(value(1) == "EXPORT", "Review preview, then type EXPORT");
                crate::diagnostics::write_bundle(
                    self.diagnostic_preview
                        .as_deref()
                        .context("No diagnostic preview")?,
                    std::path::Path::new(value(0)),
                )?;
                self.status = format!(
                    "Diagnostic bundle saved locally to {} · nothing shared",
                    value(0)
                );
                self.diagnostic_preview = None;
            }
        }
        Ok(())
    }
}

struct CachedResources {
    target: Target,
    kind: Kind,
    rows: Vec<Resource>,
    selected: usize,
    filter: String,
    updated: Instant,
}

impl App {
    pub fn new(worker: Option<Worker>, demo: bool, namespace: Option<String>) -> Self {
        let command_log = worker
            .as_ref()
            .map(|worker| worker.command_log.clone())
            .unwrap_or_default();
        Self {
            preferences: crate::preferences::Preferences::default(),
            preferences_path: None,
            views_path: None,
            inspector_percent: 42,
            costs: crate::cost::Config::default(),
            events_filter: crate::events::Filter::default(),
            rbac_subject: crate::rbac::Subject {
                kind: "User".into(),
                name: if demo { "alice".into() } else { String::new() },
                namespace: None,
                groups: vec![],
            },
            diagnostic_preview: None,
            dashboard_selected: None,
            theme: crate::theme::Theme::default(),
            command_log,
            show_command_log: false,
            links_config: crate::links::Config::default(),
            views_config: crate::views::Config::default(),
            browser: None,
            opening_link: false,
            ssh_config: crate::ssh::Config::default(),
            pending_ssh: None,
            terminals: vec![],
            terminal_selected: 0,
            terminal_focused: false,
            local_shell_target: None,
            pending_local: None,
            pending_session: None,
            pending_type: None,
            discovered_types: None,
            ssh_route: None,
            target: Target {
                context: String::new(),
                namespace,
            },
            contexts: vec![],
            kind: Kind::Nodes,
            view: View::Overview,
            overview: None,
            metrics: None,
            repos: crate::repos::Browser::new(std::path::PathBuf::from(".")),
            repo_details: String::new(),
            pending_editor: None,
            argo_sources: vec![],
            network_report: String::new(),
            network_filter: crate::network::Filter::All,
            history_range: HistoryRange::Hour,
            metric_group: 0,
            metric_chart: 0,
            metric_sort_memory: false,
            rows: vec![],
            rows_partial: false,
            preserving_rows: false,
            rows_loaded: false,
            rows_updated: Instant::now(),
            resource_cache: VecDeque::new(),
            overview_updated: None,
            metrics_updated: None,
            refresh_selection: None,
            selected: 0,
            filter: String::new(),
            filtering: false,
            modal: None,
            held_modal: None,
            busy: false,
            cancelling: false,
            mutating: false,
            status: "Starting…".into(),
            warning: String::new(),
            failed: false,
            demo,
            last_refresh: Instant::now(),
            request_started: Instant::now(),
            details_scroll: 0,
            inspector_focused: false,
            inspector_raw: false,
            inspector_relations: false,
            relations: None,
            custom_type: Self::explorer_types().remove(0),
            should_quit: false,
            tick: 0,
            kubeconfig: None,
            clipboard_notice: None,
            clipboard: None,
            pending_navigation: None,
            worker,
        }
    }

    pub fn start(&mut self, preferred: Option<String>) {
        self.dispatch(Request::Bootstrap { preferred }, "Reading kubeconfig…");
    }

    pub fn kubeconfig_help(&self) -> String {
        if self.demo {
            "OFFLINE DEMO\nNo kubeconfig is loaded and no cluster is contacted.".into()
        } else {
            crate::config::kubeconfig_help(self.kubeconfig.as_deref())
        }
    }

    pub fn visible(&self) -> Vec<&Resource> {
        if self.filter.is_empty() && (self.view != View::Resources || self.kind != Kind::Network) {
            return self.rows.iter().collect();
        }
        let query = self.filter.to_lowercase();
        self.rows
            .iter()
            .filter(|row| {
                (self.view != View::Resources
                    || self.kind != Kind::Network
                    || self.network_filter.matches(row))
                    && format!("{} {} {}", row.identity(), row.status, row.summary)
                        .to_lowercase()
                        .contains(&query)
            })
            .collect()
    }

    pub fn current(&self) -> Option<&Resource> {
        if !matches!(
            self.view,
            View::Resources | View::Repos | View::Events | View::Rbac
        ) {
            return None;
        }
        self.visible().get(self.selected).copied()
    }

    pub fn warning_groups(&self) -> Vec<crate::metrics::WarningGroup> {
        let query = self.filter.to_lowercase();
        self.overview
            .as_ref()
            .and_then(|overview| overview.events.data())
            .map(|events| crate::metrics::warning_groups(events))
            .unwrap_or_default()
            .into_iter()
            .filter(|group| {
                format!("{} {}", group.namespace, group.reason)
                    .to_lowercase()
                    .contains(&query)
            })
            .collect()
    }

    fn selection_len(&self) -> usize {
        match self.view {
            View::Overview => self.warning_groups().len(),
            View::Resources | View::Repos | View::Events | View::Rbac => self.visible().len(),
            View::Metrics => self
                .metrics
                .as_ref()
                .and_then(|m| {
                    if self.metric_group == 0 {
                        m.live.nodes.data()
                    } else {
                        m.live.pods.data()
                    }
                })
                .map_or(0, |rows| {
                    if self.metric_group == 1 {
                        crate::metrics::namespace_usage(rows).len()
                    } else {
                        rows.len()
                    }
                }),
        }
    }

    fn dispatch(&mut self, request: Request, status: &str) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.request_started = Instant::now();
        self.failed = false;
        self.status = status.into();
        if matches!(
            &request,
            Request::Fetch { .. } | Request::Custom { .. } | Request::Network { .. }
        ) {
            self.refresh_selection = self.current().map(|row| row.uid.clone());
            self.preserving_rows = self.rows_loaded && !self.rows_partial;
            self.rows_partial = !self.preserving_rows;
        }
        if matches!(&request, Request::Network { .. }) {
            self.network_report =
                "No complete Network source report for the current read. Press ! for errors or r to reload.".into();
        }
        if matches!(
            &request,
            Request::Fetch {
                kind: Kind::Argo,
                ..
            }
        ) {
            self.argo_sources = crate::argo::TYPES
                .iter()
                .map(|(resource, _)| crate::argo::Source {
                    resource: (*resource).into(),
                    state: crate::argo::State::Loading { count: 0 },
                })
                .collect();
        }
        if matches!(
            &request,
            Request::Mutate { .. } | Request::UpdateQuota { .. } | Request::Change { .. }
        ) {
            self.resource_cache.clear();
            self.rows_loaded = false;
            self.overview = None;
            self.metrics = None;
            self.overview_updated = None;
            self.metrics_updated = None;
        }
        if matches!(&request, Request::Overview { .. }) {
            self.overview_updated = None;
            self.overview = Some(Box::new(Overview::loading()));
        }
        if self.demo {
            self.complete(backend::demo(request));
        } else if let Some(worker) = &self.worker {
            if let Err(error) = worker.send(request) {
                self.complete(Err(error));
            }
        } else {
            self.complete(Err(anyhow::anyhow!("Kubernetes worker is unavailable")));
        }
    }

    pub fn poll(&mut self) {
        let opened: Vec<_> = self
            .browser
            .as_ref()
            .map(|worker| worker.results.try_iter().collect())
            .unwrap_or_default();
        for opened in opened {
            self.opening_link = false;
            let message = match opened.result {
                Ok(()) => format!("Browser launch requested for {}", opened.name),
                Err(error) => {
                    self.warning = format!("Cannot open {}: {error:#}", opened.name);
                    self.warning.clone()
                }
            };
            self.status = message.clone();
            if let Some(Modal::Links { notice, .. }) = &mut self.modal {
                *notice = message;
            }
        }
        self.tick = self.tick.wrapping_add(1);
        let mut finished = vec![];
        for (index, session) in self.terminals.iter_mut().enumerate() {
            let done = match session.poll() {
                Ok(done) => done,
                Err(error) => {
                    if let Some(span) = session.command_span.take() {
                        span.finish(false);
                    }
                    session.error = Some(format!("{error:#}"));
                    false
                }
            };
            if done
                && !matches!(session.origin, crate::ssh_terminal::Origin::Kubernetes(_))
                && !matches!(&session.origin, crate::ssh_terminal::Origin::Ssh(plan) if plan.remote_command.is_some())
            {
                finished.push(index);
            }
        }
        for index in finished.into_iter().rev() {
            self.close_terminal(index);
        }
        let copied: Vec<_> = self
            .clipboard
            .as_ref()
            .map(|worker| worker.results.try_iter().collect())
            .unwrap_or_default();
        for copy in copied {
            match copy.result {
                Ok(()) => {
                    self.notify_clipboard(format!("Copied {} to clipboard", copy.label), false)
                }
                Err(error) => {
                    self.warning = format!("{error:#}");
                    self.notify_clipboard("Clipboard unavailable · ! error details".into(), true);
                }
            }
        }
        let mut pages = Vec::new();
        if self.busy
            && !self.cancelling
            && let Some(worker) = &mut self.worker
        {
            let progress = worker.progress.borrow().clone();
            if !progress.is_empty() {
                self.status = progress;
            }
            pages = worker.resource_pages.try_iter().collect();
            if self.view == View::Overview
                && matches!(worker.overview_updates.has_changed(), Ok(true))
            {
                let update = worker.overview_updates.borrow_and_update().clone();
                if let Some(overview) = update {
                    self.overview = Some(overview);
                    self.selected = self
                        .selected
                        .min(self.warning_groups().len().saturating_sub(1));
                }
            }
        }
        for page in pages {
            self.apply_resource_page(page);
        }
        let result = self
            .worker
            .as_ref()
            .map(|worker| worker.receiver.try_recv());
        match result {
            Some(Ok(reply)) => self.complete(reply),
            Some(Err(TryRecvError::Disconnected)) if self.busy => {
                self.complete(Err(anyhow::anyhow!("Kubernetes worker disconnected")));
            }
            _ => {}
        }
    }

    fn apply_resource_page(&mut self, page: backend::ResourcePage) {
        if self.view != View::Resources
            || self.kind != page.kind
            || self.target.context != page.target.context
            || self.target.namespace != page.target.namespace
        {
            return;
        }
        if let Some((resource, count)) = page.argo_source
            && let Some(source) = self
                .argo_sources
                .iter_mut()
                .find(|source| source.resource == resource)
        {
            source.state = crate::argo::State::Loading { count };
        }
        if self.preserving_rows && !(page.kind == Kind::Network && page.first) {
            return;
        }
        if page.first {
            self.rows.clear();
            self.preserving_rows = false;
        }
        self.rows.extend(page.rows);
        self.rows_partial = true;
        if page.kind == Kind::Network
            && let Some(index) = self
                .refresh_selection
                .as_ref()
                .and_then(|uid| self.visible().iter().position(|row| &row.uid == uid))
        {
            self.selected = index;
        }
        self.selected = self.selected.min(self.visible().len().saturating_sub(1));
    }

    fn notify_clipboard(&mut self, message: String, error: bool) {
        self.clipboard_notice = Some(ClipboardNotice {
            message,
            error,
            at: Instant::now(),
        });
    }

    fn copy_text(&mut self, label: String, text: String) {
        let result = self
            .clipboard
            .get_or_insert_with(crate::clipboard::ClipboardWorker::start)
            .copy(label, text);
        match result {
            Ok(()) => self.notify_clipboard("Copying to clipboard…".into(), false),
            Err(error) => {
                self.warning = format!("{error:#}");
                self.notify_clipboard("Copy failed · ! error details".into(), true);
            }
        }
    }

    /// The live log viewer opens without waiting for the worker, so a reply
    /// can arrive while it is open. Keep the viewer, and hold any dialog the
    /// reply brings until the viewer closes.
    fn complete(&mut self, result: Result<Reply>) {
        let viewer = match self.modal.take() {
            Some(Modal::LogStream(viewer)) => Some(viewer),
            other => {
                self.modal = other;
                None
            }
        };
        self.complete_reply(result);
        if let Some(viewer) = viewer
            && let Some(modal) = self.modal.replace(Modal::LogStream(viewer))
        {
            self.held_modal = Some(modal);
        }
    }

    fn complete_reply(&mut self, result: Result<Reply>) {
        self.busy = false;
        self.preserving_rows = false;
        self.mutating = false;
        self.last_refresh = Instant::now();
        if self.cancelling {
            self.finish_argo_loading("Read cancelled · r retry");
            self.ssh_route = None;
            self.local_shell_target = None;
            if let Some(overview) = &mut self.overview {
                overview.finish_loading("Read cancelled · r retry");
            }
            self.cancelling = false;
            self.failed = false;
            self.status = "Read cancelled · r retry or choose another view".into();
            if let Some(ty) = self.pending_type.take() {
                self.open_type(ty);
                return;
            }
            if let Some(key) = self.pending_navigation.take() {
                self.key(key);
            }
            return;
        }
        match result {
            Err(error) => {
                self.finish_argo_loading(&format!("{error:#}"));
                self.ssh_route = None;
                self.local_shell_target = None;
                if let Some(overview) = &mut self.overview {
                    overview.finish_loading("Request failed · ! error details");
                }
                self.failed = true;
                self.status = "Request failed · r retry · ! error details".into();
                self.warning = format!("{error:#}");
                self.modal = Some(Modal::Text {
                    title: "Request failed".into(),
                    body: self.warning.clone(),
                    scroll: 0,
                });
            }
            Ok(reply) => {
                if !reply.warnings.is_empty() {
                    self.warning = reply.warnings.join("\n");
                }
                match reply.response {
                    Response::Rbac(inventory) => {
                        let mut warnings = reply.warnings;
                        warnings.extend(inventory.warnings);
                        self.warning = warnings.join("\n");
                        self.complete_rows(inventory.rows, false);
                        self.status = "RBAC grants · F subject/groups · ! limitations and missing sources · Enter full rules".into();
                    }
                    Response::Diagnostics(bundle) => {
                        self.diagnostic_preview = Some(bundle.clone());
                        self.modal = Some(Modal::Form(Form {
                            action: FormAction::Export,
                            title: "DIAGNOSTIC PREVIEW · local JSON only".into(),
                            fields: vec![
                                ("New file path", "kube-commander-diagnostics.json".into()),
                                ("Type EXPORT after reviewing", String::new()),
                            ],
                            selected: 0,
                            error: String::new(),
                            preview: serde_json::to_string_pretty(&bundle)
                                .expect("Diagnostic JSON"),
                            scroll: 0,
                        }));
                        self.status = "Redacted preview ready · review before local export · never automatically shared".into();
                    }
                    Response::RepoRows(rows, detail) => {
                        self.complete_rows(rows, false);
                        self.repo_details = detail;
                        self.status = format!(
                            "Repos · {} entries · Enter open · e editor · Space Git actions",
                            self.rows.len()
                        );
                    }
                    Response::RepoEditor(path) => self.pending_editor = Some(path),
                    Response::Network(inventory) => {
                        let partial = inventory.partial;
                        self.network_report = inventory.report;
                        self.complete_rows(inventory.rows, partial);
                        self.failed = partial;
                        if partial {
                            self.warning = self.network_report.clone();
                        }
                        self.status = format!(
                            "Network{} · {} resources · / filter hostname, type or namespace · o trace · i sources",
                            if partial { " PARTIAL" } else { "" },
                            self.rows.len()
                        );
                    }
                    Response::DiscoveredTypes {
                        context,
                        types,
                        error,
                    } => {
                        if context == self.target.context {
                            if error.is_none() {
                                self.discovered_types = Some((context, types));
                            }
                            self.failed = error.is_some();
                            if let Some(error) = &error {
                                self.warning = error.clone();
                            }
                            let catalog = self.explorer_catalog();
                            if let Some(Modal::Types {
                                items,
                                loading,
                                error: notice,
                                selected,
                                query,
                            }) = &mut self.modal
                            {
                                *items = catalog;
                                *loading = false;
                                *notice = error.clone().unwrap_or_default();
                                *selected = (*selected).min(
                                    items
                                        .iter()
                                        .filter(|ty| {
                                            ty.label()
                                                .to_lowercase()
                                                .contains(&query.to_lowercase())
                                        })
                                        .count()
                                        .saturating_sub(1),
                                );
                            }
                            self.status = if error.is_some() {
                                "API discovery failed · built-in types remain available · ! details"
                            } else {
                                "API resource types discovered · search by kind, plural or group"
                            }
                            .into();
                        }
                    }
                    Response::Argo(inventory) => {
                        let partial = inventory.partial();
                        self.argo_sources = inventory.sources;
                        self.complete_rows(inventory.rows, partial);
                        self.failed = partial;
                        self.warning = crate::argo::report(&self.argo_sources);
                        self.status = format!(
                            "Argo{} · {} resources returned · i API discovery / errors · / filter type, sync or phase",
                            if partial { " PARTIAL" } else { "" },
                            self.rows.len()
                        );
                    }
                    Response::Session(plan) => {
                        if plan.target.context == self.target.context && self.terminals.len() < 8 {
                            self.pending_session = Some(*plan);
                        } else {
                            self.terminal_failed(
                                "Session",
                                anyhow::anyhow!("Context changed or terminal limit reached; retry"),
                            );
                        }
                    }
                    Response::Report { title, body } => {
                        self.modal = Some(Modal::Text {
                            title,
                            body,
                            scroll: 0,
                        });
                        self.status = "Report loaded".into();
                    }
                    Response::Relations { context, uid, body } => {
                        self.relations = Some((context, uid, body));
                        self.status = "Relationships loaded · o reload · v describe/JSON".into();
                    }
                    Response::LocalShell(context) => match self.local_shell_target.take() {
                        Some(target) if target == self.target => {
                            self.pending_local = Some((target, context));
                        }
                        _ => self.terminal_failed(
                            "Local shell",
                            anyhow::anyhow!("Context changed while preparing local shell; retry"),
                        ),
                    },
                    Response::SshNode(resource) => {
                        let result = (|| {
                            let (context, route, command) =
                                self.ssh_route.take().context("No pending SSH route")?;
                            ensure!(
                                context == self.target.context,
                                "SSH context changed; retry from Nodes"
                            );
                            match command {
                                Some(command) => {
                                    crate::ssh::Plan::remote(context, &resource, route, command)
                                }
                                None => crate::ssh::Plan::new(context, &resource, route),
                            }
                        })();
                        match result {
                            Ok(plan) => {
                                self.pending_ssh = Some(plan);
                                self.status = "Opening embedded SSH terminal…".into();
                            }
                            Err(error) => self.terminal_failed("SSH", error),
                        }
                    }
                    Response::Bootstrap { contexts, current } => {
                        self.contexts = contexts;
                        self.target.context = current;
                        if self.target.context.is_empty() {
                            self.modal = Some(Modal::Picker {
                                title: "Choose a context before connecting".into(),
                                items: self.contexts.clone(),
                                selected: 0,
                                query: String::new(),
                                contexts: true,
                            });
                            self.status = "Choose a context · no cluster has been contacted".into();
                        } else {
                            self.refresh();
                        }
                    }
                    Response::Rows(rows) => {
                        self.complete_rows(rows, false);
                        self.status = format!("{} resources · refreshed", self.rows.len());
                    }
                    Response::Overview(overview) => {
                        self.overview = Some(overview);
                        self.overview_updated = Some(Instant::now());
                        self.selected = self.selected.min(self.selection_len().saturating_sub(1));
                        self.status = "Overview refreshed · Kubernetes + Metrics Server · partial failures are shown per section".into();
                    }
                    Response::Metrics(metrics) => {
                        self.metrics = Some(metrics);
                        self.metrics_updated = Some(Instant::now());
                        self.status = "Metrics refreshed · t grouping · s CPU/RAM sort · h history range · [ ] chart".into();
                    }
                    Response::Namespaces(namespaces) => {
                        let mut items = vec!["* All namespaces".into()];
                        items.extend(namespaces);
                        self.modal = Some(Modal::Picker {
                            title: "Namespace".into(),
                            items,
                            selected: 0,
                            query: String::new(),
                            contexts: false,
                        });
                        self.status = "Choose a namespace".into();
                    }
                    Response::Text(body) => {
                        self.modal = Some(Modal::Text {
                            title: "Pod logs · snapshot · all containers".into(),
                            body,
                            scroll: 0,
                        });
                        self.status = "Logs loaded · l to reload after closing".into();
                    }
                    Response::Mutated(body) => {
                        self.modal = Some(Modal::Text {
                            title: "Command completed · inspect the refreshed state".into(),
                            body,
                            scroll: 0,
                        });
                        let warnings = self.warning.clone();
                        self.refresh();
                        self.warning = warnings;
                    }
                }
            }
        }
    }

    pub fn open_repos(&mut self) {
        if self.busy {
            return;
        }
        self.cache_current_resources();
        self.view = View::Repos;
        self.rows.clear();
        self.rows_loaded = false;
        self.rows_partial = false;
        self.selected = 0;
        self.filter.clear();
        self.inspector_focused = false;
        self.refresh();
    }

    fn dispatch_repo(&mut self, op: crate::repos::Op) {
        self.dispatch(
            Request::Repos {
                browser: Box::new(self.repos.clone()),
                op: Box::new(op),
            },
            "Reading repository...",
        );
    }

    pub fn editor_finished(&mut self, result: Result<()>) {
        match result {
            Ok(()) => self.refresh(),
            Err(error) => self.terminal_failed("External editor", error),
        }
    }

    fn repo_form(&mut self, action: crate::repos::Action) {
        let file = self
            .current()
            .and_then(|row| row.raw["relative"].as_str())
            .map(std::path::PathBuf::from);
        match crate::repos::Form::new(self.repos.clone(), action, file.as_deref()) {
            Ok(form) => self.modal = Some(Modal::RepoForm(form)),
            Err(error) => self.terminal_failed("Repository action", error),
        }
    }

    fn repo_key(&mut self, key: KeyEvent) -> bool {
        let operation = match key.code {
            KeyCode::Enter => {
                if self.busy {
                    return true;
                }
                if let Some(row) = self.current().cloned() {
                    if row.raw["directory"] == true {
                        match self.repos.open(&row) {
                            Ok(()) => {
                                self.selected = 0;
                                self.filter.clear();
                                self.refresh();
                            }
                            Err(error) => self.terminal_failed("Open directory", error),
                        }
                    } else if let Some(relative) = row.raw["relative"].as_str() {
                        self.dispatch_repo(crate::repos::Op::Read(relative.into()));
                    }
                }
                return true;
            }
            KeyCode::Backspace => {
                if !self.busy {
                    match self.repos.up() {
                        Ok(()) => {
                            self.selected = 0;
                            self.filter.clear();
                            self.refresh();
                        }
                        Err(error) => self.terminal_failed("Parent directory", error),
                    }
                }
                return true;
            }
            KeyCode::Char('e') => {
                if !self.busy
                    && let Some(relative) =
                        self.current().and_then(|row| row.raw["relative"].as_str())
                {
                    self.dispatch_repo(crate::repos::Op::Edit(relative.into()));
                }
                return true;
            }
            KeyCode::Char('d') => Some(crate::repos::Op::Diff),
            KeyCode::Char('i') => {
                self.modal = Some(Modal::Text {
                    title: "Repository status".into(),
                    body: self.repo_details.clone(),
                    scroll: 0,
                });
                return true;
            }
            KeyCode::Char(' ') | KeyCode::F(2) => {
                if !self.busy {
                    self.modal = Some(Modal::Actions {
                        items: [
                            crate::repos::Action::NewFile,
                            crate::repos::Action::Stage,
                            crate::repos::Action::Branch,
                            crate::repos::Action::Commit,
                            crate::repos::Action::Push,
                            crate::repos::Action::PullRequest,
                        ]
                        .into_iter()
                        .map(|action| (action.label().into(), QuickAction::RepoAction(action)))
                        .collect(),
                        selected: 0,
                    });
                }
                return true;
            }
            _ => return false,
        };
        if !self.busy
            && let Some(op) = operation
        {
            self.dispatch_repo(op);
        }
        true
    }

    pub fn refresh(&mut self) {
        if self.busy {
            return;
        }
        if self.view == View::Repos {
            self.dispatch_repo(crate::repos::Op::Browse);
            return;
        }
        if self.target.context.is_empty() {
            self.start(None);
        } else {
            let request = match self.view {
                View::Events => Request::Events {
                    target: self.target.clone(),
                    filter: self.events_filter.clone(),
                },
                View::Rbac => Request::Rbac {
                    target: self.target.clone(),
                    subject: self.rbac_subject.clone(),
                },
                View::Overview => Request::Overview {
                    target: self.target.clone(),
                },
                View::Metrics => Request::Metrics {
                    target: self.target.clone(),
                    range: self.history_range,
                },
                View::Resources if self.kind == Kind::Custom => Request::Custom {
                    target: self.target.clone(),
                    resource_type: self.custom_type.clone(),
                },
                View::Resources if self.kind == Kind::Network => Request::Network {
                    target: self.target.clone(),
                },
                View::Resources => Request::Fetch {
                    target: self.target.clone(),
                    kind: self.kind,
                },
                View::Repos => unreachable!("Repository requests do not require a context"),
            };
            self.dispatch(request, "Refreshing resources…");
        }
    }

    fn finish_argo_loading(&mut self, reason: &str) {
        for source in &mut self.argo_sources {
            if let crate::argo::State::Loading { count } = source.state {
                source.state = crate::argo::State::Unavailable {
                    reason: reason.into(),
                    loaded: count,
                };
            }
        }
    }

    fn complete_rows(&mut self, rows: Vec<Resource>, partial: bool) {
        let identity = self
            .refresh_selection
            .take()
            .or_else(|| self.current().map(|resource| resource.uid.clone()));
        self.rows = rows;
        if self.view == View::Resources && self.kind == Kind::Nodes {
            self.costs.apply(&mut self.rows);
        }
        self.sort_current_rows();
        self.rows_partial = partial;
        self.rows_loaded = !partial;
        self.rows_updated = Instant::now();
        self.selected = identity
            .and_then(|uid| self.visible().iter().position(|row| row.uid == uid))
            .unwrap_or(self.selected)
            .min(self.visible().len().saturating_sub(1));
    }

    pub fn dashboard_card(&self) -> Option<DashboardCard> {
        DashboardCard::ALL.get(self.dashboard_selected?).copied()
    }

    /// Open the resource list behind an Overview card in the current scope.
    fn open_dashboard_card(&mut self, card: DashboardCard) {
        let plural = match card {
            DashboardCard::Nodes => return self.switch_kind(Kind::Nodes),
            DashboardCard::Pods => return self.switch_kind(Kind::Pods),
            DashboardCard::Deployments => return self.switch_kind(Kind::Deployments),
            DashboardCard::StatefulSets => "statefulsets",
            DashboardCard::DaemonSets => "daemonsets",
            DashboardCard::ReplicaSets => "replicasets",
            DashboardCard::Jobs => "jobs",
            DashboardCard::VolumeClaims => "persistentvolumeclaims",
            DashboardCard::Volumes => "persistentvolumes",
        };
        let resource_type = Self::explorer_types()
            .into_iter()
            .find(|ty| ty.plural == plural)
            .expect("Every dashboard card has a built-in explorer type");
        self.open_type(resource_type);
    }

    fn switch_kind(&mut self, kind: Kind) {
        if self.busy || (self.kind == kind && self.view == View::Resources) {
            return;
        }
        self.cache_current_resources();
        self.kind = kind;
        self.view = View::Resources;
        self.rows.clear();
        self.rows_loaded = false;
        self.rows_partial = false;
        self.selected = 0;
        self.details_scroll = 0;
        self.inspector_focused = false;
        self.filter.clear();
        if !self.restore_resource_cache() {
            self.refresh();
        }
    }

    fn cache_current_resources(&mut self) {
        if self.view != View::Resources
            || !self.rows_loaded
            || self.rows_partial
            || matches!(self.kind, Kind::Argo | Kind::Custom | Kind::Network)
        {
            return;
        }
        self.resource_cache.push_back(CachedResources {
            target: self.target.clone(),
            kind: self.kind,
            rows: std::mem::take(&mut self.rows),
            selected: self.selected,
            filter: self.filter.clone(),
            updated: self.rows_updated,
        });
        while self.resource_cache.len() > 4 {
            self.resource_cache.pop_front();
        }
        self.rows_loaded = false;
    }

    fn restore_resource_cache(&mut self) -> bool {
        let Some(index) = self.resource_cache.iter().position(|cached| {
            cached.kind == self.kind
                && cached.target.context == self.target.context
                && cached.target.namespace == self.target.namespace
        }) else {
            return false;
        };
        let cached = self
            .resource_cache
            .remove(index)
            .expect("Cached resource index");
        self.rows = cached.rows;
        self.selected = cached.selected;
        self.filter = cached.filter;
        self.rows_updated = cached.updated;
        self.last_refresh = cached.updated;
        self.rows_loaded = true;
        self.rows_partial = false;
        self.failed = false;
        self.status = format!(
            "Cached {} · {}s old · r refresh",
            self.kind.resource(),
            cached.updated.elapsed().as_secs()
        );
        true
    }

    pub fn tab_index(&self) -> usize {
        match self.view {
            View::Events => 11,
            View::Rbac => 12,
            View::Overview => 0,
            View::Resources if self.kind == Kind::ResourceQuotas => 6,
            View::Resources if self.kind == Kind::Argo => 7,
            View::Resources if self.kind == Kind::Custom => 8,
            View::Resources if self.kind == Kind::Network => 9,
            View::Resources => self.kind.index() + 1,
            View::Metrics => 5,
            View::Repos => 10,
        }
    }

    fn select_tab(&mut self, index: usize) {
        if index == 11 || index == 12 {
            if self.busy {
                return;
            }
            self.cache_current_resources();
            self.view = if index == 11 {
                View::Events
            } else {
                View::Rbac
            };
            self.kind = Kind::Custom;
            self.custom_type = crate::custom::Type {
                group: if index == 11 {
                    String::new()
                } else {
                    "rbac.authorization.k8s.io".into()
                },
                version: "v1".into(),
                plural: if index == 11 {
                    "events".into()
                } else {
                    "rolebindings".into()
                },
                kind: if index == 11 {
                    "Event".into()
                } else {
                    "RBACGrant".into()
                },
                namespaced: true,
            };
            self.rows.clear();
            self.rows_loaded = false;
            self.selected = 0;
            self.filter.clear();
            self.inspector_focused = false;
            self.details_scroll = 0;
            if index == 12 && self.rbac_subject.name.is_empty() {
                self.open_form(FormAction::Rbac);
            } else {
                self.refresh();
            }
            return;
        }
        if index == 10 {
            self.open_repos();
            return;
        }
        if index == 9 {
            self.switch_kind(Kind::Network);
            return;
        }
        if index == 8 {
            if self.view != View::Resources || self.kind != Kind::Custom {
                self.cache_current_resources();
                self.kind = Kind::Custom;
                self.view = View::Resources;
                self.rows.clear();
                self.rows_loaded = false;
                self.rows_partial = false;
                self.selected = 0;
                self.filter.clear();
                self.open_catalog();
            }
            return;
        }
        if index == 7 {
            self.switch_kind(Kind::Argo);
            return;
        }
        if index == 6 {
            self.switch_kind(Kind::ResourceQuotas);
            return;
        }
        if (1..=4).contains(&index) {
            self.switch_kind(Kind::ALL[index - 1]);
            return;
        }
        let view = if index == 0 {
            View::Overview
        } else {
            View::Metrics
        };
        if self.busy || self.view == view {
            return;
        }
        self.cache_current_resources();
        self.view = view;
        self.inspector_focused = false;
        self.selected = 0;
        self.filter.clear();
        self.details_scroll = 0;
        let updated = if view == View::Overview {
            self.overview_updated
        } else {
            self.metrics_updated
        };
        if let Some(updated) = updated {
            self.last_refresh = updated;
            self.failed = false;
            self.status = format!(
                "Cached snapshot · {}s old · r refresh",
                updated.elapsed().as_secs()
            );
        } else {
            self.refresh();
        }
    }

    fn select_namespace(&mut self, namespace: Option<String>) {
        if matches!(self.view, View::Events | View::Rbac) {
            self.target.namespace = namespace;
            self.rows.clear();
            self.selected = 0;
            self.refresh();
            return;
        }
        self.cache_current_resources();
        self.target.namespace = namespace;
        self.overview = None;
        self.metrics = None;
        self.overview_updated = None;
        self.metrics_updated = None;
        self.rows.clear();
        self.rows_loaded = false;
        self.rows_partial = false;
        self.selected = 0;
        if self.kind != Kind::Network || self.view != View::Resources {
            self.filter.clear();
            self.kind = Kind::Pods;
        }
        self.view = View::Resources;
        if !self.restore_resource_cache() {
            self.refresh();
        }
    }

    fn action(&mut self, action: Action) {
        if self.busy {
            return;
        }
        if self.demo {
            self.status = "DEMO · mutations disabled · no cluster is connected".into();
            return;
        }
        let valid = matches!(
            (self.kind, action),
            (
                Kind::Nodes,
                Action::Cordon | Action::Uncordon | Action::Drain
            ) | (Kind::Deployments, Action::Restart)
        );
        if valid && let Some(resource) = self.current().cloned() {
            self.modal = Some(Modal::Confirm {
                action,
                resource: Box::new(resource),
                input: String::new(),
            });
        }
    }

    fn logs(&mut self) {
        if let Some(resource) = self.current().cloned()
            && resource.raw["kind"] == "Pod"
        {
            // A live stream runs beside the request worker, so it needs no idle worker.
            match crate::logstream::Viewer::open(
                &self.target,
                resource,
                self.demo,
                self.kubeconfig.clone(),
                self.command_log.clone(),
            ) {
                Ok(viewer) => {
                    self.modal = Some(Modal::LogStream(Box::new(viewer)));
                    self.status =
                        "Live logs · Space pause · f filter · / search · c container · Esc close"
                            .into();
                }
                Err(error) => {
                    self.modal = Some(Modal::Text {
                        title: "Live logs unavailable".into(),
                        body: format!("{error:#}"),
                        scroll: 0,
                    });
                }
            }
            return;
        }
        if !self.busy
            && let Some(resource) = self.current().cloned()
            && matches!(resource.raw["kind"].as_str(), Some("Job"))
        {
            let request = if resource.raw["kind"] == "Job" {
                Request::JobLogs {
                    target: self.target.clone(),
                    resource,
                }
            } else {
                Request::Logs {
                    target: self.target.clone(),
                    resource,
                }
            };
            self.dispatch(request, "Loading logs…");
        }
    }

    fn start_ssh(&mut self) {
        if self.demo {
            self.status = "DEMO · SSH disabled · no server will be contacted".into();
            return;
        }
        if self.target.context.is_empty() || self.terminals.len() >= 8 || self.mutating {
            self.terminal_failed("SSH", anyhow::anyhow!(
                "Select a live context and wait for any mutation to finish. At most 8 terminal tabs may be open."
            ));
            return;
        }
        let resource = self.current().cloned().map(Box::new);
        self.modal = Some(Modal::SshConnect {
            context: self.target.context.clone(),
            manual: resource.is_none(),
            resource,
            input: String::new(),
            error: String::new(),
        });
    }

    fn open_links(&mut self) {
        match self.links_config.for_context(&self.target.context) {
            Ok(mut items) => {
                let mut notes = Vec::new();
                if self.view == View::Resources && self.kind == Kind::Network {
                    let (discovered, skipped) = crate::links::from_httpproxies(&self.rows);
                    let mut urls = items
                        .iter()
                        .filter(|link| crate::links::Tab::Cluster.contains(link))
                        .map(|link| link.url.clone())
                        .collect::<std::collections::BTreeSet<_>>();
                    items.extend(
                        discovered
                            .into_iter()
                            .filter(|link| urls.insert(link.url.clone())),
                    );
                    notes.push(if self.rows_partial || self.busy {
                        "HTTPProxy links from loaded rows only (PARTIAL); reopen L after more pages arrive."
                    } else {
                        "HTTPProxy links from loaded Network rows; hostname configuration is not a reachability check."
                    }.to_owned());
                    if skipped > 0 {
                        notes.push(format!("{skipped} HTTPProxy hosts skipped: wildcard, missing, or invalid hostname."));
                    }
                }
                if let Some(url) = self
                    .metrics
                    .as_ref()
                    .and_then(|metrics| metrics.history.grafana_url.as_ref())
                    && !items
                        .iter()
                        .any(|link| crate::links::Tab::Cluster.contains(link) && link.url == *url)
                {
                    items.push(crate::links::Entry {
                        name: "Grafana".into(),
                        url: url.clone(),
                        scope: "CLUSTER",
                    });
                }
                self.modal = Some(Modal::Links {
                    tab: if self.view == View::Resources && self.kind == Kind::Network {
                        crate::links::Tab::Cluster
                    } else {
                        crate::links::Tab::ALL
                            .into_iter()
                            .find(|tab| items.iter().any(|link| tab.contains(link)))
                            .unwrap_or(crate::links::Tab::Personal)
                    },
                    items,
                    query: String::new(),
                    selected: 0,
                    notice: {
                        if self.opening_link {
                            notes.push("Browser launch in progress…".into());
                        }
                        notes.join(" ")
                    },
                });
            }
            Err(error) => self.terminal_failed("Links", error),
        }
    }

    fn open_ssh_command(&mut self) {
        if self.busy || self.demo || self.terminals.len() >= 8 || self.target.context.is_empty() {
            self.terminal_failed("SSH command", anyhow::anyhow!(
                "Select a live context and wait for the current request. SSH commands are disabled in demo mode. At most 8 terminal tabs may be open."
            ));
            return;
        }
        if let Some(resource) = self.current().cloned() {
            self.modal = Some(Modal::SshCommand {
                context: self.target.context.clone(),
                resource: Box::new(resource),
                input: String::new(),
                error: String::new(),
            });
        }
    }

    fn start_ssh_command(&mut self, resource: Option<Resource>, command: Option<String>) {
        if self.kind != Kind::Nodes || self.view != View::Resources {
            return;
        }
        if self.terminals.len() >= 8 {
            self.modal = Some(Modal::Text {title:"Terminal limit reached".into(),body:"At most 8 terminal tabs may be open. Focus a terminal with F7 and close a tab with Ctrl+] before connecting.".into(),scroll:0});
            return;
        }
        if self.busy {
            self.modal = Some(Modal::Text {
                title: "SSH · wait for the current request".into(),
                body: if self.mutating {
                    "A cluster change is in progress. Wait for it to finish; mutations cannot be cancelled."
                } else {
                    "A Kubernetes read is still in progress. Close this message and wait, or press Esc again to cancel the read. Then press s to connect."
                }.into(),
                scroll: 0,
            });
            return;
        }
        if self.demo {
            self.status = "DEMO · SSH disabled · no server will be contacted".into();
            return;
        }
        let Some(resource) = resource.or_else(|| self.current().cloned()) else {
            return;
        };
        match self.ssh_config.route(&self.target.context) {
            Ok(route) => {
                self.ssh_route = Some((self.target.context.clone(), route, command));
                self.dispatch(
                    Request::SshNode {
                        target: self.target.clone(),
                        resource,
                    },
                    "Checking node identity before SSH…",
                );
            }
            Err(error) => self.terminal_failed("SSH", error),
        }
    }

    fn terminal_failed(&mut self, label: &str, error: anyhow::Error) {
        self.warning = format!("{error:#}");
        self.status = format!("{label} failed · ! error details");
        self.modal = Some(Modal::Text {
            title: format!("{label} unavailable"),
            body: self.warning.clone(),
            scroll: 0,
        });
    }

    fn finish_terminal(&mut self) {
        self.resource_cache.clear();
        self.overview_updated = None;
        self.metrics_updated = None;
        self.last_refresh = Instant::now();
        if self.modal.is_none() {
            self.refresh();
        }
    }

    pub fn terminal(&self) -> Option<&crate::ssh_terminal::Session> {
        self.terminals.get(self.terminal_selected)
    }

    fn explorer_types() -> Vec<crate::custom::Type> {
        [
            (
                "apiextensions.k8s.io",
                "v1",
                "customresourcedefinitions",
                "CustomResourceDefinition",
                false,
            ),
            ("apps", "v1", "statefulsets", "StatefulSet", true),
            ("apps", "v1", "daemonsets", "DaemonSet", true),
            ("apps", "v1", "replicasets", "ReplicaSet", true),
            ("batch", "v1", "jobs", "Job", true),
            ("batch", "v1", "cronjobs", "CronJob", true),
            ("", "v1", "services", "Service", true),
            (
                "",
                "v1",
                "persistentvolumeclaims",
                "PersistentVolumeClaim",
                true,
            ),
            ("", "v1", "persistentvolumes", "PersistentVolume", false),
            (
                "storage.k8s.io",
                "v1",
                "storageclasses",
                "StorageClass",
                false,
            ),
        ]
        .into_iter()
        .map(
            |(group, version, plural, kind, namespaced)| crate::custom::Type {
                group: group.into(),
                version: version.into(),
                plural: plural.into(),
                kind: kind.into(),
                namespaced,
            },
        )
        .collect()
    }

    fn open_type(&mut self, resource_type: crate::custom::Type) {
        if self.busy {
            if !self.mutating {
                self.pending_type = Some(resource_type);
                if let Some(worker) = &self.worker {
                    worker.cancel_read();
                }
                self.cancelling = true;
                self.status = "Opening selected resource type · cancelling discovery…".into();
            }
            return;
        }
        self.cache_current_resources();
        self.custom_type = resource_type;
        self.kind = Kind::Custom;
        self.view = View::Resources;
        self.rows.clear();
        self.rows_loaded = false;
        self.rows_partial = false;
        self.selected = 0;
        self.filter.clear();
        self.details_scroll = 0;
        self.refresh();
    }

    fn explorer_catalog(&self) -> Vec<crate::custom::Type> {
        let mut items = Self::explorer_types();
        if let Some((context, types)) = &self.discovered_types
            && context == &self.target.context
        {
            for ty in types {
                if ty.group.is_empty() && ty.kind == "Secret" {
                    continue;
                }
                if !items
                    .iter()
                    .any(|item| item.group == ty.group && item.plural == ty.plural)
                {
                    items.push(ty.clone());
                }
            }
        }
        items
    }

    fn open_catalog(&mut self) {
        if self.busy {
            return;
        }
        self.modal = Some(Modal::Types {
            items: self.explorer_catalog(),
            selected: 0,
            query: String::new(),
            loading: true,
            error: String::new(),
        });
        self.dispatch(
            Request::DiscoverTypes {
                target: self.target.clone(),
            },
            "Discovering API resource types…",
        );
    }

    fn browse_custom(&mut self) {
        if let Some(resource) = self.current().cloned() {
            match crate::custom::definitions(serde_json::json!({"items":[resource.raw]})).and_then(
                |types| {
                    types
                        .into_iter()
                        .next()
                        .context("No served version is available")
                },
            ) {
                Ok(resource_type) => self.open_type(resource_type),
                Err(error) => self.terminal_failed("Custom resource browser", error),
            }
        }
    }

    fn open_session(&mut self, exec: bool) {
        if self.busy || self.terminals.len() >= 8 || self.demo || self.target.context.is_empty() {
            self.terminal_failed("Kubernetes session", anyhow::anyhow!(
                "Select a live context and wait for the current request. Sessions are disabled in demo mode. At most 8 tabs may be open."));
            return;
        }
        let pod = self
            .current()
            .filter(|resource| resource.raw["kind"] == "Pod");
        match crate::sessions::Editor::new(&self.target, pod, exec) {
            Ok(mut editor) => {
                if !exec
                    && let Some(resource) = self
                        .current()
                        .filter(|resource| resource.raw["kind"] == "Service")
                {
                    editor.fields[0].value = resource.namespace.clone().unwrap_or_default();
                    editor.fields[1].value = format!("service/{}", resource.name);
                    if let Some(port) = resource
                        .raw
                        .pointer("/spec/ports/0/port")
                        .and_then(serde_json::Value::as_u64)
                    {
                        editor.fields[3].value = port.to_string();
                    }
                }
                self.modal = Some(Modal::Session { editor });
            }
            Err(error) => self.terminal_failed("Kubernetes session", error),
        }
    }

    fn open_utility(&mut self) {
        if self.busy || self.demo || self.terminals.len() >= 8 || self.target.context.is_empty() {
            self.terminal_failed("Utility pod", anyhow::anyhow!(
                "Choose a live context and wait for the current request. Demo mode cannot create pods; at most 8 terminal tabs may be open."
            ));
            return;
        }
        let mut target = self.target.clone();
        if self.kind == Kind::Namespaces && self.view == View::Resources {
            target.namespace = self.current().map(|namespace| namespace.name.clone());
        } else if let Some(namespace) = self
            .current()
            .and_then(|resource| resource.namespace.clone())
        {
            target.namespace = Some(namespace);
        }
        match crate::sessions::Editor::utility(&target) {
            Ok(editor) => self.modal = Some(Modal::Session { editor }),
            Err(error) => self.terminal_failed("Utility pod", error),
        }
    }

    fn change_input(&mut self, scale: bool) {
        if let Some(resource) = self.current().cloned() {
            let input = if scale {
                resource.raw["spec"]["replicas"]
                    .as_u64()
                    .unwrap_or(1)
                    .to_string()
            } else {
                let seconds = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |time| time.as_secs());
                format!(
                    "{}-manual-{seconds}",
                    resource
                        .name
                        .chars()
                        .take(35)
                        .collect::<String>()
                        .trim_end_matches('-')
                )
            };
            self.modal = Some(Modal::ChangeInput {
                resource: Box::new(resource),
                scale,
                input,
                error: String::new(),
            });
        }
    }

    fn review_change(&mut self, resource: Box<Resource>, change: crate::operations::Change) {
        match crate::operations::review(&self.target, &resource, &change) {
            Ok(review) => {
                self.modal = Some(Modal::ChangeConfirm {
                    resource,
                    change,
                    review,
                    input: String::new(),
                    scroll: 0,
                })
            }
            Err(error) => self.terminal_failed("Workload change", error),
        }
    }

    fn start_local_shell(&mut self) {
        if self.busy || self.terminals.len() >= 8 || self.demo || self.target.context.is_empty() {
            self.modal = Some(Modal::Text { title:"Local shell unavailable".into(), body:"Select a live context and wait for the current request to finish. Local shells are disabled in demo mode. At most 8 terminal tabs may be open.".into(), scroll:0 });
            return;
        }
        self.local_shell_target = Some(self.target.clone());
        self.dispatch(
            Request::LocalShell {
                target: self.target.clone(),
            },
            "Preparing private context for local shell…",
        );
    }

    pub fn prepare_terminals(&mut self, cols: u16, rows: u16) {
        if let Some(plan) = self.pending_session.take() {
            let args = match plan.args() {
                Ok(args) => args,
                Err(error) => {
                    self.terminal_failed("Kubernetes session", error);
                    return;
                }
            };
            let span = self
                .command_log
                .start(std::process::Command::new("kubectl").args(args));
            match crate::ssh_terminal::Session::kubernetes(
                plan,
                self.kubeconfig.as_deref(),
                cols,
                rows,
            ) {
                Ok(mut session) => {
                    session.command_span = Some(span);
                    self.status = session.origin.title();
                    self.terminals.push(session);
                    self.terminal_selected = self.terminals.len() - 1;
                    self.terminal_focused = true;
                }
                Err(error) => {
                    span.finish(false);
                    self.terminal_failed("Kubernetes session", error);
                }
            }
        }
        if let Some(plan) = self.pending_ssh.take() {
            self.status = format!("SSH · {}", plan.preview());
            let span = self
                .command_log
                .start_description("ssh [PTY session; route and remote command omitted]".into());
            match crate::ssh_terminal::Session::start(plan, cols, rows) {
                Ok(mut session) => {
                    session.command_span = Some(span);
                    self.terminals.push(session);
                    self.terminal_selected = self.terminals.len() - 1;
                    self.terminal_focused = true;
                }
                Err(error) => {
                    span.finish(false);
                    self.terminal_failed("SSH", error);
                }
            }
        }
        if let Some((target, context)) = self.pending_local.take() {
            let span = self
                .command_log
                .start_description("local shell [PTY session; input not recorded]".into());
            match crate::ssh_terminal::Session::local(
                target,
                context,
                self.kubeconfig.as_deref(),
                cols,
                rows,
            ) {
                Ok(mut session) => {
                    session.command_span = Some(span);
                    self.terminals.push(session);
                    self.terminal_selected = self.terminals.len() - 1;
                    self.terminal_focused = true;
                    self.status =
                        "Local shell ready · commands run with your local permissions".into();
                }
                Err(error) => {
                    span.finish(false);
                    self.terminal_failed("Local shell", error);
                }
            }
        }
        for session in &mut self.terminals {
            if let Err(error) = session.resize(cols, rows) {
                session.error = Some(format!("{error:#}"));
            }
        }
    }

    fn close_terminal(&mut self, index: usize) {
        if let Some(session) = self.terminals.get_mut(index)
            && let Err(error) = session.shutdown()
        {
            session.error = Some(format!("{error:#}"));
            return;
        }
        if index < self.terminals.len() {
            self.terminals.remove(index);
            if self.terminal_selected > index {
                self.terminal_selected -= 1;
            }
            self.terminal_selected = self
                .terminal_selected
                .min(self.terminals.len().saturating_sub(1));
        }
        if self.terminals.is_empty() {
            self.terminal_focused = false;
        }
        self.finish_terminal();
    }

    fn edit_quota(&mut self) {
        if self.busy || self.view != View::Resources || self.kind != Kind::ResourceQuotas {
            return;
        }
        if let Some(resource) = self.current().cloned() {
            match crate::quota::Editor::new(&resource) {
                Ok(editor) => {
                    self.modal = Some(Modal::QuotaEdit {
                        resource: Box::new(resource),
                        editor,
                    })
                }
                Err(error) => {
                    self.warning = format!("{error:#}");
                    self.modal = Some(Modal::Text {
                        title: "Quota editor unavailable".into(),
                        body: self.warning.clone(),
                        scroll: 0,
                    });
                }
            }
        }
    }

    fn open_network_filter(&mut self) {
        let items = crate::network::Filter::ALL
            .into_iter()
            .map(|filter| {
                let count = self.rows.iter().filter(|row| filter.matches(row)).count();
                (
                    format!("{} ({count} loaded)", filter.label()),
                    QuickAction::NetworkFilter(filter),
                )
            })
            .collect();
        let selected = crate::network::Filter::ALL
            .iter()
            .position(|filter| *filter == self.network_filter)
            .unwrap_or(0);
        self.modal = Some(Modal::Actions { items, selected });
    }

    fn open_actions(&mut self) {
        if self.busy {
            return;
        }
        if matches!(self.view, View::Events | View::Rbac) {
            self.modal = Some(Modal::Actions {
                items: vec![("Inspect JSON (read-only)".into(), QuickAction::Json)],
                selected: 0,
            });
            return;
        }
        if self.current().is_none() {
            self.modal = Some(Modal::Actions {
                items: vec![("Create utility pod (BusyBox)…".into(), QuickAction::Utility)],
                selected: 0,
            });
            return;
        }
        let mut items: Vec<(String, QuickAction)> = match self.kind {
            Kind::Nodes => [Action::Cordon, Action::Uncordon, Action::Drain]
                .iter()
                .map(|a| (a.label().to_owned(), QuickAction::Mutate(*a)))
                .chain(std::iter::once((
                    "SSH · configured bastion / Teleport".into(),
                    QuickAction::Ssh,
                )))
                .chain(std::iter::once((
                    "Run SSH command…".into(),
                    QuickAction::SshCommand,
                )))
                .collect(),
            Kind::Pods => vec![
                ("Live pod logs".into(), QuickAction::Logs),
                ("Open container shell".into(), QuickAction::Exec),
                ("Port-forward pod / Service".into(), QuickAction::Forward),
                (
                    "DELETE Pod…".into(),
                    QuickAction::Delete(crate::operations::DeleteKind::Pod),
                ),
            ],
            Kind::Deployments => vec![
                (
                    Action::Restart.label().into(),
                    QuickAction::Mutate(Action::Restart),
                ),
                ("Scale replicas".into(), QuickAction::Scale),
            ],
            Kind::Namespaces => vec![
                ("Use this namespace".into(), QuickAction::Namespace),
                (
                    "DELETE ENTIRE Namespace…".into(),
                    QuickAction::Delete(crate::operations::DeleteKind::Namespace),
                ),
            ],
            Kind::ResourceQuotas => {
                vec![("Edit namespace quota limits".into(), QuickAction::Quota)]
            }
            Kind::Argo => vec![(
                "Inspect Argo resource JSON (read-only)".into(),
                QuickAction::Json,
            )],
            Kind::Custom => vec![("Inspect resource JSON".into(), QuickAction::Json)],
            Kind::Network => vec![(
                "Inspect network resource JSON (read-only)".into(),
                QuickAction::Json,
            )],
        };
        if self.kind == Kind::Custom
            && let Some(resource) = self.current()
        {
            match resource.raw["kind"].as_str() {
                Some("CustomResourceDefinition") => {
                    items.insert(0, ("Browse instances".into(), QuickAction::Browse))
                }
                Some("CronJob") => {
                    let suspend = resource.raw["spec"]["suspend"] != true;
                    items.push((
                        if suspend {
                            "Suspend schedule"
                        } else {
                            "Resume schedule"
                        }
                        .into(),
                        QuickAction::Suspend(suspend),
                    ));
                    items.push(("Create Job from CronJob".into(), QuickAction::Trigger));
                }
                Some("Job") => items.push((
                    "View Job logs (kubectl-selected Pod)".into(),
                    QuickAction::Logs,
                )),
                Some("Pod") => items.push(("Open container shell".into(), QuickAction::Exec)),
                Some("Service") => {
                    items.push(("Port-forward Service".into(), QuickAction::Forward))
                }
                Some("Deployment") => items.push(("Scale replicas".into(), QuickAction::Scale)),
                _ => {}
            }
            if resource.raw["kind"] == "Job" {
                items.push((
                    "DELETE Job and owned Pods…".into(),
                    QuickAction::Delete(crate::operations::DeleteKind::Job),
                ));
            } else if resource.raw["kind"] == "Pod" {
                items.push((
                    "DELETE Pod…".into(),
                    QuickAction::Delete(crate::operations::DeleteKind::Pod),
                ));
            } else if resource.raw["kind"] == "Namespace" {
                items.push((
                    "DELETE ENTIRE Namespace…".into(),
                    QuickAction::Delete(crate::operations::DeleteKind::Namespace),
                ));
            }
        }
        items.push(("Create utility pod (BusyBox)…".into(), QuickAction::Utility));
        self.modal = Some(Modal::Actions { items, selected: 0 });
    }

    pub fn key(&mut self, key: KeyEvent) {
        if self.modal.is_none() && key.code == KeyCode::F(9) {
            self.modal = Some(Modal::Sessions {
                selected: self.terminal_selected,
            });
            return;
        }
        if self.modal.is_none() && key.code == KeyCode::F(7) {
            if self.terminals.is_empty() {
                self.start_local_shell();
            } else {
                self.terminal_focused = !self.terminal_focused;
                if !self.terminal_focused {
                    self.finish_terminal();
                }
            }
            return;
        }
        if self.modal.is_none() && key.code == KeyCode::F(8) {
            self.start_local_shell();
            return;
        }
        if self.modal.is_none() && self.terminal_focused && !self.terminals.is_empty() {
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            {
                let count = self.terminals.len();
                self.terminal_selected = (self.terminal_selected
                    + if key.code == KeyCode::PageDown {
                        1
                    } else {
                        count - 1
                    })
                    % count;
                return;
            }
            if crate::ssh_terminal::disconnect(key) {
                self.close_terminal(self.terminal_selected);
            } else if let Some(session) = self.terminals.get_mut(self.terminal_selected)
                && let Err(error) = session.key(key)
            {
                session.error = Some(format!("{error:#}"));
            }
            return;
        }
        let previous_selection = self.selected;
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit();
            return;
        }
        if self.modal.is_some() {
            self.modal_key(key);
            return;
        }
        if key.code == KeyCode::Esc && self.busy && !self.mutating {
            self.pending_type = None;
            self.pending_navigation = None;
            if let Some(worker) = &self.worker {
                worker.cancel_read();
            }
            self.cancelling = true;
            self.status = "Cancelling read… (an HTTP request may take up to 8s)".into();
            return;
        }
        if self.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.filtering = false;
                    self.filter.clear();
                    self.selected = 0;
                }
                KeyCode::Enter => self.filtering = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.selected = 0;
                }
                KeyCode::Char(ch) => {
                    self.filter.push(ch);
                    self.selected = 0;
                }
                _ => {}
            }
            if previous_selection != self.selected {
                self.details_scroll = 0;
                self.refresh_selection = None;
            }
            return;
        }
        if self.busy
            && matches!(
                key.code,
                KeyCode::Char('0'..='9' | 'c' | 'n' | 'a' | 'f' | 'E' | 'B')
                    | KeyCode::Tab
                    | KeyCode::BackTab
            )
        {
            if !self.cancelling
                && matches!(key.code,KeyCode::Char(ch) if ch.to_digit(10).is_some_and(|number| {
                    let index = if number == 0 { 9 } else { number as usize - 1 };
                    index == self.tab_index()
                }))
            {
                return;
            }
            if self.mutating {
                self.status = "A mutation is running · wait for its result before switching".into();
            } else {
                self.pending_navigation = Some(key);
                self.pending_type = None;
                if let Some(worker) = &self.worker {
                    worker.cancel_read();
                }
                self.cancelling = true;
                self.status =
                    "Switching view… stopping the current read (HTTP may take up to 8s)".into();
            }
            return;
        }
        if self.view == View::Repos && self.repo_key(key) {
            return;
        }
        match key.code {
            KeyCode::Char('E') if !self.busy => self.select_tab(11),
            KeyCode::Char('B') if !self.busy => self.select_tab(12),
            KeyCode::Char('F') if !self.busy && matches!(self.view, View::Events | View::Rbac) => {
                self.open_form(if self.view == View::Events {
                    FormAction::Events
                } else {
                    FormAction::Rbac
                })
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) && !self.busy => {
                match crate::views::Config::load(self.views_path.as_deref()) {
                    Ok(config) => {
                        self.views_config = config;
                        self.sort_current_rows();
                        self.status =
                            "Views reloaded · current rows and previous selection preserved".into();
                        self.save_preferences();
                    }
                    Err(error) => {
                        self.warning = format!("{error:#}");
                        self.status =
                            "Views reload failed · previous configuration retained · ! details"
                                .into();
                    }
                }
            }
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) && !self.busy => {
                self.open_form(FormAction::Sort)
            }
            KeyCode::Char('D') if !self.busy => self.open_form(FormAction::Diagnostics),
            KeyCode::Char('+') if key.modifiers.contains(KeyModifiers::ALT) => {
                self.inspector_percent = (self.inspector_percent + 5).min(80);
                self.save_preferences();
            }
            KeyCode::Char('-') if key.modifiers.contains(KeyModifiers::ALT) => {
                self.inspector_percent = self.inspector_percent.saturating_sub(5).max(20);
                self.save_preferences();
            }
            KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.show_command_log = !self.show_command_log;
                self.save_preferences();
            }
            KeyCode::Char('L') => self.open_links(),
            KeyCode::Char('T') => {
                self.modal = Some(Modal::Themes {
                    selected: crate::theme::Theme::ALL
                        .iter()
                        .position(|theme| *theme == self.theme)
                        .unwrap_or(0),
                    original: self.theme,
                });
            }
            KeyCode::Char('f') if self.view != View::Metrics && !self.busy => self.open_repos(),
            KeyCode::Char('q') | KeyCode::F(10) => self.quit(),
            KeyCode::Char(ch @ ('y' | 'Y')) => {
                if let Some(resource) = self.current() {
                    let text = if ch == 'y' {
                        resource.name.clone()
                    } else {
                        resource.identity()
                    };
                    self.copy_text(
                        if ch == 'y' {
                            "resource name".into()
                        } else {
                            "resource reference".into()
                        },
                        text,
                    );
                } else {
                    self.notify_clipboard(
                        "Select a resource in Nodes, Pods, Deployments or Namespaces".into(),
                        true,
                    );
                }
            }
            KeyCode::Char(':') => {
                if let Some(resource) = self.current() {
                    let commands = if self.kind == Kind::Network {
                        crate::network::resource_type(&resource.raw).and_then(|ty| {
                            backend::prepared_custom_commands(
                                &self.target,
                                &ty,
                                resource,
                                self.kubeconfig.as_deref(),
                            )
                        })
                    } else if self.kind == Kind::Custom {
                        backend::prepared_custom_commands(
                            &self.target,
                            &self.custom_type,
                            resource,
                            self.kubeconfig.as_deref(),
                        )
                    } else {
                        backend::prepared_commands(
                            &self.target,
                            self.kind,
                            resource,
                            self.kubeconfig.as_deref(),
                        )
                    };
                    match commands {
                        Ok(items) => self.modal = Some(Modal::Commands { items, selected: 0 }),
                        Err(error) => {
                            self.warning = format!("{error:#}");
                            self.notify_clipboard(
                                "Cannot prepare command · ! details".into(),
                                true,
                            );
                        }
                    }
                } else {
                    self.notify_clipboard(
                        "Select a resource before preparing kubectl commands".into(),
                        true,
                    );
                }
            }
            KeyCode::Enter
                if self.kind == Kind::Custom
                    && self.current().is_some_and(|resource| {
                        resource.raw["kind"] == "CustomResourceDefinition"
                    })
                    && !self.busy =>
            {
                self.browse_custom()
            }
            KeyCode::Right if self.view == View::Overview => {
                self.dashboard_selected = Some(
                    self.dashboard_selected
                        .map_or(0, |n| (n + 1) % DashboardCard::ALL.len()),
                )
            }
            KeyCode::Left if self.view == View::Overview => {
                let last = DashboardCard::ALL.len() - 1;
                self.dashboard_selected = Some(
                    self.dashboard_selected
                        .map_or(last, |n| (n + last) % DashboardCard::ALL.len()),
                )
            }
            KeyCode::Right if matches!(self.view, View::Resources | View::Events | View::Rbac) => {
                self.inspector_focused = true
            }
            KeyCode::Char('v')
                if matches!(self.view, View::Resources | View::Events | View::Rbac) =>
            {
                self.inspector_relations = false;
                self.inspector_raw = !self.inspector_raw;
                self.details_scroll = 0;
                self.save_preferences();
            }
            KeyCode::Char('o') if self.view == View::Resources && !self.busy => {
                if let Some(resource) = self.current().cloned() {
                    self.inspector_relations = true;
                    self.details_scroll = 0;
                    self.relations = None;
                    self.dispatch(
                        Request::Relations {
                            target: self.target.clone(),
                            resource,
                        },
                        "Loading resource relationships…",
                    );
                }
            }
            KeyCode::Char('e') if self.view == View::Resources && self.kind == Kind::Pods => {
                self.open_session(true)
            }
            KeyCode::Char('p') if !self.busy => self.open_session(false),
            KeyCode::F(4) if !self.busy => {
                let mut target = self.target.clone();
                if let Some(resource) = self.current()
                    && resource.namespace.is_some()
                {
                    target.namespace = resource.namespace.clone();
                }
                self.dispatch(
                    Request::Permissions { target },
                    "Reading effective permission rules…",
                );
            }
            KeyCode::Char('b') if self.view == View::Resources && self.kind == Kind::Network => {
                self.open_network_filter();
            }
            KeyCode::Char('b')
                if self.view == View::Resources && self.kind == Kind::Custom && !self.busy =>
            {
                self.open_catalog();
            }
            KeyCode::Char('s') if self.view == View::Resources && self.kind == Kind::Nodes => {
                self.start_ssh()
            }
            KeyCode::Char('S') if self.view == View::Resources && self.kind == Kind::Nodes => {
                self.open_ssh_command()
            }
            KeyCode::Left => self.inspector_focused = false,
            KeyCode::F(6) if matches!(self.view, View::Resources | View::Events | View::Rbac) => {
                self.inspector_focused = !self.inspector_focused
            }
            KeyCode::Down | KeyCode::Char('j') if self.inspector_focused => {
                self.details_scroll = self.details_scroll.saturating_add(1)
            }
            KeyCode::Up | KeyCode::Char('k') if self.inspector_focused => {
                self.details_scroll = self.details_scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.dashboard_selected = None;
                self.selected = (self.selected + 1).min(self.selection_len().saturating_sub(1));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.dashboard_selected = None;
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Char('g') | KeyCode::Home => self.selected = 0,
            KeyCode::Char('G') | KeyCode::End => {
                self.selected = self.selection_len().saturating_sub(1)
            }
            KeyCode::PageDown => self.details_scroll = self.details_scroll.saturating_add(12),
            KeyCode::PageUp => self.details_scroll = self.details_scroll.saturating_sub(12),
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Esc => {
                self.filter.clear();
                self.selected = 0;
            }
            KeyCode::Char(ch @ '1'..='9') => self.select_tab((ch as u8 - b'1') as usize),
            KeyCode::Char('0') => self.select_tab(9),
            KeyCode::Tab => self.select_tab((self.tab_index() + 1) % 13),
            KeyCode::BackTab => self.select_tab((self.tab_index() + 12) % 13),
            KeyCode::Char('i') if self.view == View::Resources && self.kind == Kind::Network => {
                self.modal = Some(Modal::Text {
                    title: "Network API discovery and scope".into(),
                    body: self.network_report.clone(),
                    scroll: 0,
                });
            }
            KeyCode::Char('i') if self.view == View::Resources && self.kind == Kind::Argo => {
                self.modal = Some(Modal::Text {
                    title: "Argo API discovery · selected context".into(),
                    body: crate::argo::report(&self.argo_sources),
                    scroll: 0,
                });
            }
            KeyCode::Char('e') if self.kind == Kind::ResourceQuotas => self.edit_quota(),
            KeyCode::Char('h') if self.view == View::Metrics && !self.busy => {
                self.history_range = self.history_range.next();
                self.refresh();
            }
            KeyCode::Char('t') if self.view == View::Metrics => {
                self.metric_group = (self.metric_group + 1) % 3;
                self.selected = 0;
            }
            KeyCode::Char('s') if self.view == View::Metrics => {
                self.preferences.sorts.remove(&self.view_key());
                self.metric_sort_memory = !self.metric_sort_memory;
                self.preferences.sorts.insert(
                    self.view_key(),
                    crate::views::Sort {
                        column: if self.metric_sort_memory {
                            "RAM MiB".into()
                        } else {
                            "CPU cores".into()
                        },
                        descending: true,
                    },
                );
                self.save_preferences();
                self.selected = 0;
            }
            KeyCode::Char('[') if self.view == View::Metrics => {
                self.metric_chart = (self.metric_chart + 4) % 5
            }
            KeyCode::Char(']') if self.view == View::Metrics => {
                self.metric_chart = (self.metric_chart + 1) % 5
            }
            KeyCode::Char('f') if self.view == View::Metrics => {
                self.modal=Some(Modal::Text { title:"Grafana".into(),body:self.metrics.as_ref().and_then(|m|m.history.grafana_url.clone()).unwrap_or_else(||"No Grafana URL for this context. Configure --grafana-url together with --prometheus-context.".into()),scroll:0 });
            }
            KeyCode::Char('r') | KeyCode::F(5) => self.refresh(),
            KeyCode::Char('c') if !self.busy && !self.contexts.is_empty() => {
                self.modal = Some(Modal::Picker {
                    title: "Context · kubeconfig is never modified".into(),
                    items: self.contexts.clone(),
                    selected: 0,
                    query: String::new(),
                    contexts: true,
                });
            }
            KeyCode::Char('n') if !self.busy && !self.target.context.is_empty() => {
                self.dispatch(
                    Request::Namespaces {
                        target: self.target.clone(),
                    },
                    "Loading namespaces…",
                );
            }
            KeyCode::Char('a') if !self.busy => self.select_namespace(None),
            KeyCode::Char(' ') | KeyCode::F(2) => self.open_actions(),
            KeyCode::Char('d') => self.action(Action::Drain),
            KeyCode::Char('x') => self.action(Action::Cordon),
            KeyCode::Char('u') => self.action(Action::Uncordon),
            KeyCode::Char('R') => self.action(Action::Restart),
            KeyCode::Char('l') => self.logs(),
            KeyCode::Char('i') if self.view == View::Overview => {
                if let Some(overview) = &self.overview {
                    let mut body = format!(
                        "Workload scope: {}\n\nHeuristic signals, not an authoritative installation or health inventory.\nNamespace-only hints are marked ?. Empty namespaces and CRDs are not queried.\nHeptio is a legacy vendor/name hint, not a specific product.\n\n",
                        self.target.namespace.as_deref().unwrap_or("all namespaces")
                    );
                    if let Some(components) = overview.components.data() {
                        for component in components {
                            body.push_str(&format!(
                                "{} · {:?}\n",
                                component.name, component.signal
                            ));
                            for evidence in &component.evidence {
                                body.push_str(&format!("  {evidence}\n"));
                            }
                            body.push('\n');
                        }
                        if components.is_empty() {
                            body.push_str("No matching signals in the scanned pods. This does not prove absence.\n");
                        }
                    }
                    if overview.components.is_loading() {
                        body.push_str("\nScan incomplete; more signals may arrive.");
                    }
                    if let Some(reason) = overview.components.reason() {
                        body.push_str(&format!("\nUnavailable: {reason}"));
                    }
                    self.modal = Some(Modal::Text {
                        title: "Detected components · evidence".into(),
                        body,
                        scroll: 0,
                    });
                }
            }
            KeyCode::Enter
                if self.view == View::Overview
                    && self.dashboard_selected.is_some()
                    && !self.busy =>
            {
                if let Some(card) = self.dashboard_card() {
                    self.open_dashboard_card(card);
                }
            }
            KeyCode::Enter if self.view == View::Overview => {
                if let Some(group) = self.warning_groups().get(self.selected) {
                    self.modal = Some(Modal::Text {
                        title: format!("{} · {}", group.reason, group.namespace),
                        body: format!(
                            "{} sampled events in this group\nLatest: {}\nObject: {}/{}\n\n{}",
                            group.count,
                            group.latest.timestamp,
                            group.namespace,
                            group.latest.object,
                            crate::model::clean(&group.latest.message)
                        ),
                        scroll: 0,
                    });
                }
            }
            KeyCode::F(3) if self.view == View::Overview => {
                if let Some(overview) = &self.overview {
                    self.modal = Some(Modal::Text {
                        title: "Overview snapshot".into(),
                        body: serde_json::to_string_pretty(overview).expect("overview JSON"),
                        scroll: 0,
                    });
                }
            }
            KeyCode::Enter if self.view == View::Metrics => {
                if let Some(metrics) = &self.metrics {
                    self.modal = Some(Modal::Text {
                        title: "Metrics snapshot + query details".into(),
                        body: serde_json::to_string_pretty(metrics).expect("metrics JSON"),
                        scroll: 0,
                    });
                }
            }
            KeyCode::Enter
                if self.view == View::Resources && self.kind == Kind::Namespaces && !self.busy =>
            {
                if let Some(resource) = self.current() {
                    self.select_namespace(Some(resource.name.clone()));
                }
            }
            KeyCode::Enter | KeyCode::F(3) => {
                if let Some(resource) = self.current() {
                    self.modal = Some(Modal::Text {
                        title: resource.identity(),
                        body: serde_json::to_string_pretty(&resource.raw).expect("JSON value"),
                        scroll: 0,
                    });
                }
            }
            KeyCode::Char('!') => {
                self.modal = Some(Modal::Text {
                    title: "Last error / kubectl warnings".into(),
                    body: if self.warning.is_empty() {
                        "No warnings.".into()
                    } else {
                        self.warning.clone()
                    },
                    scroll: 0,
                });
            }
            KeyCode::Char('?') | KeyCode::F(1) => {
                self.modal = Some(Modal::Text {
                    title: "Keyboard shortcuts".into(),
                    body: format!("{}\n\n{HELP}", self.kubeconfig_help()),
                    scroll: 0,
                });
            }
            _ => {}
        }
        if previous_selection != self.selected {
            self.details_scroll = 0;
            self.refresh_selection = None;
        }
    }

    fn quit(&mut self) {
        if self.mutating {
            self.status = "Operation in progress · wait for its result before exiting".into();
        } else {
            self.should_quit = true;
        }
    }

    /// Keys of the live log viewer. Returns `false` to close it.
    fn log_key(&mut self, viewer: &mut crate::logstream::Viewer, key: KeyEvent) -> bool {
        use crate::logstream::Field;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(field) = viewer.editing {
            let text = match field {
                Field::Filter => &mut viewer.query.filter,
                Field::Search => &mut viewer.query.search,
            };
            match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Tab => viewer.editing = None,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char('u') if ctrl => text.clear(),
                KeyCode::Char(ch) if !ctrl && text.chars().count() < 200 => text.push(ch),
                _ => {}
            }
            match field {
                Field::Filter => viewer.scroll = 0,
                Field::Search => viewer.hit = None,
            }
            return true;
        }
        const PAGE: usize = 15;
        let mut restart = None;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return false,
            KeyCode::Char(' ') | KeyCode::Char('p') => viewer.toggle_pause(),
            KeyCode::Char('f') => viewer.editing = Some(Field::Filter),
            KeyCode::Char('/') => viewer.editing = Some(Field::Search),
            KeyCode::Char('x') => {
                viewer.query = crate::logstream::Query::default();
                viewer.hit = None;
                viewer.scroll = 0;
            }
            KeyCode::Char(code @ ('n' | 'N')) => {
                let lines = viewer.visible().lines;
                match viewer.jump(&lines, code == 'N') {
                    // Keep a few newer lines below the match for context.
                    Some(index) => viewer.scroll = (lines.len() - 1 - index).saturating_sub(3),
                    None => self.status = "No shown line matches the search".into(),
                }
            }
            KeyCode::Up | KeyCode::Char('k') => viewer.scroll_up(1),
            KeyCode::Down | KeyCode::Char('j') => viewer.scroll_down(1),
            KeyCode::PageUp => viewer.scroll_up(PAGE),
            KeyCode::PageDown => viewer.scroll_down(PAGE),
            KeyCode::Home | KeyCode::Char('g') => viewer.scroll_up(usize::MAX),
            KeyCode::End | KeyCode::Char('G') => viewer.resume(),
            KeyCode::Char('w') => viewer.wrap = !viewer.wrap,
            KeyCode::Char('t') => viewer.timestamps = !viewer.timestamps,
            KeyCode::Char('c') => restart = Some(viewer.cycle_container(false)),
            KeyCode::Char('C') => restart = Some(viewer.cycle_container(true)),
            KeyCode::Char('r') => restart = Some(viewer.reconnect()),
            _ => {}
        }
        if let Some(Err(error)) = restart {
            self.status = format!("Cannot restart live logs: {error:#}");
        }
        true
    }

    fn modal_key(&mut self, key: KeyEvent) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        if let Modal::LogStream(viewer) = &mut modal {
            if self.log_key(viewer, key) {
                self.modal = Some(modal);
            } else {
                self.status = "Live logs closed · kubectl stopped".into();
                self.modal = self.held_modal.take();
            }
            return;
        }
        if key.code == KeyCode::Esc {
            if let Modal::Themes { original, .. } = modal {
                self.theme = original;
            }
            return;
        }
        match &mut modal {
            // Handled by log_key above.
            Modal::LogStream(_) => {}
            Modal::Form(form) => {
                if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    match self.apply_form(form) {
                        Ok(()) => return,
                        Err(error) => form.error = format!("{error:#}"),
                    }
                } else {
                    match key.code {
                        KeyCode::Tab | KeyCode::Down => {
                            form.selected = (form.selected + 1) % form.fields.len()
                        }
                        KeyCode::BackTab | KeyCode::Up => {
                            form.selected =
                                (form.selected + form.fields.len() - 1) % form.fields.len()
                        }
                        KeyCode::PageDown => form.scroll = form.scroll.saturating_add(10),
                        KeyCode::PageUp => form.scroll = form.scroll.saturating_sub(10),
                        KeyCode::Backspace => {
                            form.fields[form.selected].1.pop();
                        }
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            form.fields[form.selected].1.clear()
                        }
                        KeyCode::Char(ch)
                            if !ch.is_control()
                                && !key.modifiers.contains(KeyModifiers::CONTROL)
                                && form.fields[form.selected].1.len() < 1024 =>
                        {
                            form.fields[form.selected].1.push(ch)
                        }
                        _ => {}
                    }
                }
            }
            Modal::Themes { selected, .. } => {
                match key.code {
                    KeyCode::Up | KeyCode::Left | KeyCode::BackTab => {
                        *selected = (*selected + crate::theme::Theme::ALL.len() - 1)
                            % crate::theme::Theme::ALL.len();
                    }
                    KeyCode::Down | KeyCode::Right | KeyCode::Tab => {
                        *selected = (*selected + 1) % crate::theme::Theme::ALL.len();
                    }
                    KeyCode::Enter => {
                        self.save_preferences();
                        return;
                    }
                    _ => {}
                }
                self.theme = crate::theme::Theme::ALL[*selected];
            }
            Modal::SshConnect {
                context,
                resource,
                manual,
                input,
                error,
            } => {
                if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    if *context != self.target.context
                        || self.terminals.len() >= 8
                        || self.mutating
                        || self.demo
                    {
                        *error = "Context changed, terminal limit reached, or connection unavailable; reopen the form".into();
                    } else if *manual {
                        let plan = self.ssh_config.route(context).and_then(|route| {
                            crate::ssh::Plan::manual(context.clone(), input, route)
                        });
                        match plan {
                            Ok(plan) => {
                                self.pending_ssh = Some(plan);
                                self.status =
                                    "Opening SSH to manual IP · no Kubernetes identity check"
                                        .into();
                                return;
                            }
                            Err(validation) => *error = format!("{validation:#}"),
                        }
                    } else if let Some(resource) = resource {
                        self.start_ssh_command(Some((**resource).clone()), None);
                        return;
                    } else {
                        *error = "No Node selected; switch to manual IP".into();
                    }
                } else {
                    match key.code {
                        KeyCode::Tab | KeyCode::Left | KeyCode::Right => {
                            *manual = resource.is_none() || !*manual;
                            error.clear();
                        }
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            input.clear()
                        }
                        KeyCode::Backspace if *manual => {
                            input.pop();
                        }
                        KeyCode::Char(ch) if *manual && !ch.is_control() => {
                            if input.len() + ch.len_utf8() <= 128 {
                                input.push(ch);
                            } else {
                                *error = "IP address input exceeds 128 bytes".into();
                            }
                        }
                        _ => {}
                    }
                }
            }
            Modal::Links {
                items,
                tab,
                query,
                selected,
                notice,
            } => {
                let count = items
                    .iter()
                    .filter(|link| tab.contains(link) && link.matches(query))
                    .count();
                match key.code {
                    KeyCode::Tab | KeyCode::Right | KeyCode::BackTab | KeyCode::Left => {
                        *tab = tab.next(matches!(key.code, KeyCode::BackTab | KeyCode::Left));
                        query.clear();
                        *selected = 0;
                    }
                    KeyCode::Down => *selected = (*selected + 1).min(count.saturating_sub(1)),
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Backspace => {
                        query.pop();
                        *selected = 0;
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        query.clear();
                        *selected = 0;
                    }
                    KeyCode::Char(ch) if !ch.is_control() && query.len() < 256 => {
                        query.push(ch);
                        *selected = 0;
                    }
                    KeyCode::Enter => {
                        if self.demo {
                            *notice = "Browser opening is disabled in demo mode".into();
                        } else if self.opening_link {
                            *notice =
                                "Browser launch in progress; wait before opening another link"
                                    .into();
                        } else if let Some(link) = items
                            .iter()
                            .filter(|link| tab.contains(link) && link.matches(query))
                            .nth(*selected)
                            .cloned()
                        {
                            let name = link.name.clone();
                            match self
                                .browser
                                .get_or_insert_with(crate::links::BrowserWorker::start)
                                .open(link)
                            {
                                Ok(()) => {
                                    self.opening_link = true;
                                    *notice = format!("Requesting browser for {name}…");
                                }
                                Err(error) => *notice = format!("{error:#}"),
                            }
                        } else {
                            *notice = "No matching link selected".into();
                        }
                    }
                    _ => {}
                }
            }
            Modal::SshCommand {
                context,
                resource,
                input,
                error,
            } => {
                if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    if *context != self.target.context {
                        *error = "Context changed; reopen the command form".into();
                    } else if let Err(validation) = crate::ssh::Plan::validate_command(input) {
                        *error = format!("{validation:#}");
                    } else {
                        self.start_ssh_command(Some((**resource).clone()), Some(input.clone()));
                        return;
                    }
                } else {
                    match key.code {
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            input.clear()
                        }
                        KeyCode::Backspace => {
                            input.pop();
                        }
                        KeyCode::Char(ch) if !ch.is_control() => {
                            if input.len() + ch.len_utf8() <= 4096 {
                                input.push(ch);
                            } else {
                                *error = "Command exceeds 4096 bytes".into();
                            }
                        }
                        _ => {}
                    }
                }
            }
            Modal::RepoForm(form) => {
                if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    match form.validate() {
                        Ok(()) => {
                            self.mutating = true;
                            self.dispatch_repo(crate::repos::Op::Apply(form.clone()));
                            return;
                        }
                        Err(error) => form.error = format!("{error:#}"),
                    }
                } else {
                    match key.code {
                        KeyCode::Tab | KeyCode::Down => {
                            form.selected = (form.selected + 1) % form.fields.len()
                        }
                        KeyCode::BackTab | KeyCode::Up => {
                            form.selected =
                                (form.selected + form.fields.len() - 1) % form.fields.len()
                        }
                        KeyCode::Backspace => {
                            form.fields[form.selected].1.pop();
                        }
                        KeyCode::Char(ch)
                            if !ch.is_control() && form.fields[form.selected].1.len() < 8192 =>
                        {
                            form.fields[form.selected].1.push(ch)
                        }
                        _ => {}
                    }
                }
            }
            Modal::Session { editor } => {
                if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    match editor.plan() {
                        Ok(plan)
                            if self.terminals.len() < 8
                                && !self.demo
                                && !self.busy
                                && plan.target.context == self.target.context =>
                        {
                            self.dispatch(
                                Request::PrepareSession {
                                    plan: Box::new(plan),
                                },
                                "Preparing session · checking selected destination…",
                            );
                            return;
                        }
                        Ok(_) => {
                            editor.error =
                                "Context changed or terminal limit reached; reopen the form".into()
                        }
                        Err(error) => editor.error = format!("{error:#}"),
                    }
                } else {
                    editor.key(key);
                }
            }
            Modal::Sessions { selected } => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(self.terminals.len().saturating_sub(1))
                }
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Enter if *selected < self.terminals.len() => {
                    self.terminal_selected = *selected;
                    self.terminal_focused = true;
                    return;
                }
                KeyCode::Delete => {
                    self.close_terminal(*selected);
                    if self.modal.is_some() {
                        return;
                    }
                    *selected = (*selected).min(self.terminals.len().saturating_sub(1));
                }
                _ => {}
            },
            Modal::Types {
                items,
                selected,
                query,
                ..
            } => {
                let filtered: Vec<_> = items
                    .iter()
                    .filter(|ty| ty.label().to_lowercase().contains(&query.to_lowercase()))
                    .collect();
                match key.code {
                    KeyCode::Down => {
                        *selected = (*selected + 1).min(filtered.len().saturating_sub(1))
                    }
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Char(ch) => {
                        query.push(ch);
                        *selected = 0;
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        *selected = 0;
                    }
                    KeyCode::Enter => {
                        if let Some(ty) = filtered.get(*selected) {
                            self.open_type((*ty).clone());
                            return;
                        }
                    }
                    _ => {}
                }
            }
            Modal::ChangeInput {
                resource,
                scale,
                input,
                error,
            } => match key.code {
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(ch) if input.len() < 253 && !ch.is_control() => input.push(ch),
                KeyCode::Enter => {
                    let change = if *scale {
                        input
                            .parse::<u32>()
                            .context("Replicas must be a nonnegative integer")
                            .map(|replicas| crate::operations::Change::Scale { replicas })
                    } else {
                        Ok(crate::operations::Change::Trigger {
                            job_name: input.clone(),
                        })
                    };
                    match change.and_then(|change| {
                        Ok((
                            crate::operations::review(&self.target, resource, &change)?,
                            change,
                        ))
                    }) {
                        Ok((review, change)) => {
                            self.modal = Some(Modal::ChangeConfirm {
                                resource: resource.clone(),
                                change,
                                review,
                                input: String::new(),
                                scroll: 0,
                            });
                            return;
                        }
                        Err(failure) => *error = format!("{failure:#}"),
                    }
                }
                _ => {}
            },
            Modal::ChangeConfirm {
                resource,
                change,
                input,
                scroll,
                ..
            } => match key.code {
                KeyCode::PageDown => *scroll = scroll.saturating_add(5),
                KeyCode::PageUp => *scroll = scroll.saturating_sub(5),
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(ch) if input.len() < 512 => input.push(ch),
                KeyCode::Enter if *input == resource.identity() => {
                    self.mutating = true;
                    self.dispatch(
                        Request::Change {
                            target: self.target.clone(),
                            resource: *resource.clone(),
                            change: change.clone(),
                        },
                        "Validating confirmed resource change…",
                    );
                    return;
                }
                _ => {}
            },
            Modal::QuotaEdit { resource, editor } => {
                if key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    match editor
                        .hard()
                        .and_then(|hard| Ok((crate::quota::review(resource, &hard)?, hard)))
                    {
                        Ok((review, hard)) => {
                            self.modal = Some(Modal::QuotaConfirm {
                                resource: resource.clone(),
                                hard,
                                input: String::new(),
                                review,
                                scroll: 0,
                            });
                            return;
                        }
                        Err(error) => editor.error = format!("{error:#}"),
                    }
                } else if let Err(error) = editor.key(key) {
                    editor.error = format!("{error:#}");
                }
            }
            Modal::QuotaConfirm {
                resource,
                hard,
                input,
                scroll,
                ..
            } => match key.code {
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(ch) => {
                    if input.len() < 512 {
                        input.push(ch);
                    }
                }
                KeyCode::PageDown => *scroll = scroll.saturating_add(10),
                KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                KeyCode::Enter if *input == resource.identity() => {
                    self.mutating = true;
                    self.dispatch(
                        Request::UpdateQuota {
                            target: self.target.clone(),
                            resource: *resource.clone(),
                            hard: hard.clone(),
                        },
                        "Validating and applying quota limits…",
                    );
                    return;
                }
                _ => {}
            },
            Modal::Text { scroll, body, .. } => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = scroll.saturating_add(1).min(
                        body.lines()
                            .count()
                            .saturating_sub(1)
                            .min(u16::MAX as usize) as u16,
                    )
                }
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::PageDown => {
                    *scroll = scroll
                        .saturating_add(15)
                        .min(body.lines().count().min(u16::MAX as usize) as u16)
                }
                KeyCode::PageUp => *scroll = scroll.saturating_sub(15),
                KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
                KeyCode::End | KeyCode::Char('G') => {
                    *scroll = body
                        .lines()
                        .count()
                        .saturating_sub(8)
                        .min(u16::MAX as usize) as u16
                }
                KeyCode::Enter | KeyCode::Char('q') => return,
                _ => {}
            },
            Modal::Confirm {
                action,
                resource,
                input,
            } => match key.code {
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(ch) => input.push(ch),
                KeyCode::Enter if *input == resource.identity() => {
                    let request = Request::Mutate {
                        target: self.target.clone(),
                        kind: self.kind,
                        resource: *resource.clone(),
                        action: *action,
                    };
                    self.mutating = true;
                    self.dispatch(request, "Applying operation… do not close this terminal");
                    return;
                }
                _ => {}
            },
            Modal::Picker {
                items,
                selected,
                query,
                contexts,
                ..
            } => {
                let filtered: Vec<String> = items
                    .iter()
                    .filter(|s| s.to_lowercase().contains(&query.to_lowercase()))
                    .cloned()
                    .collect();
                match key.code {
                    KeyCode::F(1) if *contexts => {
                        self.modal = Some(Modal::Text {
                            title: "Kubeconfig source · Esc close · c reopen contexts".into(),
                            body: self.kubeconfig_help(),
                            scroll: 0,
                        });
                        return;
                    }
                    KeyCode::Down => {
                        *selected = (*selected + 1).min(filtered.len().saturating_sub(1))
                    }
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Backspace => {
                        query.pop();
                        *selected = 0;
                    }
                    KeyCode::Char(ch) => {
                        query.push(ch);
                        *selected = 0;
                    }
                    KeyCode::Enter => {
                        if let Some(value) = filtered.get(*selected) {
                            if *contexts {
                                self.cache_current_resources();
                                self.target.context = value.clone();
                                self.rows.clear();
                                self.selected = 0;
                                self.filter.clear();
                                self.warning.clear();
                                self.overview = None;
                                self.metrics = None;
                                self.overview_updated = None;
                                self.metrics_updated = None;
                                self.rows_loaded = false;
                                self.rows_partial = false;
                                self.refresh();
                            } else {
                                self.select_namespace(
                                    (value != "* All namespaces").then(|| value.clone()),
                                );
                            }
                            return;
                        }
                    }
                    _ => {}
                }
            }
            Modal::Commands { items, selected } => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(items.len().saturating_sub(1))
                }
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Enter => {
                    if let Some((label, command)) = items.get(*selected) {
                        self.copy_text(format!("{label} command"), command.clone());
                    }
                    return;
                }
                _ => {}
            },
            Modal::Actions { items, selected } => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(items.len().saturating_sub(1))
                }
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Enter => {
                    if let Some((_, action)) = items.get(*selected) {
                        match action {
                            QuickAction::Utility => self.open_utility(),
                            QuickAction::RepoAction(action) => self.repo_form(*action),
                            QuickAction::NetworkFilter(filter) => {
                                self.network_filter = *filter;
                                self.selected = 0;
                                self.details_scroll = 0;
                                self.refresh_selection = None;
                                self.inspector_relations = false;
                                self.status = format!(
                                    "Network type: {} · / text filter · b change type",
                                    filter.label()
                                );
                            }
                            QuickAction::Mutate(action) => self.action(*action),
                            QuickAction::Ssh => self.start_ssh(),
                            QuickAction::SshCommand => self.open_ssh_command(),
                            QuickAction::Logs => self.logs(),
                            QuickAction::Exec => self.open_session(true),
                            QuickAction::Forward => self.open_session(false),
                            QuickAction::Quota => self.edit_quota(),
                            QuickAction::Json => {
                                self.key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE))
                            }
                            QuickAction::Browse => self.browse_custom(),
                            QuickAction::Scale => self.change_input(true),
                            QuickAction::Trigger => self.change_input(false),
                            QuickAction::Delete(kind) => {
                                if let Some(resource) = self.current().cloned() {
                                    self.review_change(
                                        Box::new(resource),
                                        crate::operations::Change::Delete { kind: *kind },
                                    );
                                }
                            }
                            QuickAction::Suspend(suspend) => {
                                if let Some(resource) = self.current().cloned() {
                                    self.review_change(
                                        Box::new(resource),
                                        crate::operations::Change::Suspend { suspend: *suspend },
                                    );
                                }
                            }
                            QuickAction::Namespace => {
                                if let Some(resource) = self.current() {
                                    self.select_namespace(Some(resource.name.clone()));
                                }
                            }
                        }
                    }
                    return;
                }
                _ => {}
            },
        }
        self.modal = Some(modal);
    }
}

const HELP: &str = "\
NAVIGATION
  1 / 6            Overview / Metrics
  Overview         Left/Right health card, Enter resource list; Up/Down warnings
  Shift+E / B      Events browser / RBAC authorization explorer
  Shift+F          Events filters / RBAC subject, namespace and groups
  Shift+D          Select diagnostics, review redacted preview, confirm local export
  Ctrl+S           Configure resource column sort (asc / desc, numeric-aware)
  Ctrl+R           Reload validated views; failure preserves previous configuration
  Alt + +/-        Resize inspector; theme, columns and panel preferences persist
  y / Y            Copy resource name / namespace/name to system clipboard
  :                Prepare scoped kubectl commands; Enter copies, never executes
  2 / 3 / 4 / 5    Nodes / Pods / Deployments / Namespaces
  7                Namespace ResourceQuotas; e edits limits
  8                Argo: Applications, ApplicationSets, Workflows (read-only)
  9 / b            Explorer / choose CRDs, Jobs, CronJobs, Services, PVC/PV/classes
  0                Network: namespace routes, Services, endpoints, component pods
  i (Network)      API discovery, source counts, scope and individual errors
  b (Network)      Choose resource type; independent of namespace and text filter
  Enter (CRD)      Browse instances using a served version
  i (Argo)         API discovery, source counts and individual permission errors
  i (Overview)     Detected component hints and evidence
  Tab / Shift+Tab  Next / previous view
  F12 / F11        Split/unsplit left and right views / switch active view
  f (not Metrics) Local repositories; Enter open, Backspace parent, e editor
  j k / arrows     Select resource
  g G              First / last resource
  /                Filter by name, namespace or status
  Enter / F3       Full JSON details (namespace: select it)
  PgUp / PgDn      Scroll inspector or open text
  Right / Left     Focus inspector / resource list
  F6               Toggle list / inspector focus; arrows scroll active pane
  v                Toggle readable summary / raw JSON in the inspector
  o                Load relationships into the inspector (explicit API reads)
  F4               Effective permission rules in the resource/selected/default namespace
  s (Nodes)        Confirm selected Node or choose manual IP; Ctrl+S connects
  Shift+L          Personal and current-context links; type to filter, Enter opens browser
  Shift+T          Theme selector: arrows preview, Enter keeps, Esc reverts
  Ctrl+L           Toggle compact command log outside terminals/forms/filter input
  S (Nodes)        Remote SSH command; Ctrl+S executes; output/exit status retained
  t / s            Metrics: group nodes/namespaces/pods; sort CPU/RAM
  h / [ / ]        Metrics: history range; previous/next chart
  f                Metrics: show configured Grafana link

TERMINALS (TUI ONLY)
  F7               Open local shell / toggle terminal and resource focus
  F8               New local shell tab (up to 8 total tabs)
  F9               List sessions; Enter focus; Delete stop/close
  e (Pods)         Choose container and shell; Ctrl+S starts exec
  Space / F2       Utility pod: F2 cycles BusyBox/Netshoot, RUN then Ctrl+S
  p                Configure pod/Service TCP port-forward; Ctrl+S starts
  Ctrl+PgUp/PgDn   Switch terminal tabs while terminal is focused
  Ctrl+]           Close focused terminal tab
  Ctrl+C / Esc     Passed to the focused terminal, not application shortcuts
  Local tabs       Start with selected context/namespace; all namespaces uses default
  Caution          Local/SSH/container commands bypass mutation confirmations
  Exit             Quitting the TUI closes its terminal sessions

CLUSTER
  c                Search and switch kubeconfig context
  n                Search and choose namespace
  a                All namespaces (opens Pods)
  r / F5           Refresh

ACTIONS
  Space / F2       Actions for selected resource
  x / u / d        Cordon / uncordon / drain node
  l                Live pod logs (container, filter, search, pause) / Job log snapshot
  R                Restart deployment
  Space (Deploy)   Includes guarded replica scaling (autoscalers/GitOps may override)
  Space (CronJob)  Suspend/resume scheduling or create a Job, with confirmation
  !                Last error / kubectl warnings

  ? / F1           Help
  Esc              Cancel read / close dialog / clear filter
  q / F10 / Ctrl+C Quit (blocked during mutations)

Every mutation requires typing the full resource identity.
Drain respects PodDisruptionBudgets and local-storage safeguards.
Context switching never changes your kubeconfig current-context.
Use --demo for an offline preview; mutations are disabled.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_picker_and_general_help_explain_the_selected_kubeconfig_without_connecting() {
        let mut app = App::new(None, true, None);
        app.start(None);
        app.demo = false;
        app.kubeconfig = Some("/selected/test-config".into());
        assert!(matches!(
            app.modal,
            Some(Modal::Picker { contexts: true, .. })
        ));
        press(&mut app, KeyCode::F(1));
        assert!(matches!(&app.modal, Some(Modal::Text { body, .. })
            if body.contains("/selected/test-config") && body.contains("does not need to be exported")));
        assert!(app.target.context.is_empty());
        assert!(app.overview.is_none());
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::F(1));
        assert!(matches!(&app.modal, Some(Modal::Text { body, .. })
            if body.contains("/selected/test-config") && body.contains("F12")));
        app.demo = true;
        assert!(!app.kubeconfig_help().contains("/selected/test-config"));
    }

    #[test]
    fn explorer_can_open_nodepools_directly_and_queues_selection_during_discovery() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('9'));
        assert!(matches!(app.modal, Some(Modal::Types { .. })));
        for ch in "nodepools".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        app.busy = true;
        press(&mut app, KeyCode::Enter);
        assert!(app.cancelling && app.pending_type.as_ref().unwrap().plural == "nodepools");
        app.complete(Err(anyhow::anyhow!("cancelled")));
        assert!(app.pending_type.is_none() && !app.cancelling);
        assert_eq!(app.custom_type.kind, "NodePool");
        assert!(!app.rows.is_empty());
        app.target.context = "another-cluster".into();
        assert!(
            !app.explorer_catalog()
                .iter()
                .any(|ty| ty.kind == "NodePool")
        );
    }

    #[test]
    fn namespace_deletion_requires_exact_identity_and_can_be_cancelled() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('5'));
        let resource = Box::new(app.current().unwrap().clone());
        app.review_change(
            resource,
            crate::operations::Change::Delete {
                kind: crate::operations::DeleteKind::Namespace,
            },
        );
        for ch in "wrong".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.modal, Some(Modal::ChangeConfirm { .. })));
        assert!(!app.busy);
        press(&mut app, KeyCode::PageDown);
        assert!(matches!(
            app.modal,
            Some(Modal::ChangeConfirm { scroll: 5, .. })
        ));
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none() && !app.busy);
    }

    #[test]
    fn explorer_browses_served_crds_and_workload_actions_require_review() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('9')));
        app.key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.kind, Kind::Custom);
        assert_eq!(app.custom_type.kind, "CustomResourceDefinition");
        assert!(!app.rows.is_empty());
        app.key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.custom_type.kind, "NodePool");
        assert!(!app.custom_type.namespaced);
        assert_eq!(app.current().unwrap().raw["kind"], "NodePool");
        app.key(KeyEvent::from(KeyCode::Char('b')));
        for ch in "cronjob".chars() {
            app.key(KeyEvent::from(KeyCode::Char(ch)));
        }
        app.key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.custom_type.kind, "CronJob");
        app.key(KeyEvent::from(KeyCode::Char(' ')));
        app.key(KeyEvent::from(KeyCode::Down));
        app.key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(
            app.modal,
            Some(Modal::ChangeConfirm {
                change: crate::operations::Change::Suspend { suspend: true },
                ..
            })
        ));
        app.key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::ChangeConfirm { .. })));
        app.key(KeyEvent::from(KeyCode::Esc));
        app.key(KeyEvent::from(KeyCode::Char('4')));
        app.open_actions();
        app.key(KeyEvent::from(KeyCode::Down));
        app.key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(
            app.modal,
            Some(Modal::ChangeInput { scale: true, .. })
        ));
        app.key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::ChangeConfirm { .. })));
    }

    #[test]
    fn network_type_selector_combines_with_text_and_namespace_without_reloading() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('0'));
        app.filter = "gateway".into();
        let count = app.rows.len();
        app.busy = true;
        press(&mut app, KeyCode::Char('b'));
        assert!(
            matches!(&app.modal, Some(Modal::Actions { items, .. }) if items.len() == crate::network::Filter::ALL.len())
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.network_filter, crate::network::Filter::Services);
        assert_eq!(app.visible().len(), 1);
        assert_eq!(app.rows.len(), count);
        assert!(app.busy);
        assert_eq!(app.filter, "gateway");
        app.busy = false;
        app.select_namespace(Some("payments".into()));
        assert_eq!(app.kind, Kind::Network);
        assert_eq!(app.network_filter, crate::network::Filter::Services);
        assert_eq!(app.filter, "gateway");
        assert!(
            app.visible()
                .iter()
                .all(|r| r.raw["kind"] == "Service" && r.namespace.as_deref() == Some("payments"))
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.filter.is_empty());
        assert_eq!(app.network_filter, crate::network::Filter::Services);
        press(&mut app, KeyCode::Char('b'));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.network_filter, crate::network::Filter::All);
        assert_eq!(app.visible().len(), app.rows.len());
    }

    #[test]
    fn network_pages_replace_cached_rows_and_remain_partial_until_completion() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('0'));
        let old = app.rows.clone();
        app.preserving_rows = true;
        let mut refreshed = old[0].clone();
        refreshed.name = "refreshed-first-page".into();
        app.apply_resource_page(backend::ResourcePage {
            target: app.target.clone(),
            kind: Kind::Network,
            rows: vec![refreshed.clone()],
            first: true,
            argo_source: None,
        });
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.rows[0].name, refreshed.name);
        assert!(app.rows_partial && !app.preserving_rows);
        app.apply_resource_page(backend::ResourcePage {
            target: app.target.clone(),
            kind: Kind::Network,
            rows: vec![old[1].clone()],
            first: false,
            argo_source: None,
        });
        assert_eq!(app.rows.len(), 2);
        assert!(app.rows_partial);
        app.complete(Ok(Reply {
            response: Response::Network(Box::new(crate::network::Inventory {
                rows: app.rows.clone(),
                report: "All network sources completed".into(),
                partial: false,
            })),
            warnings: vec![],
        }));
        assert_eq!(app.rows.len(), 2);
        assert!(!app.rows_partial && app.rows_loaded);
    }

    #[test]
    fn network_tab_filters_hostnames_traces_routes_and_keeps_navigation() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.select_namespace(Some("payments".into()));
        press(&mut app, KeyCode::Char('0'));
        assert_eq!(app.kind, Kind::Network);
        assert_eq!(app.tab_index(), 9);
        assert!(!app.rows_partial && !app.failed);
        assert!(
            app.rows
                .iter()
                .all(|r| r.namespace.as_deref() == Some("payments"))
        );
        app.filter = "api.example.invalid".into();
        assert_eq!(app.visible().len(), 1);
        press(&mut app, KeyCode::Char('o'));
        let trace = &app.relations.as_ref().unwrap().2;
        assert!(
            trace.contains("gateway-backend") && trace.contains("targetRef name and UID match")
        );
        press(&mut app, KeyCode::Char('i'));
        assert!(
            matches!(&app.modal, Some(Modal::Text { body, .. }) if body.contains("Scope: payments"))
        );
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Tab);
        assert!(app.view == View::Repos);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Tab);
        assert!(app.view == View::Events);
        press(&mut app, KeyCode::Tab);
        assert!(app.view == View::Rbac);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Tab);
        assert!(app.view == View::Overview);
        press(&mut app, KeyCode::BackTab);
        assert!(app.view == View::Rbac);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::BackTab);
        assert!(app.view == View::Events);
        press(&mut app, KeyCode::BackTab);
        assert!(app.view == View::Repos);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.kind, Kind::Network);
        assert_eq!(app.tab_index(), 9);
    }

    #[test]
    fn relations_load_into_the_inspector_and_sessions_are_disabled_in_demo() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('4')));
        app.key(KeyEvent::from(KeyCode::Char('o')));
        assert!(app.inspector_relations);
        assert!(app.modal.is_none());
        assert!(app.relations.as_ref().unwrap().2.contains("gateway-7cf8d"));
        app.key(KeyEvent::from(KeyCode::Char('v')));
        assert!(!app.inspector_relations);
        for key in ['e', 'p'] {
            app.key(KeyEvent::from(KeyCode::Char('3')));
            app.key(KeyEvent::from(KeyCode::Char(key)));
            assert!(matches!(app.modal, Some(Modal::Text { .. })));
            assert!(app.terminals.is_empty() && app.pending_session.is_none());
            app.key(KeyEvent::from(KeyCode::Esc));
        }
    }
    use crossterm::event::KeyModifiers;

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn every_dashboard_card_opens_its_resource_list_in_scope() {
        let destinations = [
            "nodes",
            "pods",
            "deployments",
            "statefulsets",
            "daemonsets",
            "replicasets",
            "jobs",
            "persistentvolumeclaims",
            "persistentvolumes",
        ];
        assert_eq!(destinations.len(), DashboardCard::ALL.len());
        for (index, plural) in destinations.into_iter().enumerate() {
            let mut app = App::new(None, true, Some("payments".into()));
            app.start(Some("demo-europe".into()));
            for _ in 0..=index {
                press(&mut app, KeyCode::Right);
            }
            assert_eq!(app.dashboard_selected, Some(index));
            press(&mut app, KeyCode::Enter);
            assert!(app.view == View::Resources, "{plural}");
            assert_eq!(app.target.namespace.as_deref(), Some("payments"));
            match app.kind {
                Kind::Custom => assert_eq!(app.custom_type.plural, plural),
                kind => assert_eq!(format!("{kind:?}").to_lowercase(), plural),
            }
        }
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Left);
        assert_eq!(app.dashboard_card(), Some(DashboardCard::Volumes));
        press(&mut app, KeyCode::Right);
        assert_eq!(app.dashboard_card(), Some(DashboardCard::Nodes));
    }

    #[test]
    fn demo_controller_lists_match_their_dashboard_counts() {
        for namespace in [None, Some("payments".to_string())] {
            for card in [3, 4] {
                let mut app = App::new(None, true, namespace.clone());
                app.start(Some("demo-europe".into()));
                let overview = app.overview.as_ref().unwrap();
                let total = if card == 3 {
                    overview.statefulsets.data().unwrap().total
                } else {
                    overview.daemonsets.data().unwrap().total
                };
                app.dashboard_selected = Some(card);
                press(&mut app, KeyCode::Enter);
                assert_eq!(app.rows.len(), total);
            }
        }
    }

    #[test]
    fn dashboard_events_and_rbac_navigation_preserve_scope_and_apply_forms() {
        let mut app = App::new(None, true, Some("payments".into()));
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Right);
        assert_eq!(app.dashboard_selected, Some(0));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.kind, Kind::Nodes);
        assert_eq!(app.target.namespace.as_deref(), Some("payments"));
        press(&mut app, KeyCode::Char('E'));
        assert!(app.view == View::Events);
        assert!(!app.rows.is_empty());
        press(&mut app, KeyCode::Char('F'));
        let Some(Modal::Form(mut form)) = app.modal.take() else {
            panic!("Expected event filter")
        };
        form.fields[0].1 = "Warning".into();
        app.apply_form(&form).unwrap();
        assert!(app.rows.iter().all(|r| r.status == "Warning"));
        form.fields[0].1 = "Invalid".into();
        assert!(app.apply_form(&form).is_err());
        assert_eq!(app.events_filter.event_type.as_deref(), Some("Warning"));
        press(&mut app, KeyCode::Char('B'));
        press(&mut app, KeyCode::Char('F'));
        let Some(Modal::Form(mut form)) = app.modal.take() else {
            panic!("Expected RBAC subject")
        };
        form.fields[1].1 = "alice".into();
        form.fields[3].1 = "developers".into();
        app.apply_form(&form).unwrap();
        assert!(app.view == View::Rbac);
        assert!(!app.rows.is_empty());
        assert!(app.rows[0].raw.to_string().contains("verbs"));
        assert!(!app.warning.is_empty());
    }

    #[test]
    fn numeric_sort_and_reload_keep_selected_uid_and_invalid_reload_keeps_config() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        app.rows[0].name = "worker-10".into();
        app.rows[1].name = "worker-2".into();
        app.selected = 1;
        let selected = app.current().unwrap().uid.clone();
        app.preferences.sorts.insert(
            "nodes".into(),
            crate::views::Sort {
                column: "NAME".into(),
                descending: false,
            },
        );
        app.sort_current_rows();
        assert_eq!(app.rows[0].name, "worker-2");
        assert_eq!(app.current().unwrap().uid, selected);
        let file = tempfile::NamedTempFile::new().unwrap();
        app.views_path = Some(file.path().into());
        std::fs::write(
            file.path(),
            "views:\n  nodes:\n    columns: [NAME, STATUS]\n",
        )
        .unwrap();
        app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(app.current().unwrap().uid, selected);
        let before = serde_yaml_ng::to_string(&app.views_config).unwrap();
        std::fs::write(file.path(), "views: {nodes: {columns: [INVALID]}}").unwrap();
        app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(serde_yaml_ng::to_string(&app.views_config).unwrap(), before);
        assert!(app.status.contains("previous configuration retained"));
    }

    #[test]
    fn diagnostic_export_requires_review_and_does_not_overwrite_existing_file() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('D'));
        let Some(Modal::Form(mut form)) = app.modal.take() else {
            panic!("Expected selection")
        };
        form.fields[0].1 = "info,events".into();
        app.apply_form(&form).unwrap();
        let Some(Modal::Form(mut export)) = app.modal.take() else {
            panic!("Expected redacted preview")
        };
        assert!(export.preview.contains("entries"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bundle.json");
        export.fields[0].1 = path.display().to_string();
        assert!(app.apply_form(&export).is_err());
        assert!(!path.exists());
        export.fields[1].1 = "EXPORT".into();
        app.apply_form(&export).unwrap();
        let bundle: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(bundle["entries"].as_object().unwrap().len(), 2);
        assert!(app.diagnostic_preview.is_none());
        let previous = std::fs::read(&path).unwrap();
        app.diagnostic_preview = Some(Box::new(serde_json::from_value(bundle).unwrap()));
        assert!(app.apply_form(&export).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), previous);
    }

    #[test]
    fn context_picker_filters_while_typing_and_ssh_is_disabled_in_demo() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('c'));
        for ch in "AMERICAS".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.target.context, "demo-americas");
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('s'));
        assert!(app.status.contains("SSH disabled"));
        assert!(app.pending_ssh.is_none());
    }

    #[test]
    fn local_shell_is_disabled_in_demo_and_discards_a_stale_prepared_context() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::F(7));
        assert!(matches!(app.modal, Some(Modal::Text { .. })));
        assert!(app.terminals.is_empty());
        app.modal = None;
        app.local_shell_target = Some(Target {
            context: "previous-context".into(),
            namespace: None,
        });
        app.complete(Ok(Reply {
            response: Response::LocalShell(serde_json::json!({"cluster":"fixture"})),
            warnings: vec![],
        }));
        assert!(app.pending_local.is_none());
        assert!(app.terminals.is_empty());
        assert!(app.warning.contains("Context changed"));
    }

    #[test]
    fn fresh_ssh_node_queues_a_session_without_a_confirmation_modal() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        let node = app.current().unwrap().clone();
        let route =
            serde_json::from_value(serde_json::json!({"transport":"ssh","user":"alice"})).unwrap();
        app.ssh_route = Some((app.target.context.clone(), route, None));
        app.complete(Ok(Reply {
            response: Response::SshNode(Box::new(node.clone())),
            warnings: vec![],
        }));
        assert_eq!(app.pending_ssh.as_ref().unwrap().node, node.name);
        assert!(app.modal.is_none());
        assert!(app.terminals.is_empty());
    }

    #[test]
    fn ssh_command_form_validates_and_pins_context_before_execution() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('S'));
        assert!(matches!(app.modal, Some(Modal::Text { .. })));
        press(&mut app, KeyCode::Esc);
        app.demo = false;
        press(&mut app, KeyCode::Char('S'));
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(matches!(&app.modal, Some(Modal::SshCommand { error, .. }) if !error.is_empty()));
        for ch in "uptime".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        app.target.context = "different-context".into();
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(
            matches!(&app.modal, Some(Modal::SshCommand { error, .. }) if error.contains("Context changed"))
        );
        assert!(app.pending_ssh.is_none() && app.ssh_route.is_none());
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none() && !app.busy);
    }

    #[test]
    fn links_menu_filters_without_changing_or_cancelling_the_current_view() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('0'));
        app.links_config = serde_json::from_value(serde_json::json!({
            "global":[{"name":"Wiki","url":"https://wiki.example.org/"}],
            "contexts":{"demo-europe":[{"name":"Grafana","url":"https://grafana.example.org/"}]}
        }))
        .unwrap();
        app.busy = true;
        press(&mut app, KeyCode::Char('L'));
        assert!(matches!(&app.modal, Some(Modal::Links { items, .. }) if items.len() == 3));
        for ch in "grafana".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert!(matches!(&app.modal, Some(Modal::Links { query, .. }) if query == "grafana"));
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(&app.modal, Some(Modal::Links { notice, .. }) if notice.contains("disabled in demo"))
        );
        assert!(app.browser.is_none() && !app.opening_link);
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none() && app.busy && !app.cancelling && app.kind == Kind::Network);
        app.busy = false;
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('L'));
        assert_eq!(app.filter, "L");
        assert!(app.modal.is_none());
    }

    #[test]
    fn network_links_include_loaded_httpproxies_and_deduplicate_configured_urls() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('0'));
        app.busy = true;
        app.rows_partial = true;
        press(&mut app, KeyCode::Char('L'));
        let Some(Modal::Links { items, notice, .. }) = &app.modal else {
            panic!("Expected links")
        };
        assert!(
            items
                .iter()
                .any(|link| link.scope == "NETWORK" && link.url == "https://api.example.invalid/")
        );
        assert!(notice.contains("PARTIAL"));
        press(&mut app, KeyCode::Esc);
        app.links_config = serde_json::from_value(serde_json::json!({
            "contexts":{"demo-europe":[{"name":"Configured dashboard","url":"https://api.example.invalid/"}]}
        }))
        .unwrap();
        press(&mut app, KeyCode::Char('L'));
        let Some(Modal::Links { items, .. }) = &app.modal else {
            panic!("Expected links")
        };
        assert_eq!(
            items
                .iter()
                .filter(|link| link.url == "https://api.example.invalid/")
                .count(),
            1
        );
        assert_eq!(items[0].name, "Configured dashboard");
        press(&mut app, KeyCode::Esc);
        app.busy = false;
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('L'));
        let Some(Modal::Links { items, .. }) = &app.modal else {
            panic!("Expected links")
        };
        assert!(items.iter().all(|link| link.scope != "NETWORK"));
    }

    #[test]
    fn links_tabs_isolate_personal_global_and_cluster_and_reset_search() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.links_config = serde_json::from_value(serde_json::json!({
            "personal":[{"name":"My board","url":"https://jira.example.org/mine"}],
            "global":[{"name":"Wiki","url":"https://wiki.example.org/"}],
            "contexts":{"demo-europe":[{"name":"Grafana","url":"https://grafana.example.org/"}]}
        }))
        .unwrap();
        press(&mut app, KeyCode::Char('L'));
        assert!(matches!(
            &app.modal,
            Some(Modal::Links {
                tab: crate::links::Tab::Personal,
                ..
            })
        ));
        for ch in "board".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Tab);
        assert!(
            matches!(&app.modal, Some(Modal::Links { tab:crate::links::Tab::Global, query, selected:0, .. }) if query.is_empty())
        );
        press(&mut app, KeyCode::Right);
        assert!(matches!(
            &app.modal,
            Some(Modal::Links {
                tab: crate::links::Tab::Cluster,
                ..
            })
        ));
        press(&mut app, KeyCode::Right);
        assert!(matches!(
            &app.modal,
            Some(Modal::Links {
                tab: crate::links::Tab::Personal,
                ..
            })
        ));
        press(&mut app, KeyCode::BackTab);
        assert!(matches!(
            &app.modal,
            Some(Modal::Links {
                tab: crate::links::Tab::Cluster,
                ..
            })
        ));
    }

    #[test]
    fn themes_preview_cancel_and_confirm_and_log_toggles_during_reads() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.filter = "preserved".into();
        let target = app.target.clone();
        app.busy = true;
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert!(app.show_command_log);
        assert!(app.busy && !app.cancelling && app.pending_navigation.is_none());
        press(&mut app, KeyCode::Char('T'));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.theme, crate::theme::Theme::LinearLight);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.theme, crate::theme::Theme::Linear);
        press(&mut app, KeyCode::Char('T'));
        press(&mut app, KeyCode::Up);
        assert_eq!(app.theme, crate::theme::Theme::Nord);
        press(&mut app, KeyCode::Enter);
        assert!(app.modal.is_none());
        assert_eq!(app.theme, crate::theme::Theme::Nord);
        press(&mut app, KeyCode::Char('T'));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.theme, crate::theme::Theme::Linear);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.theme, crate::theme::Theme::Nord);
        assert_eq!(app.filter, "preserved");
        assert_eq!(app.target.context, target.context);
        assert_eq!(app.target.namespace, target.namespace);
        app.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
        assert!(!app.show_command_log);
    }

    #[test]
    fn utility_action_works_in_an_empty_pod_list_and_requires_explicit_creation() {
        let mut app = App::new(None, true, Some("tools".into()));
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('3'));
        app.rows.clear();
        press(&mut app, KeyCode::Char(' '));
        assert!(
            matches!(&app.modal, Some(Modal::Actions { items, .. }) if items.iter().any(|(_, action)| matches!(action, QuickAction::Utility)))
        );
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.modal, Some(Modal::Text { .. })));
        assert!(app.pending_session.is_none());
        press(&mut app, KeyCode::Esc);
        app.demo = false;
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(&app.modal, Some(Modal::Session { editor }) if editor.title() == "CREATE UTILITY POD" && editor.fields[0].value == "tools")
        );
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(
            matches!(&app.modal, Some(Modal::Session { editor }) if editor.error.contains("RUN"))
        );
        assert!(app.pending_session.is_none() && !app.busy);
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
    }

    #[test]
    fn ssh_destination_confirms_selection_or_uses_manual_ip_during_a_read() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        app.demo = false;
        let uid = app.current().unwrap().uid.clone();
        app.ssh_config = serde_json::from_value(serde_json::json!({"contexts":{
            "demo-europe":{"transport":"ssh"}
        }}))
        .unwrap();
        app.busy = true;
        press(&mut app, KeyCode::Char('s'));
        assert!(
            matches!(&app.modal, Some(Modal::SshConnect { resource:Some(resource), manual:false, .. }) if resource.uid == uid)
        );
        press(&mut app, KeyCode::Tab);
        for ch in "192.0.2.50".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        let plan = app.pending_ssh.as_ref().unwrap();
        assert!(plan.manual_target && plan.address.to_string() == "192.0.2.50");
        assert!(app.modal.is_none() && app.ssh_route.is_none());
        assert!(app.busy && !app.cancelling);
    }

    #[test]
    fn manual_ssh_handles_empty_node_inventory_and_rejects_stale_context() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        app.demo = false;
        app.rows.clear();
        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(
            &app.modal,
            Some(Modal::SshConnect {
                resource: None,
                manual: true,
                ..
            })
        ));
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(matches!(&app.modal, Some(Modal::SshConnect { error, .. }) if !error.is_empty()));
        for ch in "192.0.2.50".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        app.target.context = "different-context".into();
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(
            matches!(&app.modal, Some(Modal::SshConnect { error, .. }) if error.contains("Context changed"))
        );
        assert!(app.pending_ssh.is_none());
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
    }

    #[test]
    fn fresh_ssh_node_retains_the_requested_remote_command() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        let node = app.current().unwrap().clone();
        let route = serde_json::from_value(serde_json::json!({"transport":"ssh"})).unwrap();
        app.ssh_route = Some((app.target.context.clone(), route, Some("ls /tmp".into())));
        app.complete(Ok(Reply {
            response: Response::SshNode(Box::new(node.clone())),
            warnings: vec![],
        }));
        let plan = app.pending_ssh.as_ref().unwrap();
        assert_eq!(plan.node, node.name);
        assert_eq!(plan.remote_command.as_deref(), Some("ls /tmp"));
        assert!(app.terminals.is_empty());
    }

    #[test]
    fn quota_editor_reviews_limits_and_requires_the_namespaced_identity() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('7'));
        assert_eq!(app.kind, Kind::ResourceQuotas);
        assert_eq!(app.tab_index(), 6);
        press(&mut app, KeyCode::Char('e'));
        assert!(matches!(app.modal, Some(Modal::QuotaEdit { .. })));
        app.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(matches!(app.modal, Some(Modal::QuotaConfirm { .. })));
        for ch in "compute-budget".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.modal, Some(Modal::QuotaConfirm { .. })));
        assert!(!app.busy);
    }

    #[test]
    fn demo_navigation_filter_and_logs_work_without_a_worker() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.rows.len(), 2);
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('/'));
        for ch in "CrashLoop".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(app.visible().len(), 1);
        assert_eq!(
            app.current().unwrap().namespace.as_deref(),
            Some("payments")
        );
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('l'));
        let Some(Modal::LogStream(viewer)) = &app.modal else {
            panic!("l opens the live log viewer");
        };
        assert_eq!(viewer.stream.spec.namespace, "payments");
        press(&mut app, KeyCode::Char('f'));
        for ch in "error".chars() {
            press(&mut app, KeyCode::Char(ch));
        }
        press(&mut app, KeyCode::Esc);
        let Some(Modal::LogStream(viewer)) = &app.modal else {
            panic!("Esc while typing a filter keeps the viewer open");
        };
        assert_eq!(
            (viewer.query.filter.as_str(), viewer.editing),
            ("error", None)
        );
        press(&mut app, KeyCode::Char(' '));
        assert!(matches!(&app.modal, Some(Modal::LogStream(viewer)) if viewer.paused.is_some()));
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        assert!(app.status.contains("kubectl stopped"));
    }

    #[test]
    fn a_reply_arriving_during_live_logs_keeps_the_viewer_and_shows_its_dialog_after() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('l'));
        press(&mut app, KeyCode::Char(' '));
        // A read that was in flight when the viewer opened now fails.
        app.busy = true;
        app.complete(Err(anyhow::anyhow!("connection refused")));
        assert!(
            matches!(&app.modal, Some(Modal::LogStream(viewer)) if viewer.paused.is_some()),
            "the viewer and its pause stay"
        );
        assert!(!app.busy);
        assert!(app.status.contains("Request failed"));
        press(&mut app, KeyCode::Esc);
        assert!(
            matches!(&app.modal, Some(Modal::Text { title, body, .. })
                if title == "Request failed" && body.contains("connection refused")),
            "the held dialog shows once the viewer closes"
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
    }

    #[test]
    fn wrong_confirmation_never_dispatches_and_exit_is_blocked_during_mutations() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        app.demo = false;
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('y'));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        assert!(!app.busy);
        press(&mut app, KeyCode::Esc);
        app.mutating = true;
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.should_quit);
    }

    #[test]
    fn inspector_mode_switch_preserves_selection_and_full_json() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('3'));
        let uid = app.current().unwrap().uid.clone();
        app.details_scroll = 15;
        press(&mut app, KeyCode::Char('v'));
        assert!(app.inspector_raw);
        assert_eq!(app.details_scroll, 0);
        assert_eq!(app.current().unwrap().uid, uid);
        press(&mut app, KeyCode::Char('v'));
        assert!(!app.inspector_raw);
        press(&mut app, KeyCode::F(3));
        let Some(Modal::Text { body, .. }) = &app.modal else {
            panic!("full JSON should remain available");
        };
        let raw: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(raw["metadata"]["uid"], uid);
    }

    #[test]
    fn arrows_scroll_the_focused_inspector_without_changing_node() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        let uid = app.current().unwrap().uid.clone();
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Down);
        assert!(app.inspector_focused);
        assert_eq!(app.details_scroll, 1);
        assert_eq!(app.current().unwrap().uid, uid);
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Down);
        assert!(!app.inspector_focused);
        assert_ne!(app.current().unwrap().uid, uid);
    }

    #[test]
    fn cache_restores_resource_views_without_fetching_and_keeps_namespaces_separate() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        app.rows[0].name = "cached-node".into();
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.rows[0].name, "cached-node");
        assert!(app.status.starts_with("Cached"));
        assert!(!app.busy);
        app.select_namespace(Some("other".into()));
        press(&mut app, KeyCode::Char('2'));
        assert!(!app.rows.iter().any(|row| row.name == "cached-node"));
    }

    #[test]
    fn streamed_pages_are_partial_scoped_and_become_complete_only_on_final_response() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('3'));
        let rows = app.rows.clone();
        app.rows.clear();
        app.rows_loaded = false;
        app.refresh_selection = None;
        app.apply_resource_page(backend::ResourcePage {
            target: app.target.clone(),
            kind: Kind::Pods,
            rows: vec![rows[0].clone()],
            first: true,
            argo_source: None,
        });
        assert_eq!(app.rows.len(), 1);
        assert!(app.rows_partial);
        let mut other = app.target.clone();
        other.context = "another-cluster".into();
        app.apply_resource_page(backend::ResourcePage {
            target: other,
            kind: Kind::Pods,
            rows: vec![rows[1].clone()],
            first: false,
            argo_source: None,
        });
        assert_eq!(app.rows.len(), 1);
        app.apply_resource_page(backend::ResourcePage {
            target: app.target.clone(),
            kind: Kind::Pods,
            rows: vec![rows[1].clone()],
            first: false,
            argo_source: None,
        });
        assert_eq!(app.rows.len(), 2);
        assert!(app.rows_partial);
        app.complete(Ok(Reply {
            response: Response::Rows(rows),
            warnings: vec![],
        }));
        assert!(!app.rows_partial);
        assert!(app.rows_loaded);
    }

    #[test]
    fn command_menu_prepares_scoped_commands_without_executing_or_touching_clipboard() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        press(&mut app, KeyCode::Char('2'));
        let name = app.current().unwrap().name.clone();
        press(&mut app, KeyCode::Char(':'));
        let Some(Modal::Commands { items, .. }) = &app.modal else {
            panic!("Expected command menu");
        };
        assert!(items.iter().any(|(label, command)| label == "Describe"
            && command.contains(&name)
            && command.contains("--context=demo-europe")));
        assert!(app.clipboard.is_none());
        assert!(!app.busy);
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
    }

    #[test]
    fn startup_waits_for_an_explicit_context_before_fetching_overview() {
        let mut app = App::new(None, true, None);
        app.start(None);
        assert!(app.target.context.is_empty());
        assert!(app.overview.is_none());
        assert!(matches!(
            app.modal,
            Some(Modal::Picker { contexts: true, .. })
        ));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.target.context, "demo-europe");
        assert!(app.overview.is_some());
        assert!(!app.busy);
    }

    #[test]
    fn overview_selects_warning_groups_and_keeps_snapshot_access() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        let mut events = app
            .overview
            .as_ref()
            .unwrap()
            .events
            .data()
            .unwrap()
            .clone();
        let mut other = events[0].clone();
        other.namespace = "other".into();
        events.push(other);
        app.overview.as_mut().unwrap().events =
            crate::metrics::Availability::Available { data: events };
        press(&mut app, KeyCode::End);
        assert_eq!(app.selected, 1);
        press(&mut app, KeyCode::PageDown);
        assert!(app.details_scroll > 0);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.selected, 0);
        assert_eq!(app.details_scroll, 0);
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(&app.modal,Some(Modal::Text {body,..}) if body.contains("sampled events"))
        );
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::F(3));
        assert!(matches!(&app.modal,Some(Modal::Text {title,..}) if title=="Overview snapshot"));
    }

    #[test]
    fn navigation_preempts_reads_and_latest_key_wins_but_mutations_are_protected() {
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.busy = true;
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('c'));
        assert!(app.cancelling);
        app.complete(Err(anyhow::anyhow!("cancelled")));
        assert!(matches!(
            app.modal,
            Some(Modal::Picker { contexts: true, .. })
        ));
        assert!(!app.cancelling);
        press(&mut app, KeyCode::Esc);
        app.busy = true;
        press(&mut app, KeyCode::Char('4'));
        app.complete(Err(anyhow::anyhow!("cancelled")));
        assert!(app.view == View::Resources);
        assert_eq!(app.kind, Kind::Deployments);
        app.busy = true;
        app.mutating = true;
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('c'));
        assert!(!app.cancelling);
        assert!(app.pending_navigation.is_none());
        assert_eq!(app.kind, Kind::Deployments);
        assert!(app.status.contains("mutation"));
    }
}
