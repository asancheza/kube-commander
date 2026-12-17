use std::{
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{Kind, demo_resources, resources};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Availability<T> {
    Loading,
    Partial { data: T },
    Available { data: T },
    Unavailable { reason: String },
}

impl<T> Availability<T> {
    pub fn from_result(result: Result<T>) -> Self {
        match result {
            Ok(data) => Self::Available { data },
            Err(error) => Self::Unavailable {
                reason: format!("{error:#}"),
            },
        }
    }

    pub fn data(&self) -> Option<&T> {
        match self {
            Self::Available { data } | Self::Partial { data } => Some(data),
            Self::Loading | Self::Unavailable { .. } => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unavailable { reason } => Some(reason),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading | Self::Partial { .. })
    }

    pub fn is_partial(&self) -> bool {
        matches!(self, Self::Partial { .. })
    }

    fn finish_loading(&mut self, reason: &str) {
        if self.is_loading() {
            *self = Self::Unavailable {
                reason: reason.into(),
            };
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Usage {
    pub name: String,
    pub namespace: Option<String>,
    pub cpu_cores: f64,
    pub memory_bytes: f64,
    pub timestamp: String,
    pub window: String,
}

impl Usage {
    pub fn identity(&self) -> String {
        self.namespace
            .as_ref()
            .map_or_else(|| self.name.clone(), |ns| format!("{ns}/{}", self.name))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Totals {
    pub cpu_cores: f64,
    pub memory_bytes: f64,
    pub allocatable_cpu: f64,
    pub allocatable_memory: f64,
    pub reported_nodes: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct LiveMetrics {
    pub nodes: Availability<Vec<Usage>>,
    pub pods: Availability<Vec<Usage>>,
    pub total: Availability<Totals>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NodeSummary {
    pub total: usize,
    pub ready: usize,
    pub cordoned: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct PodSummary {
    pub total: usize,
    pub pending: usize,
    pub failed: usize,
    pub unhealthy: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeploymentSummary {
    pub total: usize,
    pub progressing: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ClusterEvent {
    pub timestamp: String,
    pub namespace: String,
    pub object: String,
    pub reason: String,
    pub message: String,
}

pub struct WarningGroup {
    pub namespace: String,
    pub reason: String,
    pub count: usize,
    pub latest: ClusterEvent,
}

pub fn warning_groups(events: &[ClusterEvent]) -> Vec<WarningGroup> {
    let mut groups = BTreeMap::<(String, String), WarningGroup>::new();
    for event in events {
        let group = groups
            .entry((event.namespace.clone(), event.reason.clone()))
            .or_insert_with(|| WarningGroup {
                namespace: event.namespace.clone(),
                reason: event.reason.clone(),
                count: 0,
                latest: event.clone(),
            });
        group.count += 1;
        if event.timestamp > group.latest.timestamp {
            group.latest = event.clone();
        }
    }
    let mut result: Vec<_> = groups.into_values().collect();
    result.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.latest.timestamp.cmp(&a.latest.timestamp))
    });
    result
}

#[derive(Clone, Debug, Serialize)]
pub struct ClusterInfo {
    pub name: Availability<String>,
    pub version: Availability<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Overview {
    pub cluster: ClusterInfo,
    pub components: Availability<Vec<crate::components::Component>>,
    pub nodes: Availability<NodeSummary>,
    pub pods: Availability<PodSummary>,
    pub deployments: Availability<DeploymentSummary>,
    pub events: Availability<Vec<ClusterEvent>>,
    pub live: LiveMetrics,
}

impl Overview {
    pub fn loading() -> Self {
        Self {
            cluster: ClusterInfo {
                name: Availability::Loading,
                version: Availability::Loading,
            },
            components: Availability::Loading,
            nodes: Availability::Loading,
            pods: Availability::Loading,
            deployments: Availability::Loading,
            events: Availability::Loading,
            live: LiveMetrics {
                nodes: Availability::Loading,
                pods: Availability::Loading,
                total: Availability::Loading,
            },
        }
    }

    pub fn progress(&self) -> (usize, usize) {
        let pending = [
            self.cluster.name.is_loading(),
            self.cluster.version.is_loading(),
            self.nodes.is_loading(),
            self.pods.is_loading(),
            self.deployments.is_loading(),
            self.events.is_loading(),
            self.live.nodes.is_loading(),
            self.live.pods.is_loading(),
        ];
        (
            pending.iter().filter(|&&loading| !loading).count(),
            pending.len(),
        )
    }

    pub fn finish_loading(&mut self, reason: &str) {
        self.cluster.name.finish_loading(reason);
        self.cluster.version.finish_loading(reason);
        self.components.finish_loading(reason);
        self.nodes.finish_loading(reason);
        self.pods.finish_loading(reason);
        self.deployments.finish_loading(reason);
        self.events.finish_loading(reason);
        self.live.nodes.finish_loading(reason);
        self.live.pods.finish_loading(reason);
        self.live.total.finish_loading(reason);
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub enum HistoryRange {
    #[default]
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "6h")]
    SixHours,
    #[serde(rename = "24h")]
    Day,
}

impl HistoryRange {
    pub fn seconds(self) -> u64 {
        match self {
            Self::Hour => 3600,
            Self::SixHours => 21600,
            Self::Day => 86400,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Hour => "1h",
            Self::SixHours => "6h",
            Self::Day => "24h",
        }
    }
    pub fn next(self) -> Self {
        match self {
            Self::Hour => Self::SixHours,
            Self::SixHours => Self::Day,
            Self::Day => Self::Hour,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Point {
    pub timestamp: f64,
    pub value: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TimeSeries {
    pub label: String,
    pub unit: String,
    pub query: String,
    pub samples: Availability<Vec<Point>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct History {
    pub range: HistoryRange,
    pub series: Availability<Vec<TimeSeries>>,
    pub grafana_url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetricsSnapshot {
    pub live: LiveMetrics,
    pub history: History,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_secs()
}

pub fn quantity(value: &str) -> Result<f64> {
    let suffixes = [
        ("Ki", 1024_f64),
        ("Mi", 1024_f64.powi(2)),
        ("Gi", 1024_f64.powi(3)),
        ("Ti", 1024_f64.powi(4)),
        ("Pi", 1024_f64.powi(5)),
        ("Ei", 1024_f64.powi(6)),
        ("n", 1e-9),
        ("u", 1e-6),
        ("m", 1e-3),
        ("k", 1e3),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    let (number, factor) = suffixes
        .iter()
        .find_map(|(suffix, factor)| value.strip_suffix(suffix).map(|number| (number, *factor)))
        .unwrap_or((value, 1.0));
    let parsed = number
        .parse::<f64>()
        .with_context(|| format!("Invalid Kubernetes quantity '{value}'"))?
        * factor;
    ensure!(
        parsed.is_finite() && parsed >= 0.0,
        "Invalid Kubernetes quantity '{value}'"
    );
    Ok(parsed)
}

fn field<'a>(value: &'a Value, pointer: &str) -> Result<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing {pointer} in metrics response"))
}

pub fn items(value: &Value) -> Result<&Vec<Value>> {
    value["items"]
        .as_array()
        .context("Kubernetes returned no items list")
}

pub fn parse_usage(value: &Value, pods: bool) -> Result<Vec<Usage>> {
    let mut result = Vec::new();
    let mut identities = BTreeSet::new();
    for item in items(value)? {
        let usages: Vec<&Value> = if pods {
            let containers = item["containers"]
                .as_array()
                .context("PodMetrics has no containers")?;
            ensure!(
                !containers.is_empty(),
                "PodMetrics has an empty container list"
            );
            containers
                .iter()
                .map(|container| &container["usage"])
                .collect()
        } else {
            vec![&item["usage"]]
        };
        let mut cpu_cores = 0.0;
        let mut memory_bytes = 0.0;
        for usage in usages {
            cpu_cores += quantity(field(usage, "/cpu")?)?;
            memory_bytes += quantity(field(usage, "/memory")?)?;
        }
        let usage = Usage {
            name: field(item, "/metadata/name")?.into(),
            namespace: if pods {
                Some(field(item, "/metadata/namespace")?.into())
            } else {
                None
            },
            cpu_cores,
            memory_bytes,
            timestamp: field(item, "/timestamp")?.into(),
            window: field(item, "/window")?.into(),
        };
        ensure!(
            identities.insert(usage.identity()),
            "Duplicate metrics for {}",
            usage.identity()
        );
        result.push(usage);
    }
    result.sort_by(|a, b| b.cpu_cores.total_cmp(&a.cpu_cores));
    Ok(result)
}

fn totals(nodes: &Value, usage: &[Usage]) -> Result<Totals> {
    let mut expected = BTreeSet::new();
    let mut allocatable_cpu = 0.0;
    let mut allocatable_memory = 0.0;
    for node in items(nodes)? {
        expected.insert(field(node, "/metadata/name")?.to_owned());
        allocatable_cpu += quantity(field(node, "/status/allocatable/cpu")?)?;
        allocatable_memory += quantity(field(node, "/status/allocatable/memory")?)?;
    }
    let reported: BTreeSet<String> = usage.iter().map(|u| u.name.clone()).collect();
    ensure!(!expected.is_empty(), "No nodes to measure");
    ensure!(
        expected == reported,
        "Incomplete node metrics: {} reporting, {} nodes in inventory. Cluster totals unavailable.",
        reported.len(),
        expected.len()
    );
    Ok(Totals {
        cpu_cores: usage.iter().map(|u| u.cpu_cores).sum(),
        memory_bytes: usage.iter().map(|u| u.memory_bytes).sum(),
        allocatable_cpu,
        allocatable_memory,
        reported_nodes: usage.len(),
    })
}

pub fn live(inventory: &Result<Value>, nodes: Result<Value>, pods: Result<Value>) -> LiveMetrics {
    let mut live = node_live(inventory, nodes);
    live.pods = Availability::from_result(pods.and_then(|value| parse_usage(&value, true)));
    live
}

pub fn node_live(inventory: &Result<Value>, nodes: Result<Value>) -> LiveMetrics {
    let nodes = Availability::from_result(nodes.and_then(|value| parse_usage(&value, false)));
    let total = Availability::from_result((|| {
        let inventory = inventory
            .as_ref()
            .map_err(|e| anyhow!("Node inventory unavailable: {e:#}"))?;
        let usage = nodes
            .data()
            .ok_or_else(|| anyhow!("{}", nodes.reason().unwrap_or("Node metrics unavailable")))?;
        totals(inventory, usage)
    })());
    LiveMetrics {
        nodes,
        pods: Availability::Loading,
        total,
    }
}

pub fn node_summary(value: &Value) -> Result<NodeSummary> {
    let rows = resources(Kind::Nodes, value.clone())?;
    Ok(NodeSummary {
        total: rows.len(),
        ready: rows
            .iter()
            .filter(|r| r.status.starts_with("Ready"))
            .count(),
        cordoned: rows
            .iter()
            .filter(|r| r.raw["spec"]["unschedulable"] == true)
            .count(),
    })
}

pub fn pod_summary(value: &Value) -> Result<PodSummary> {
    let rows = resources(Kind::Pods, value.clone())?;
    Ok(PodSummary {
        total: rows.len(),
        pending: rows
            .iter()
            .filter(|r| r.raw["status"]["phase"] == "Pending")
            .count(),
        failed: rows
            .iter()
            .filter(|r| r.raw["status"]["phase"] == "Failed")
            .count(),
        unhealthy: rows
            .iter()
            .filter(|r| !matches!(r.status.as_str(), "Running" | "Succeeded"))
            .count(),
    })
}

pub fn deployment_summary(value: &Value) -> Result<DeploymentSummary> {
    let rows = resources(Kind::Deployments, value.clone())?;
    Ok(DeploymentSummary {
        total: rows.len(),
        progressing: rows.iter().filter(|r| r.status != "Available").count(),
    })
}

pub fn events(value: Value) -> Result<Vec<ClusterEvent>> {
    let mut rows = Vec::new();
    for event in items(&value)? {
        rows.push(ClusterEvent {
            timestamp: [
                "/lastTimestamp",
                "/eventTime",
                "/metadata/creationTimestamp",
            ]
            .iter()
            .find_map(|p| event.pointer(p).and_then(Value::as_str))
            .unwrap_or("unknown")
            .into(),
            namespace: field(event, "/metadata/namespace")?.into(),
            object: field(event, "/involvedObject/name")?.into(),
            reason: field(event, "/reason")?.into(),
            message: event["message"].as_str().unwrap_or("(no message)").into(),
        });
    }
    rows.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    rows.truncate(20);
    Ok(rows)
}

pub fn namespace_usage(pods: &[Usage]) -> Vec<Usage> {
    let mut groups = BTreeMap::<String, Usage>::new();
    for pod in pods {
        let namespace = pod.namespace.as_deref().unwrap_or("(unknown)");
        let group = groups.entry(namespace.into()).or_insert_with(|| Usage {
            name: namespace.into(),
            namespace: None,
            cpu_cores: 0.0,
            memory_bytes: 0.0,
            timestamp: "reported pods only".into(),
            window: String::new(),
        });
        group.cpu_cores += pod.cpu_cores;
        group.memory_bytes += pod.memory_bytes;
    }
    let mut groups: Vec<Usage> = groups.into_values().collect();
    groups.sort_by(|a, b| b.cpu_cores.total_cmp(&a.cpu_cores));
    groups
}

pub fn demo_overview(namespace: Option<&str>) -> Overview {
    let mut node_items: Vec<Value> = demo_resources(Kind::Nodes, None)
        .into_iter()
        .map(|r| r.raw)
        .collect();
    for node in &mut node_items {
        node["status"]["allocatable"] = json!({"cpu":"8","memory":"32Gi"});
    }
    let nodes = json!({"items":node_items});
    let node_metrics = json!({"items":[
        {"metadata":{"name":"worker-eu-01"},"timestamp":"2026-12-14T18:00:00Z","window":"30s","usage":{"cpu":"2450m","memory":"12Gi"}},
        {"metadata":{"name":"worker-eu-02"},"timestamp":"2026-12-14T18:00:00Z","window":"30s","usage":{"cpu":"1300m","memory":"8Gi"}}
    ]});
    let all_pods = json!({"items":[
        {"metadata":{"name":"gateway-7cf8d-4x2p","namespace":"default"},"timestamp":"2026-12-14T18:00:00Z","window":"30s","containers":[{"usage":{"cpu":"250m","memory":"256Mi"}}]},
        {"metadata":{"name":"payments-64dc9-j8nf","namespace":"payments"},"timestamp":"2026-12-14T18:00:00Z","window":"30s","containers":[{"usage":{"cpu":"150m","memory":"512Mi"}}]}
    ]});
    let pod_metrics = json!({"items":items(&all_pods).expect("demo metrics").iter().filter(|p| namespace.is_none() || p["metadata"]["namespace"].as_str() == namespace).collect::<Vec<_>>()});
    let pods = json!({"items":demo_resources(Kind::Pods, namespace).into_iter().map(|r|r.raw).collect::<Vec<_>>()});
    let deployments = json!({"items":demo_resources(Kind::Deployments, namespace).into_iter().map(|r|r.raw).collect::<Vec<_>>()});
    Overview {
        cluster: ClusterInfo {
            name: Availability::Available {
                data: "demo-cluster".into(),
            },
            version: Availability::Available {
                data: "v1.34.1".into(),
            },
        },
        components: Availability::from_result(crate::components::scan(&pods)),
        nodes: Availability::from_result(node_summary(&nodes)),
        pods: Availability::from_result(pod_summary(&pods)),
        deployments: Availability::from_result(deployment_summary(&deployments)),
        events: Availability::Available {
            data: if namespace.is_none() || namespace == Some("payments") {
                vec![ClusterEvent {
                    timestamp: "2026-12-14T18:00:00Z".into(),
                    namespace: "payments".into(),
                    object: "payments-64dc9-j8nf".into(),
                    reason: "BackOff".into(),
                    message: "[DEMO] Back-off restarting failed container api".into(),
                }]
            } else {
                vec![]
            },
        },
        live: live(&Ok(nodes), Ok(node_metrics), Ok(pod_metrics)),
    }
}

pub fn demo_history(range: HistoryRange) -> History {
    let end = now() as f64;
    let series = [
        ("CPU busy", "%", 24.0, 7.0),
        ("Memory used", "GiB", 20.0, 2.0),
        ("Network receive", "MiB/s", 3.0, 1.0),
        ("Network transmit", "MiB/s", 1.5, 0.6),
        ("Disk used", "%", 42.0, 0.5),
    ]
    .into_iter()
    .map(|(label, unit, base, amplitude)| TimeSeries {
        label: label.into(),
        unit: unit.into(),
        query: "[DEMO] Synthetic sample; not cluster data".into(),
        samples: Availability::Available {
            data: (0..=120)
                .map(|i| Point {
                    timestamp: end - range.seconds() as f64
                        + i as f64 * range.seconds() as f64 / 120.0,
                    value: Some(base + amplitude * (i as f64 / 10.0).sin()),
                })
                .collect(),
        },
    })
    .collect();
    History {
        range,
        series: Availability::Available { data: series },
        grafana_url: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kubernetes_quantity_scales_and_rejects_bad_values() {
        for (input, expected) in [
            ("250m", 0.25),
            ("1000000n", 0.001),
            ("1500u", 0.0015),
            ("1.5Gi", 1610612736.0),
            ("129e6", 129000000.0),
            ("2", 2.0),
        ] {
            assert!(
                (quantity(input).unwrap() - expected).abs() < 1e-6,
                "{input}"
            );
        }
        for input in ["", "-1", "NaN", "inf", "1foo"] {
            assert!(quantity(input).is_err(), "{input}");
        }
    }

    #[test]
    fn sums_containers_and_does_not_invent_missing_usage() {
        let value = json!({"items":[{"metadata":{"name":"api","namespace":"apps"},"timestamp":"sample","window":"30s",
            "containers":[{"usage":{"cpu":"100m","memory":"1Mi"}},{"usage":{"cpu":"200m","memory":"2Mi"}}]}]});
        let rows = parse_usage(&value, true).unwrap();
        assert!((rows[0].cpu_cores - 0.3).abs() < 1e-9);
        assert_eq!(rows[0].memory_bytes, 3.0 * 1024.0 * 1024.0);
        let mut missing = value;
        missing["items"][0]["containers"][0]["usage"]["cpu"] = Value::Null;
        assert!(parse_usage(&missing, true).is_err());
    }

    #[test]
    fn partial_node_coverage_never_becomes_a_cluster_total() {
        let mut overview = demo_overview(None);
        assert_eq!(overview.live.total.data().unwrap().reported_nodes, 2);
        let rows = overview.live.nodes.data().unwrap();
        let inventory = json!({"items":[{"metadata":{"name":"other"},"status":{"allocatable":{"cpu":"8","memory":"32Gi"}}}]});
        assert!(totals(&inventory, rows).is_err());
        overview.live.total = Availability::from_result(Err(anyhow!("Forbidden")));
        let encoded = serde_json::to_value(overview.live.total).unwrap();
        assert_eq!(encoded["status"], "unavailable");
        assert!(encoded.get("data").is_none());
    }

    #[test]
    fn overview_metadata_stops_loading_on_cancellation_without_replacing_known_identity() {
        let mut overview = Overview::loading();
        assert_eq!(overview.progress(), (0, 8));
        overview.cluster.name = Availability::Available {
            data: "selected-cluster".into(),
        };
        overview.finish_loading("Read cancelled");
        assert_eq!(overview.cluster.name.data().unwrap(), "selected-cluster");
        assert_eq!(overview.cluster.version.reason(), Some("Read cancelled"));
        assert_eq!(overview.progress(), (8, 8));
    }

    #[test]
    fn groups_sampled_warnings_without_merging_different_namespaces() {
        let mut events = demo_overview(None).events.data().unwrap().clone();
        let mut repeated = events[0].clone();
        repeated.object = "another-pod".into();
        events.push(repeated.clone());
        repeated.namespace = "other".into();
        events.push(repeated);
        let groups = warning_groups(&events);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].count, 2);
        assert_eq!(groups[0].namespace, "payments");
        assert_eq!(groups.iter().map(|g| g.count).sum::<usize>(), 3);
    }
}
