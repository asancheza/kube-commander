use std::{collections::VecDeque, sync::mpsc::TryRecvError, time::Instant};

use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    backend::{self, Action, Reply, Request, Response, Target, Worker},
    metrics::{HistoryRange, MetricsSnapshot, Overview},
    model::{Kind, Resource},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Overview,
    Resources,
    Metrics,
}

pub enum Modal {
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
        items: Vec<(String, Option<Action>)>,
        selected: usize,
    },
    Commands {
        items: Vec<(String, String)>,
        selected: usize,
    },
}

pub struct ClipboardNotice {
    pub message: String,
    pub error: bool,
    pub at: Instant,
}

pub struct App {
    pub ssh_config: crate::ssh::Config,
    pub pending_ssh: Option<crate::ssh::Plan>,
    pub terminals: Vec<crate::ssh_terminal::Session>,
    pub terminal_selected: usize,
    pub terminal_focused: bool,
    local_shell_target: Option<Target>,
    pending_local: Option<(Target, serde_json::Value)>,
    ssh_route: Option<(String, crate::ssh::Route)>,
    pub target: Target,
    pub contexts: Vec<String>,
    pub kind: Kind,
    pub view: View,
    pub overview: Option<Box<Overview>>,
    pub metrics: Option<Box<MetricsSnapshot>>,
    pub argo_sources: Vec<crate::argo::Source>,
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
    pub should_quit: bool,
    pub tick: usize,
    pub kubeconfig: Option<std::path::PathBuf>,
    pub clipboard_notice: Option<ClipboardNotice>,
    clipboard: Option<crate::clipboard::ClipboardWorker>,
    pending_navigation: Option<KeyEvent>,
    worker: Option<Worker>,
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
        Self {
            ssh_config: crate::ssh::Config::default(),
            pending_ssh: None,
            terminals: vec![],
            terminal_selected: 0,
            terminal_focused: false,
            local_shell_target: None,
            pending_local: None,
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
            argo_sources: vec![],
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

    pub fn visible(&self) -> Vec<&Resource> {
        if self.filter.is_empty() {
            return self.rows.iter().collect();
        }
        let query = self.filter.to_lowercase();
        self.rows
            .iter()
            .filter(|row| {
                format!("{} {} {}", row.identity(), row.status, row.summary)
                    .to_lowercase()
                    .contains(&query)
            })
            .collect()
    }

    pub fn current(&self) -> Option<&Resource> {
        if self.view != View::Resources {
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
            View::Resources => self.visible().len(),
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
        if matches!(&request, Request::Fetch { .. }) {
            self.refresh_selection = self.current().map(|row| row.uid.clone());
            self.preserving_rows = self.rows_loaded && !self.rows_partial;
            self.rows_partial = !self.preserving_rows;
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
            Request::Mutate { .. } | Request::UpdateQuota { .. }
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
        self.tick = self.tick.wrapping_add(1);
        let mut finished = vec![];
        for (index, session) in self.terminals.iter_mut().enumerate() {
            let done = match session.poll() {
                Ok(done) => done,
                Err(error) => {
                    session.error = Some(format!("{error:#}"));
                    false
                }
            };
            if done {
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
        if self.preserving_rows {
            return;
        }
        if page.first {
            self.rows.clear();
        }
        self.rows.extend(page.rows);
        self.rows_partial = true;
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

    fn complete(&mut self, result: Result<Reply>) {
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
                            let (context, route) =
                                self.ssh_route.take().context("No pending SSH route")?;
                            ensure!(
                                context == self.target.context,
                                "SSH context changed; retry from Nodes"
                            );
                            crate::ssh::Plan::new(context, &resource, route)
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

    pub fn refresh(&mut self) {
        if self.busy {
            return;
        }
        if self.target.context.is_empty() {
            self.start(None);
        } else {
            let request = match self.view {
                View::Overview => Request::Overview {
                    target: self.target.clone(),
                },
                View::Metrics => Request::Metrics {
                    target: self.target.clone(),
                    range: self.history_range,
                },
                View::Resources => Request::Fetch {
                    target: self.target.clone(),
                    kind: self.kind,
                },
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
        self.rows_partial = partial;
        self.rows_loaded = !partial;
        self.rows_updated = Instant::now();
        self.selected = identity
            .and_then(|uid| self.visible().iter().position(|row| row.uid == uid))
            .unwrap_or(self.selected)
            .min(self.visible().len().saturating_sub(1));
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
            || self.kind == Kind::Argo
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
            View::Overview => 0,
            View::Resources if self.kind == Kind::ResourceQuotas => 6,
            View::Resources if self.kind == Kind::Argo => 7,
            View::Resources => self.kind.index() + 1,
            View::Metrics => 5,
        }
    }

    fn select_tab(&mut self, index: usize) {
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
        self.filter.clear();
        self.kind = Kind::Pods;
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
        if self.kind == Kind::Pods
            && !self.busy
            && let Some(resource) = self.current().cloned()
        {
            self.dispatch(
                Request::Logs {
                    target: self.target.clone(),
                    resource,
                },
                "Loading logs…",
            );
        }
    }

    fn start_ssh(&mut self) {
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
        let Some(resource) = self.current().cloned() else {
            return;
        };
        match self.ssh_config.route(&self.target.context) {
            Ok(route) => {
                self.ssh_route = Some((self.target.context.clone(), route));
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
        if let Some(plan) = self.pending_ssh.take() {
            self.status = format!("SSH · {}", plan.preview());
            match crate::ssh_terminal::Session::start(plan, cols, rows) {
                Ok(session) => {
                    self.terminals.push(session);
                    self.terminal_selected = self.terminals.len() - 1;
                    self.terminal_focused = true;
                }
                Err(error) => self.terminal_failed("SSH", error),
            }
        }
        if let Some((target, context)) = self.pending_local.take() {
            match crate::ssh_terminal::Session::local(
                target,
                context,
                self.kubeconfig.as_deref(),
                cols,
                rows,
            ) {
                Ok(session) => {
                    self.terminals.push(session);
                    self.terminal_selected = self.terminals.len() - 1;
                    self.terminal_focused = true;
                    self.status =
                        "Local shell ready · commands run with your local permissions".into();
                }
                Err(error) => self.terminal_failed("Local shell", error),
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

    fn open_actions(&mut self) {
        if self.busy || self.current().is_none() {
            return;
        }
        let items: Vec<(String, Option<Action>)> = match self.kind {
            Kind::Nodes => [Action::Cordon, Action::Uncordon, Action::Drain]
                .iter()
                .map(|a| (a.label().to_owned(), Some(*a)))
                .chain(std::iter::once((
                    "SSH · configured bastion / Teleport".into(),
                    None,
                )))
                .collect(),
            Kind::Pods => vec![("View pod logs".into(), None)],
            Kind::Deployments => vec![(Action::Restart.label().into(), Some(Action::Restart))],
            Kind::Namespaces => vec![("Use this namespace".into(), None)],
            Kind::ResourceQuotas => vec![("Edit namespace quota limits".into(), None)],
            Kind::Argo => vec![("Inspect Argo resource JSON (read-only)".into(), None)],
        };
        self.modal = Some(Modal::Actions { items, selected: 0 });
    }

    pub fn key(&mut self, key: KeyEvent) {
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
                KeyCode::Char('1'..='8' | 'c' | 'n' | 'a') | KeyCode::Tab | KeyCode::BackTab
            )
        {
            if !self.cancelling
                && matches!(key.code,KeyCode::Char(ch) if ch.to_digit(10).is_some_and(|number|number as usize==self.tab_index()+1))
            {
                return;
            }
            if self.mutating {
                self.status = "A mutation is running · wait for its result before switching".into();
            } else {
                self.pending_navigation = Some(key);
                if let Some(worker) = &self.worker {
                    worker.cancel_read();
                }
                self.cancelling = true;
                self.status =
                    "Switching view… stopping the current read (HTTP may take up to 8s)".into();
            }
            return;
        }
        match key.code {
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
                    match backend::prepared_commands(
                        &self.target,
                        self.kind,
                        resource,
                        self.kubeconfig.as_deref(),
                    ) {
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
            KeyCode::Right if self.view == View::Resources => self.inspector_focused = true,
            KeyCode::Char('v') if self.view == View::Resources => {
                self.inspector_raw = !self.inspector_raw;
                self.details_scroll = 0;
            }
            KeyCode::Char('s') if self.view == View::Resources && self.kind == Kind::Nodes => {
                self.start_ssh()
            }
            KeyCode::Left => self.inspector_focused = false,
            KeyCode::F(6) if self.view == View::Resources => {
                self.inspector_focused = !self.inspector_focused
            }
            KeyCode::Down | KeyCode::Char('j') if self.inspector_focused => {
                self.details_scroll = self.details_scroll.saturating_add(1)
            }
            KeyCode::Up | KeyCode::Char('k') if self.inspector_focused => {
                self.details_scroll = self.details_scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(self.selection_len().saturating_sub(1));
            }
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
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
            KeyCode::Char(ch @ '1'..='8') => self.select_tab((ch as u8 - b'1') as usize),
            KeyCode::Tab => self.select_tab((self.tab_index() + 1) % 8),
            KeyCode::BackTab => self.select_tab((self.tab_index() + 7) % 8),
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
                self.metric_sort_memory = !self.metric_sort_memory;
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
                    body: HELP.into(),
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

    fn modal_key(&mut self, key: KeyEvent) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };
        if key.code == KeyCode::Esc {
            return;
        }
        match &mut modal {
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
                        if let Some(action) = action {
                            self.action(*action);
                        } else if self.kind == Kind::Nodes {
                            self.start_ssh();
                        } else if self.kind == Kind::Pods {
                            self.logs();
                        } else if self.kind == Kind::ResourceQuotas {
                            self.edit_quota();
                        } else if self.kind == Kind::Argo {
                            self.key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
                        } else if let Some(resource) = self.current() {
                            self.select_namespace(Some(resource.name.clone()));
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
  Overview         Arrows select warning groups; Enter detail; F3 full snapshot
  y / Y            Copy resource name / namespace/name to system clipboard
  :                Prepare scoped kubectl commands; Enter copies, never executes
  2 / 3 / 4 / 5    Nodes / Pods / Deployments / Namespaces
  7                Namespace ResourceQuotas; e edits limits
  8                Argo: Applications, ApplicationSets, Workflows (read-only)
  i (Argo)         API discovery, source counts and individual permission errors
  i (Overview)     Detected component hints and evidence
  Tab / Shift+Tab  Next / previous view
  j k / arrows     Select resource
  g G              First / last resource
  /                Filter by name, namespace or status
  Enter / F3       Full JSON details (namespace: select it)
  PgUp / PgDn      Scroll inspector or open text
  Right / Left     Focus inspector / resource list
  F6               Toggle list / inspector focus; arrows scroll active pane
  v                Toggle readable summary / raw JSON in the inspector
  s (Nodes)        Interactive SSH using the route in --ssh-config
  t / s            Metrics: group nodes/namespaces/pods; sort CPU/RAM
  h / [ / ]        Metrics: history range; previous/next chart
  f                Metrics: show configured Grafana link

TERMINALS (TUI ONLY)
  F7               Open local shell / toggle terminal and resource focus
  F8               New local shell tab (up to 8 local/SSH tabs)
  Ctrl+PgUp/PgDn   Switch terminal tabs while terminal is focused
  Ctrl+]           Close focused terminal tab
  Ctrl+C / Esc     Passed to the focused terminal, not application shortcuts
  Local tabs       Start with selected context/namespace; all namespaces uses default
  Caution          Full local/SSH shell permissions; no mutation confirmations
  Exit             Quitting the TUI closes its terminal sessions

CLUSTER
  c                Search and switch kubeconfig context
  n                Search and choose namespace
  a                All namespaces (opens Pods)
  r / F5           Refresh

ACTIONS
  Space / F2       Actions for selected resource
  x / u / d        Cordon / uncordon / drain node
  l                Pod logs (last 300 lines per container)
  R                Restart deployment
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
    use crossterm::event::KeyModifiers;

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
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
        app.ssh_route = Some((app.target.context.clone(), route));
        app.complete(Ok(Reply {
            response: Response::SshNode(Box::new(node.clone())),
            warnings: vec![],
        }));
        assert_eq!(app.pending_ssh.as_ref().unwrap().node, node.name);
        assert!(app.modal.is_none());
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
        assert!(matches!(app.modal, Some(Modal::Text { .. })));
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
