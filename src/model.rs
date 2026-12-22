use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Nodes,
    Pods,
    Deployments,
    Namespaces,
    ResourceQuotas,
    Argo,
    Custom,
    #[serde(skip)]
    Network,
}

impl Kind {
    pub const ALL: [Self; 8] = [
        Self::Nodes,
        Self::Pods,
        Self::Deployments,
        Self::Namespaces,
        Self::ResourceQuotas,
        Self::Argo,
        Self::Custom,
        Self::Network,
    ];

    pub fn resource(self) -> &'static str {
        match self {
            Self::Nodes => "nodes",
            Self::Pods => "pods",
            Self::Deployments => "deployments",
            Self::Namespaces => "namespaces",
            Self::ResourceQuotas => "resourcequotas",
            Self::Argo => "argo",
            Self::Custom => "explorer",
            Self::Network => "network",
        }
    }

    pub fn namespaced(self) -> bool {
        matches!(
            self,
            Self::Pods | Self::Deployments | Self::ResourceQuotas | Self::Argo | Self::Network
        )
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|kind| *kind == self).unwrap_or(0)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Resource {
    pub name: String,
    pub namespace: Option<String>,
    pub uid: String,
    pub status: String,
    pub summary: String,
    pub raw: Value,
}

impl Resource {
    /// Whether the status needs no attention. Mirrored by `healthy` in app.js.
    pub fn healthy(&self) -> bool {
        match self.status.as_str() {
            "Ready" | "Running" | "Succeeded" | "Available" | "Active" | "Synced / Healthy"
            | "UpToDate" | "Normal" | "Granted" => true,
            // Expected resting states, but only for the built-in types behind
            // the Overview's controller and storage cards.
            "Idle" | "Suspended" | "Bound" | "Released" => {
                crate::metrics::inventory_state(&self.raw).is_some()
            }
            _ => false,
        }
    }

    pub fn identity(&self) -> String {
        match &self.namespace {
            Some(namespace) => format!("{namespace}/{}", self.name),
            None => self.name.clone(),
        }
    }
}

pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

fn text(value: &Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_owned()
}

pub fn resources(kind: Kind, value: Value) -> anyhow::Result<Vec<Resource>> {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("kubectl returned no resource list"))?;
    let mut rows = Vec::with_capacity(items.len());
    for raw in items {
        let name = text(raw, "/metadata/name");
        let uid = text(raw, "/metadata/uid");
        anyhow::ensure!(name != "-" && uid != "-", "Resource has no name or UID");
        let (status, summary) = match kind {
            Kind::Custom | Kind::Network => {
                anyhow::bail!("Explorer/network resources require an explicit API type")
            }
            Kind::Argo => crate::argo::describe(raw)?,
            Kind::Nodes => {
                let ready = raw["status"]["conditions"]
                    .as_array()
                    .and_then(|conditions| conditions.iter().find(|c| c["type"] == "Ready"))
                    .is_some_and(|condition| condition["status"] == "True");
                let cordoned = raw["spec"]["unschedulable"].as_bool().unwrap_or(false);
                let mut status = if ready { "Ready" } else { "NotReady" }.to_owned();
                if cordoned {
                    status.push_str(" / cordoned");
                }
                (status, text(raw, "/status/nodeInfo/kubeletVersion"))
            }
            Kind::Pods => {
                let statuses = raw["status"]["containerStatuses"].as_array();
                let ready = statuses.map_or(0, |s| s.iter().filter(|c| c["ready"] == true).count());
                let total = raw["spec"]["containers"].as_array().map_or(0, Vec::len);
                let restarts: u64 = statuses.map_or(0, |s| {
                    s.iter().filter_map(|c| c["restartCount"].as_u64()).sum()
                });
                let reason = raw["status"]["initContainerStatuses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(statuses.into_iter().flatten())
                    .find_map(|c| {
                        c.pointer("/state/waiting/reason")
                            .or_else(|| {
                                (c.pointer("/state/terminated/exitCode")
                                    .and_then(Value::as_i64)
                                    != Some(0))
                                .then(|| c.pointer("/state/terminated/reason"))
                                .flatten()
                            })
                            .and_then(Value::as_str)
                    });
                let status = if !raw["metadata"]["deletionTimestamp"].is_null() {
                    "Terminating".to_owned()
                } else {
                    reason.map(str::to_owned).unwrap_or_else(|| {
                        let phase = text(raw, "/status/phase");
                        let readiness_gate_failed = raw["status"]["conditions"]
                            .as_array()
                            .and_then(|conditions| conditions.iter().find(|c| c["type"] == "Ready"))
                            .is_some_and(|condition| condition["status"] != "True");
                        if phase == "Running" && (ready < total || readiness_gate_failed) {
                            "Running / not ready".to_owned()
                        } else {
                            phase
                        }
                    })
                };
                (
                    status,
                    format!("{ready}/{total} ready · {restarts} restarts"),
                )
            }
            Kind::Deployments => {
                let desired = raw["spec"]["replicas"].as_u64().unwrap_or(1);
                let ready = raw["status"]["readyReplicas"].as_u64().unwrap_or(0);
                let available_replicas = raw["status"]["availableReplicas"].as_u64().unwrap_or(0);
                let updated = raw["status"]["updatedReplicas"].as_u64().unwrap_or(0);
                let total = raw["status"]["replicas"].as_u64().unwrap_or(0);
                let observed = raw["status"]["observedGeneration"].as_u64().unwrap_or(0);
                let generation = raw["metadata"]["generation"].as_u64().unwrap_or(1);
                let available = ready == desired
                    && available_replicas == desired
                    && updated == desired
                    && total == desired
                    && observed >= generation;
                (
                    if available {
                        "Available"
                    } else {
                        "Progressing"
                    }
                    .to_owned(),
                    format!(
                        "{ready}/{desired} ready · {updated} updated · {available_replicas} available"
                    ),
                )
            }
            Kind::Namespaces => (
                text(raw, "/status/phase"),
                "Enter to select namespace".to_owned(),
            ),
            Kind::ResourceQuotas => (
                "Quota".into(),
                format!(
                    "{} hard limits · e edit",
                    raw["spec"]["hard"].as_object().map_or(0, |hard| hard.len())
                ),
            ),
        };
        let mut raw = raw.clone();
        if raw.get("kind").is_none() {
            let (api, object_kind) = match kind {
                Kind::Nodes => ("v1", "Node"),
                Kind::Pods => ("v1", "Pod"),
                Kind::Deployments => ("apps/v1", "Deployment"),
                Kind::Namespaces => ("v1", "Namespace"),
                Kind::ResourceQuotas => ("v1", "ResourceQuota"),
                Kind::Argo | Kind::Custom | Kind::Network => {
                    anyhow::bail!("Resource kind is missing")
                }
            };
            raw["kind"] = serde_json::json!(object_kind);
            raw["apiVersion"] = serde_json::json!(api);
        }
        rows.push(Resource {
            name,
            namespace: raw["metadata"]["namespace"].as_str().map(str::to_owned),
            uid,
            status,
            summary,
            raw,
        });
    }
    rows.sort_by_key(Resource::identity);
    Ok(rows)
}

pub fn demo_resources(kind: Kind, namespace: Option<&str>) -> Vec<Resource> {
    use serde_json::json;
    let mut items = match kind {
        Kind::Custom | Kind::Network => return vec![],
        Kind::Argo => crate::argo::demo_items(),
        Kind::Nodes => vec![
            json!({"metadata":{"name":"worker-eu-01","uid":"demo-node-1","labels":{"topology.kubernetes.io/zone":"eu-west-1a"}},"status":{"conditions":[{"type":"Ready","status":"True"}],"nodeInfo":{"kubeletVersion":"v1.34.0"}}}),
            json!({"metadata":{"name":"worker-eu-02","uid":"demo-node-2"},"spec":{"unschedulable":true},"status":{"conditions":[{"type":"Ready","status":"True"}],"nodeInfo":{"kubeletVersion":"v1.34.0"}}}),
        ],
        Kind::Pods => vec![
            json!({"metadata":{"name":"gateway-7cf8d-4x2p","namespace":"default","uid":"demo-pod-1"},"spec":{"nodeName":"worker-eu-01","containers":[{"name":"gateway","image":"nginx:stable"}]},"status":{"phase":"Running","containerStatuses":[{"name":"gateway","ready":true,"restartCount":0}]}}),
            json!({"metadata":{"name":"payments-64dc9-j8nf","namespace":"payments","uid":"demo-pod-2"},"spec":{"nodeName":"worker-eu-02","containers":[{"name":"api","image":"example.invalid/payments:v2"}]},"status":{"phase":"Running","containerStatuses":[{"name":"api","ready":false,"restartCount":6,"state":{"waiting":{"reason":"CrashLoopBackOff"}}}]}}),
        ],
        Kind::Deployments => vec![
            json!({"metadata":{"name":"gateway","namespace":"default","uid":"demo-deploy-1","generation":1},"spec":{"replicas":3},"status":{"readyReplicas":3,"availableReplicas":3,"updatedReplicas":3,"replicas":3,"observedGeneration":1}}),
            json!({"metadata":{"name":"payments","namespace":"payments","uid":"demo-deploy-2","generation":2},"spec":{"replicas":2},"status":{"readyReplicas":1,"availableReplicas":1,"updatedReplicas":1,"replicas":2,"observedGeneration":2}}),
        ],
        Kind::ResourceQuotas => vec![json!({
            "metadata":{"name":"compute-budget","namespace":"payments","uid":"demo-quota-1","resourceVersion":"1"},
            "spec":{"hard":{"requests.cpu":"4","requests.memory":"8Gi","pods":"20"}},
            "status":{"hard":{"requests.cpu":"4","requests.memory":"8Gi","pods":"20"},"used":{"requests.cpu":"1500m","requests.memory":"2Gi","pods":"6"}}
        })],
        Kind::Namespaces => ["default", "kube-system", "payments"].iter().map(|name| {
            json!({"metadata":{"name":name,"uid":format!("demo-ns-{name}")},"status":{"phase":"Active"}})
        }).collect(),
    };
    for (index, item) in items.iter_mut().enumerate() {
        item["metadata"]["creationTimestamp"] = json!("2026-12-01T10:00:00Z");
        if kind == Kind::Nodes {
            item["status"]["nodeInfo"]["containerRuntimeVersion"] = json!("containerd://2.0.4");
            item["status"]["nodeInfo"]["osImage"] = json!("Ubuntu 24.04 LTS");
            item["status"]["nodeInfo"]["kernelVersion"] = json!("6.8.0");
            item["status"]["nodeInfo"]["architecture"] = json!("amd64");
            item["status"]["allocatable"] = json!({"cpu":"8","memory":"32Gi","pods":"110"});
            item["status"]["capacity"] = json!({"cpu":"8","memory":"32Gi","pods":"110"});
            item["status"]["addresses"] =
                json!([{"type":"InternalIP","address":format!("192.0.2.{}", 11 + index)}]);
            item["metadata"]["labels"]["topology.kubernetes.io/zone"] = json!(if index == 0 {
                "eu-west-1a"
            } else {
                "eu-west-1b"
            });
            item["metadata"]["labels"]["kubernetes.io/os"] = json!("linux");
        } else if kind == Kind::Pods {
            if index == 0 {
                item["metadata"]["ownerReferences"] = json!([{
                    "apiVersion":"apps/v1","kind":"ReplicaSet","name":"gateway-7cf8d","uid":"demo-rs-gateway","controller":true
                }]);
            }
            item["spec"]["serviceAccountName"] = json!("default");
            item["status"]["qosClass"] = json!("Burstable");
            item["status"]["podIP"] = json!(format!("198.51.100.{}", 10 + index));
            item["status"]["hostIP"] = json!(format!("192.0.2.{}", 11 + index));
            item["spec"]["containers"][0]["resources"] = json!({
                "requests":{"cpu":"100m","memory":"128Mi"},
                "limits":{"cpu":"1","memory":"1Gi"}
            });
            item["spec"]["containers"][0]["ports"] =
                json!([{"containerPort":8080,"protocol":"TCP"}]);
            item["status"]["conditions"] = json!([{
                "type":"Ready",
                "status":if index == 0 { "True" } else { "False" },
                "reason":if index == 0 { "ContainersReady" } else { "ContainersNotReady" }
            }]);
            if index == 0 {
                item["status"]["containerStatuses"][0]["state"] =
                    json!({"running":{"startedAt":"2026-12-01T10:00:05Z"}});
            }
        }
    }
    resources(kind, json!({"items":items}))
        .expect("valid demo fixtures")
        .into_iter()
        .filter(|r| {
            !kind.namespaced() || namespace.is_none() || r.namespace.as_deref() == namespace
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn node_readiness_and_cordon_are_independent() {
        let rows = resources(
            Kind::Nodes,
            json!({"items": [{
                "metadata": {"name": "worker", "uid": "1"}, "spec": {"unschedulable": true},
                "status": {"conditions": [{"type": "Ready", "status": "True"}]}
            }]}),
        )
        .unwrap();
        assert_eq!(rows[0].status, "Ready / cordoned");
    }

    #[test]
    fn pods_show_waiting_reason_and_terminating_state() {
        let pod = json!({
            "metadata": {"name": "api", "namespace": "apps", "uid": "2"},
            "spec": {"containers": [{}]},
            "status": {"phase": "Running", "containerStatuses": [{
                "ready": false, "restartCount": 4, "state": {"waiting": {"reason": "CrashLoopBackOff"}}
            }]}
        });
        let rows = resources(Kind::Pods, json!({"items": [pod.clone()]})).unwrap();
        assert_eq!(rows[0].status, "CrashLoopBackOff");
        assert_eq!(rows[0].identity(), "apps/api");
        let mut deleting = pod;
        deleting["metadata"]["deletionTimestamp"] = json!("2026-01-01T00:00:00Z");
        let rows = resources(Kind::Pods, json!({"items": [deleting]})).unwrap();
        assert_eq!(rows[0].status, "Terminating");
    }

    #[test]
    fn old_ready_replicas_do_not_hide_an_incomplete_rollout() {
        let rows = resources(Kind::Deployments, json!({"items": [{
            "metadata": {"name": "api", "uid": "3", "generation": 2}, "spec": {"replicas": 3},
            "status": {"readyReplicas": 3, "updatedReplicas": 1, "replicas": 4, "observedGeneration": 2}
        }]})).unwrap();
        assert_eq!(rows[0].status, "Progressing");
    }

    #[test]
    fn ready_containers_do_not_override_a_failed_pod_readiness_gate() {
        let rows = resources(
            Kind::Pods,
            json!({"items":[{
                "metadata":{"name":"api","uid":"pod"},"spec":{"containers":[{}]},
                "status":{"phase":"Running","containerStatuses":[{"ready":true}],
                    "conditions":[{"type":"Ready","status":"False"}]}
            }]}),
        )
        .unwrap();
        assert_eq!(rows[0].status, "Running / not ready");
    }

    #[test]
    fn ready_deployment_waits_for_available_replicas() {
        let mut deployment = json!({
            "metadata":{"name":"api","uid":"deployment","generation":1},"spec":{"replicas":2},
            "status":{"readyReplicas":2,"updatedReplicas":2,"replicas":2,"observedGeneration":1}
        });
        let rows = resources(Kind::Deployments, json!({"items":[deployment.clone()]})).unwrap();
        assert_eq!(rows[0].status, "Progressing");
        deployment["status"]["availableReplicas"] = json!(2);
        let rows = resources(Kind::Deployments, json!({"items":[deployment]})).unwrap();
        assert_eq!(rows[0].status, "Available");
    }

    #[test]
    fn rejects_malformed_lists_and_strips_terminal_controls() {
        assert!(resources(Kind::Nodes, json!({})).is_err());
        assert_eq!(clean("ok\u{1b}\r\u{7}\nnext"), "ok\nnext");
    }
}
