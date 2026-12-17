use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    NamespaceHint,
    Workload,
}

#[derive(Clone, Debug, Serialize)]
pub struct Component {
    pub name: String,
    pub signal: Signal,
    pub evidence: Vec<String>,
}

const CATALOG: &[(&str, &[&str])] = &[
    ("Alertmanager", &["alertmanager", "prometheus-alertmanager"]),
    ("Argo CD", &["argocd", "argo-cd"]),
    (
        "Argo Workflows",
        &["argo-workflows", "workflow-controller", "argo-server"],
    ),
    ("Cert Manager", &["cert-manager"]),
    ("Cilium", &["cilium", "cilium-agent", "cilium-operator"]),
    ("Cluster Autoscaler", &["cluster-autoscaler"]),
    ("Contour", &["contour", "heptio-contour"]),
    ("CoreDNS", &["coredns"]),
    ("Envoy", &["envoy"]),
    ("Kapcom", &["kapcom"]),
    ("Pathfinder", &["pathfinder"]),
    ("Node-local DNS", &["node-local-dns", "node-cache"]),
    ("dnsmasq", &["dnsmasq"]),
    ("External DNS", &["external-dns"]),
    (
        "External Secrets",
        &["external-secrets", "external-secrets-operator"],
    ),
    (
        "Fluent Bit",
        &["fluent-bit", "fluentbit", "aws-for-fluent-bit"],
    ),
    ("Fluentd", &["fluentd"]),
    (
        "Gatekeeper",
        &[
            "gatekeeper",
            "gatekeeper-controller-manager",
            "gatekeeper-audit",
        ],
    ),
    ("Grafana", &["grafana"]),
    ("Heptio", &["heptio"]),
    ("Ingress NGINX", &["ingress-nginx"]),
    ("Janus", &["janus"]),
    (
        "KEDA",
        &["keda", "keda-operator", "keda-admission-webhooks"],
    ),
    ("Karpenter", &["karpenter"]),
    ("Kube State Metrics", &["kube-state-metrics"]),
    ("Kyverno", &["kyverno"]),
    ("Loki", &["loki"]),
    ("Metrics Server", &["metrics-server"]),
    (
        "Node Problem Detector",
        &["node-problem-detector", "node-problem-detector-operator"],
    ),
    (
        "OpenTelemetry",
        &[
            "opentelemetry",
            "opentelemetry-collector",
            "opentelemetry-collector-contrib",
            "opentelemetry-collector-k8s",
            "opentelemetry-operator",
            "otel-collector",
            "otelcol",
            "otelcol-contrib",
            "otelcol-k8s",
        ],
    ),
    (
        "Prometheus",
        &["prometheus", "prometheus-operator", "kube-prometheus-stack"],
    ),
    ("Promtail", &["promtail"]),
    ("Shredder", &["shredder", "shreder"]),
    ("Velero", &["velero", "heptio-ark"]),
];

fn record(found: &mut Vec<Component>, name: &str, signal: Signal, evidence: String) {
    let index = found
        .iter()
        .position(|c| c.name == name)
        .unwrap_or_else(|| {
            found.push(Component {
                name: name.into(),
                signal,
                evidence: vec![],
            });
            found.len() - 1
        });
    let component = &mut found[index];
    if signal < component.signal {
        return;
    }
    if signal > component.signal {
        component.signal = signal;
        component.evidence.clear();
    }
    let evidence: String = crate::model::clean(&evidence).chars().take(240).collect();
    if component.evidence.len() < 3 && !component.evidence.contains(&evidence) {
        component.evidence.push(evidence);
    }
}

pub fn merge(found: &mut Vec<Component>, incoming: Vec<Component>) {
    for component in incoming {
        for evidence in component.evidence {
            record(found, &component.name, component.signal, evidence);
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
}

pub fn scan(pods: &Value) -> Result<Vec<Component>> {
    let mut found = vec![];
    for pod in pods["items"]
        .as_array()
        .context("Pod inventory has no items list")?
    {
        let pod_name = pod["metadata"]["name"].as_str().unwrap_or("");
        let namespace = pod["metadata"]["namespace"].as_str().unwrap_or("");
        let identity = format!("{namespace}/{pod_name}");
        for &(name, aliases) in CATALOG {
            if aliases.contains(&namespace) {
                record(
                    &mut found,
                    name,
                    Signal::NamespaceHint,
                    format!("Namespace {namespace} observed on pod {identity}"),
                );
            }
            if aliases.iter().any(|alias| {
                pod_name == *alias
                    || pod_name
                        .strip_prefix(alias)
                        .is_some_and(|tail| tail.starts_with('-'))
            }) {
                record(
                    &mut found,
                    name,
                    Signal::Workload,
                    format!("Pod {identity}: name match"),
                );
            }
            for key in [
                "app.kubernetes.io/name",
                "app.kubernetes.io/part-of",
                "k8s-app",
                "app",
            ] {
                if let Some(value) = pod["metadata"]["labels"][key].as_str()
                    && aliases.contains(&value)
                {
                    record(
                        &mut found,
                        name,
                        Signal::Workload,
                        format!("Pod {identity}: {key}={value}"),
                    );
                }
            }
            for container in ["containers", "initContainers"]
                .iter()
                .flat_map(|key| pod["spec"][key].as_array().into_iter().flatten())
            {
                if let Some(image) = container["image"].as_str() {
                    let repository = image.split('@').next().unwrap_or(image);
                    let repository = repository
                        .rsplit_once(':')
                        .filter(|(_, suffix)| !suffix.contains('/'))
                        .map_or(repository, |(repo, _)| repo);
                    let basename = repository.rsplit('/').next().unwrap_or(repository);
                    let provider_image = match name {
                        "Karpenter" => repository.ends_with("/karpenter/controller"),
                        "Cilium" => repository.ends_with("/cilium/operator-generic"),
                        _ => false,
                    };
                    if aliases.contains(&basename) || provider_image {
                        record(
                            &mut found,
                            name,
                            Signal::Workload,
                            format!("Pod {identity}: image {image}"),
                        );
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_names_labels_images_and_only_weakly_matches_namespaces() {
        let found = scan(&json!({"items":[
            {"metadata":{"name":"keda-operator-abc","namespace":"autoscaling"}},
            {"metadata":{"name":"agent-xyz","namespace":"kube-system","labels":{"k8s-app":"cilium"}}},
            {"metadata":{"name":"controller-xyz","namespace":"system"},"spec":{"containers":[{"image":"public.ecr.aws/karpenter/controller:v1@sha256:abc"}]}},
            {"metadata":{"name":"unrelated","namespace":"janus"}},
            {"metadata":{"name":"my-contour-app","namespace":"apps"},"spec":{"containers":[{"image":"example.invalid/cilium-exporter:v1"}]}}
        ]})).unwrap();
        assert_eq!(
            found.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Cilium", "Janus", "KEDA", "Karpenter"]
        );
        assert_eq!(found[1].signal, Signal::NamespaceHint);
        assert!(found[3].evidence[0].contains("image"));
    }

    #[test]
    fn detects_monitoring_policy_logging_and_shredder_variants() {
        let found = scan(&json!({"items":[
            {"metadata":{"name":"monitoring-ui-x","namespace":"monitoring"},"spec":{"containers":[{"image":"docker.io/grafana/grafana:12.0"}]}},
            {"metadata":{"name":"gatekeeper-controller-manager-x","namespace":"gatekeeper-system"}},
            {"metadata":{"name":"logging-agent-x","namespace":"logging"},"spec":{"containers":[{"image":"public.ecr.aws/aws-observability/aws-for-fluent-bit:stable"}]}},
            {"metadata":{"name":"shreder-abc","namespace":"maintenance"}}
        ]})).unwrap();
        assert_eq!(
            found.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Fluent Bit", "Gatekeeper", "Grafana", "Shredder"]
        );
        assert!(found.iter().all(|c| c.signal == Signal::Workload));
    }

    #[test]
    fn detects_telemetry_node_problem_detector_and_alertmanager() {
        let found = scan(&json!({"items":[
            {"metadata":{"name":"collector-x","namespace":"observability"},"spec":{"containers":[{"image":"otel/opentelemetry-collector-contrib:0.120.0"}]}},
            {"metadata":{"name":"node-problem-detector-x","namespace":"kube-system"}},
            {"metadata":{"name":"monitoring-alertmanager-x","namespace":"monitoring","labels":{"app.kubernetes.io/name":"alertmanager"}}}
        ]})).unwrap();
        assert_eq!(
            found.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Alertmanager", "Node Problem Detector", "OpenTelemetry"]
        );
    }

    #[test]
    fn merging_pages_deduplicates_and_upgrades_evidence_without_unbounded_growth() {
        let mut found =
            scan(&json!({"items":[{"metadata":{"name":"app","namespace":"keda"}}]})).unwrap();
        for _ in 0..5 {
            merge(
                &mut found,
                scan(
                    &json!({"items":[{"metadata":{"name":"keda-operator-x","namespace":"keda"}}]}),
                )
                .unwrap(),
            );
        }
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].signal, Signal::Workload);
        assert_eq!(found[0].evidence.len(), 1);
        assert!(found[0].evidence[0].contains("name match"));
        assert!(scan(&json!({})).is_err());
        assert!(scan(&json!({"items":[]})).unwrap().is_empty());
    }
}
