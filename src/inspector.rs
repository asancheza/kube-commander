use serde_json::Value;

use crate::model::{Kind, Resource, clean};

pub struct Field {
    pub label: String,
    pub value: String,
    pub warning: bool,
}

pub struct Section {
    pub title: String,
    pub fields: Vec<Field>,
}

impl Section {
    fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            fields: Vec::new(),
        }
    }

    fn field(&mut self, label: impl Into<String>, value: impl Into<String>) {
        self.fields.push(Field {
            label: label.into(),
            value: clean(&value.into()).replace(['\n', '\t'], " "),
            warning: false,
        });
    }

    fn read(&mut self, label: &str, raw: &Value, pointer: &str) {
        self.field(label, display(raw.pointer(pointer)));
    }
}

fn display(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => "Not reported".into(),
    }
}

fn items<'a>(raw: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> {
    raw.pointer(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn map_fields(title: &str, value: Option<&Value>) -> Section {
    let mut section = Section::new(title);
    if let Some(fields) = value.and_then(Value::as_object) {
        for (key, value) in fields {
            section.field(key, display(Some(value)));
        }
    }
    if section.fields.is_empty() {
        section.field("Details", "None reported");
    }
    section
}

fn quantities(raw: &Value, pointer: &str) -> String {
    raw.pointer(pointer)
        .and_then(Value::as_object)
        .filter(|fields| !fields.is_empty())
        .map(|fields| {
            fields
                .iter()
                .map(|(key, value)| format!("{key}={}", display(Some(value))))
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .unwrap_or_else(|| "Not specified".into())
}

fn containers(raw: &Value, sections: &mut Vec<Section>, deployment: bool) {
    let groups: &[(&str, &str, &str)] = if deployment {
        &[
            ("CONTAINER", "/spec/template/spec/containers", ""),
            ("INIT CONTAINER", "/spec/template/spec/initContainers", ""),
        ]
    } else {
        &[
            ("CONTAINER", "/spec/containers", "/status/containerStatuses"),
            (
                "INIT CONTAINER",
                "/spec/initContainers",
                "/status/initContainerStatuses",
            ),
            (
                "EPHEMERAL CONTAINER",
                "/spec/ephemeralContainers",
                "/status/ephemeralContainerStatuses",
            ),
        ]
    };
    for &(title, spec_path, status_path) in groups {
        for container in items(raw, spec_path) {
            let name = display(container.get("name"));
            let mut section = Section::new(format!("{title} · {name}"));
            section.read("Image", container, "/image");
            if !deployment {
                let status = items(raw, status_path).find(|status| {
                    status.get("name").and_then(Value::as_str)
                        == container.get("name").and_then(Value::as_str)
                });
                section.field("Ready", display(status.and_then(|s| s.get("ready"))));
                section.field(
                    "Restarts",
                    display(status.and_then(|s| s.get("restartCount"))),
                );
                let state = status.and_then(|s| s.get("state"));
                let state_name = ["running", "waiting", "terminated"]
                    .into_iter()
                    .find(|name| state.is_some_and(|s| s[*name].is_object()));
                section.field("State", state_name.unwrap_or("Not reported"));
                if let Some(name) = state_name
                    && let Some(details) = state.and_then(|s| s.get(name))
                {
                    for (label, key) in [
                        ("Reason", "reason"),
                        ("Message", "message"),
                        ("Exit code", "exitCode"),
                        ("Started", "startedAt"),
                        ("Finished", "finishedAt"),
                    ] {
                        if let Some(value) = details.get(key).filter(|v| !v.is_null()) {
                            section.field(label, display(Some(value)));
                        }
                    }
                    if name == "waiting"
                        || details
                            .get("exitCode")
                            .and_then(Value::as_i64)
                            .is_some_and(|c| c != 0)
                    {
                        for field in &mut section.fields {
                            if matches!(field.label.as_str(), "State" | "Reason" | "Exit code") {
                                field.warning = true;
                            }
                        }
                    }
                }
                if let Some(last) = status.and_then(|s| s.pointer("/lastState/terminated")) {
                    section.field(
                        "Last exit",
                        format!(
                            "{} · code {}",
                            display(last.get("reason")),
                            display(last.get("exitCode"))
                        ),
                    );
                }
            }
            section.field("Requests", quantities(container, "/resources/requests"));
            section.field("Limits", quantities(container, "/resources/limits"));
            let ports: Vec<_> = items(container, "/ports")
                .map(|port| {
                    format!(
                        "{}/{}",
                        display(port.get("containerPort")),
                        port["protocol"].as_str().unwrap_or("TCP")
                    )
                })
                .collect();
            if !ports.is_empty() {
                section.field("Ports", ports.join(", "));
            }
            sections.push(section);
        }
    }
}

pub fn describe(kind: Kind, resource: &Resource) -> Vec<Section> {
    let raw = &resource.raw;
    let mut identity = Section::new("IDENTITY");
    identity.field("Type", kind.resource());
    identity.field(
        "Namespace",
        resource.namespace.as_deref().unwrap_or("Cluster-scoped"),
    );
    identity.read("Created", raw, "/metadata/creationTimestamp");
    for owner in items(raw, "/metadata/ownerReferences") {
        identity.field(
            if owner["controller"] == true {
                "Controller"
            } else {
                "Owner"
            },
            format!(
                "{}/{}",
                display(owner.get("kind")),
                display(owner.get("name"))
            ),
        );
    }
    let mut sections = vec![identity];
    match kind {
        Kind::Custom | Kind::Network => {
            if raw["kind"] == "CustomResourceDefinition" {
                let mut next = Section::new("SCHEMA DEFINITION, NOT AN INSTANCE");
                next.field(
                    "Browse objects",
                    "Return to list and press Enter (or Space > Browse instances)",
                );
                next.field(
                    "Direct access",
                    "Press b and search NodePool / nodepools instead",
                );
                sections.push(next);
            }
            let mut section = Section::new("RESOURCE");
            section.read("API version", raw, "/apiVersion");
            section.read("Kind", raw, "/kind");
            section.field("Status", &resource.status);
            section.field("Summary", &resource.summary);
            for (label, pointer) in [
                ("Schedule", "/spec/schedule"),
                ("Suspended", "/spec/suspend"),
                ("Active Jobs", "/status/active"),
                ("Succeeded", "/status/succeeded"),
                ("Failed", "/status/failed"),
                ("Completions", "/spec/completions"),
                ("Storage class", "/spec/storageClassName"),
                ("Volume", "/spec/volumeName"),
                ("Requested storage", "/spec/resources/requests/storage"),
                ("Capacity", "/status/capacity/storage"),
                ("PV capacity", "/spec/capacity/storage"),
                ("Reclaim policy", "/spec/persistentVolumeReclaimPolicy"),
                ("Provisioner", "/provisioner"),
                ("Binding mode", "/volumeBindingMode"),
                ("Expansion allowed", "/allowVolumeExpansion"),
            ] {
                if let Some(value) = raw.pointer(pointer) {
                    section.field(
                        label,
                        if value.is_string() {
                            value.as_str().unwrap_or("").into()
                        } else {
                            value.to_string()
                        },
                    );
                }
            }
            sections.push(section);
            if kind == Kind::Network {
                let mut network = Section::new("NETWORK CONFIGURATION (NOT LIVE DNS / DATAPATH)");
                network.field(
                    "Trace",
                    "o loads route -> Service -> EndpointSlice -> Pod references",
                );
                for (label, pointer) in [
                    ("Virtual host / TLS reference", "/spec/virtualhost"),
                    ("Hostnames", "/spec/hostnames"),
                    ("Ingress class", "/spec/ingressClassName"),
                    (
                        "Ingress class annotation",
                        "/metadata/annotations/kubernetes.io~1ingress.class",
                    ),
                    ("Routes", "/spec/routes"),
                    ("Rules", "/spec/rules"),
                    ("Delegation", "/spec/includes"),
                    ("Gateway parents", "/spec/parentRefs"),
                    ("Listeners", "/spec/listeners"),
                    ("Addresses", "/status/addresses"),
                    ("Load balancer", "/status/loadBalancer"),
                    ("Service ports", "/spec/ports"),
                    ("Cluster IP", "/spec/clusterIP"),
                    ("External DNS alias", "/spec/externalName"),
                    ("Endpoint ports", "/ports"),
                    ("Endpoints", "/endpoints"),
                    ("Pod DNS policy", "/spec/dnsPolicy"),
                    ("Pod DNS configuration", "/spec/dnsConfig"),
                    ("Pod selectors", "/spec/podSelector"),
                    ("Ingress policy", "/spec/ingress"),
                    ("Egress policy", "/spec/egress"),
                ] {
                    if let Some(value) = raw.pointer(pointer) {
                        let text = value
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| value.to_string());
                        let mut display: String = text.chars().take(4096).collect();
                        if text.chars().count() > 4096 {
                            display.push_str("... [truncated; Enter for JSON]");
                        }
                        network.field(label, display);
                    }
                }
                sections.push(network);
            }
            let mut conditions = Section::new("CONDITIONS");
            for condition in items(raw, "/status/conditions") {
                conditions.field(
                    display(condition.get("type")),
                    format!(
                        "{} · {} · {}",
                        display(condition.get("status")),
                        display(condition.get("reason")),
                        display(condition.get("message"))
                    ),
                );
            }
            if !conditions.fields.is_empty() {
                sections.push(conditions);
            }
        }
        Kind::Argo => {
            let mut argo = Section::new("ARGO · READ-ONLY");
            for (label, path) in [
                ("Resource type", "/kind"),
                ("Sync", "/status/sync/status"),
                ("Health", "/status/health/status"),
                ("Health message", "/status/health/message"),
                ("Project", "/spec/project"),
                ("Destination name", "/spec/destination/name"),
                ("Destination server", "/spec/destination/server"),
                ("Destination namespace", "/spec/destination/namespace"),
                ("Revision", "/status/sync/revision"),
                ("Workflow phase", "/status/phase"),
                ("Message", "/status/message"),
                ("Started", "/status/startedAt"),
                ("Finished", "/status/finishedAt"),
                ("Workflow template", "/spec/workflowTemplateRef/name"),
            ] {
                if raw.pointer(path).is_some() {
                    argo.read(label, raw, path);
                }
            }
            if raw["kind"] == "ApplicationSet" {
                argo.field("Sync","ApplicationSets expose controller conditions; inspect generated Applications for sync/health");
            }
            sections.push(argo);
            if let Some(nodes) = raw["status"]["nodes"].as_object() {
                let mut steps = Section::new(format!(
                    "WORKFLOW STEPS · {} reported · first 20",
                    nodes.len()
                ));
                for node in nodes.values().take(20) {
                    steps.field(
                        display(node.get("displayName").or_else(|| node.get("name"))),
                        format!(
                            "{} · {}",
                            display(node.get("phase")),
                            display(node.get("message"))
                        ),
                    );
                }
                sections.push(steps);
            }
        }
        Kind::Nodes => {
            let mut node = Section::new("NODE");
            node.field(
                "Scheduling",
                if raw["spec"]["unschedulable"] == true {
                    "Cordoned · new pods cannot be scheduled"
                } else {
                    "Schedulable"
                },
            );
            for (label, key) in [
                ("Kubelet", "kubeletVersion"),
                ("Runtime", "containerRuntimeVersion"),
                ("OS", "osImage"),
                ("Kernel", "kernelVersion"),
                ("Architecture", "architecture"),
            ] {
                node.read(label, raw, &format!("/status/nodeInfo/{key}"));
            }
            for address in items(raw, "/status/addresses") {
                node.field(
                    display(address.get("type")),
                    display(address.get("address")),
                );
            }
            sections.push(node);
            sections.push(map_fields(
                "ALLOCATABLE",
                raw.pointer("/status/allocatable"),
            ));
            sections.push(map_fields("CAPACITY", raw.pointer("/status/capacity")));
            let mut taints = Section::new("TAINTS");
            for taint in items(raw, "/spec/taints") {
                let value = taint.get("value").and_then(Value::as_str);
                taints.field(
                    display(taint.get("key")),
                    format!(
                        "{}{}",
                        value.map(|v| format!("{v} · ")).unwrap_or_default(),
                        display(taint.get("effect"))
                    ),
                );
            }
            if taints.fields.is_empty() {
                taints.field("Details", "None reported");
            }
            sections.push(taints);
        }
        Kind::Pods => {
            let mut pod = Section::new("POD");
            for (label, path) in [
                ("Phase", "/status/phase"),
                ("Node", "/spec/nodeName"),
                ("Pod IP", "/status/podIP"),
                ("Host IP", "/status/hostIP"),
                ("QoS", "/status/qosClass"),
                ("Service account", "/spec/serviceAccountName"),
            ] {
                pod.read(label, raw, path);
            }
            sections.push(pod);
            containers(raw, &mut sections, false);
        }
        Kind::Deployments => {
            let mut rollout = Section::new("ROLLOUT");
            for (label, path) in [
                ("Desired", "/spec/replicas"),
                ("Ready", "/status/readyReplicas"),
                ("Updated", "/status/updatedReplicas"),
                ("Available", "/status/availableReplicas"),
                ("Unavailable", "/status/unavailableReplicas"),
                ("Generation", "/metadata/generation"),
                ("Observed", "/status/observedGeneration"),
                ("Strategy", "/spec/strategy/type"),
            ] {
                rollout.read(label, raw, path);
            }
            sections.push(rollout);
            sections.push(map_fields(
                "SELECTOR LABELS",
                raw.pointer("/spec/selector/matchLabels"),
            ));
            containers(raw, &mut sections, true);
        }
        Kind::ResourceQuotas => {
            sections.push(map_fields(
                "QUOTA LIMITS · spec.hard",
                raw.pointer("/spec/hard"),
            ));
            sections.push(map_fields(
                "CONSUMPTION · status.used",
                raw.pointer("/status/used"),
            ));
            sections.push(map_fields(
                "ENFORCED LIMITS · status.hard",
                raw.pointer("/status/hard"),
            ));
            let mut scope = Section::new("QUOTA SCOPE");
            scope.field(
                "Scopes",
                raw.pointer("/spec/scopes")
                    .map_or("None specified".into(), Value::to_string),
            );
            scope.field(
                "Selector",
                raw.pointer("/spec/scopeSelector")
                    .map_or("None specified".into(), Value::to_string),
            );
            scope.field("Edit", "e edits limits; consumption is read-only");
            sections.push(scope);
        }
        Kind::Namespaces => {
            let mut namespace = Section::new("NAMESPACE");
            namespace.read("Phase", raw, "/status/phase");
            let finalizers: Vec<_> = items(raw, "/spec/finalizers")
                .map(|value| display(Some(value)))
                .collect();
            namespace.field(
                "Finalizers",
                if finalizers.is_empty() {
                    "None reported".into()
                } else {
                    finalizers.join(", ")
                },
            );
            sections.push(namespace);
        }
    }
    let mut conditions = Section::new("CONDITIONS");
    for condition in items(raw, "/status/conditions") {
        let name = display(condition.get("type"));
        let status = display(condition.get("status"));
        conditions.field(&name, &status);
        let failure_condition = name.ends_with("Pressure")
            || name.ends_with("Failure")
            || name == "NetworkUnavailable"
            || name == "ReplicaFailure";
        conditions
            .fields
            .last_mut()
            .expect("condition field")
            .warning = status == "Unknown"
            || (failure_condition && status == "True")
            || (!failure_condition && status == "False");
        for key in ["reason", "message"] {
            if let Some(value) = condition
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                conditions.field(key, value);
            }
        }
    }
    if conditions.fields.is_empty() {
        conditions.field("Details", "None reported");
    }
    sections.push(conditions);
    sections.push(map_fields("LABELS", raw.pointer("/metadata/labels")));
    sections
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::resources;
    use serde_json::json;

    #[test]
    fn pod_details_match_status_by_name_and_include_init_failures() {
        let resource = resources(Kind::Pods, json!({"items":[{
            "metadata":{"name":"api","uid":"1"},
            "spec":{"containers":[{"name":"web","image":"nginx","resources":{"requests":{"cpu":"100m"}}},
                {"name":"sidecar","image":"sidecar"}],"initContainers":[{"name":"setup","image":"setup"}]},
            "status":{"containerStatuses":[{"name":"sidecar","ready":false,"restartCount":8},
                {"name":"web","ready":true,"restartCount":0}],
                "initContainerStatuses":[{"name":"setup","state":{"terminated":{"exitCode":1,"reason":"Error"}}}]}
        }]})).unwrap().remove(0);
        let sections = describe(Kind::Pods, &resource);
        let web = sections
            .iter()
            .find(|s| s.title == "CONTAINER · web")
            .unwrap();
        assert!(
            web.fields
                .iter()
                .any(|f| f.label == "Restarts" && f.value == "0")
        );
        assert!(
            web.fields
                .iter()
                .any(|f| f.label == "Requests" && f.value == "cpu=100m")
        );
        let init = sections
            .iter()
            .find(|s| s.title == "INIT CONTAINER · setup")
            .unwrap();
        assert!(
            init.fields
                .iter()
                .any(|f| f.label == "Exit code" && f.warning && f.value == "1")
        );
    }

    #[test]
    fn missing_metrics_are_not_zero_and_conditions_keep_their_meaning() {
        let mut resource = crate::model::demo_resources(Kind::Nodes, None).remove(0);
        resource.raw["status"]["capacity"] = Value::Null;
        resource.raw["status"]["conditions"] = json!([
            {"type":"Ready","status":"False","message":"bad\u{1b}\r\nnode"},
            {"type":"MemoryPressure","status":"False"},
            {"type":"DiskPressure","status":"True"}
        ]);
        let sections = describe(Kind::Nodes, &resource);
        let capacity = sections.iter().find(|s| s.title == "CAPACITY").unwrap();
        assert_eq!(capacity.fields[0].value, "None reported");
        let conditions = sections.iter().find(|s| s.title == "CONDITIONS").unwrap();
        assert!(
            conditions
                .fields
                .iter()
                .any(|f| f.label == "Ready" && f.warning)
        );
        assert!(
            conditions
                .fields
                .iter()
                .any(|f| f.label == "MemoryPressure" && !f.warning)
        );
        assert!(
            conditions
                .fields
                .iter()
                .any(|f| f.label == "DiskPressure" && f.warning)
        );
        assert!(
            conditions
                .fields
                .iter()
                .any(|f| f.label == "message" && f.value == "bad node")
        );
    }
}
