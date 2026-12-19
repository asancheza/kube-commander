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

#[derive(Subcommand)]
pub enum Command {
    /// Application version, configuration paths, theme and dependencies; no cluster calls
    Info,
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
    Metrics,
    /// List Normal/Warning events with explicit filters
    Events(EventArgs),
    /// Trace RBAC bindings and roles; not a full authorization decision
    Rbac(SubjectArgs),
    /// Bounded pod log snapshot
    Logs { name: String },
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
    let context = options
        .context
        .or_else(|| options.demo.then(|| "demo-europe".into()))
        .context("Noninteractive queries require --context CONTEXT (or --demo)")?;
    ensure!(!context.is_empty(), "An explicit context is required");
    let target = Target {
        context,
        namespace: options.namespace,
    };
    let backend = Backend::new(options.kubeconfig, Arc::new(AtomicBool::new(false)))
        .with_prometheus(options.prometheus);
    let execute = |request| {
        if options.demo {
            backend::demo(request)
        } else {
            backend.execute(request)
        }
    };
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
        Command::Metrics => (
            Request::Metrics {
                target: target.clone(),
                range: crate::metrics::HistoryRange::Hour,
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
        Command::Logs { name } => {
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
            (
                Request::Logs {
                    target: target.clone(),
                    resource: row,
                },
                None,
                None,
                None,
            )
        }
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
