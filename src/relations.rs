//! On-demand, read-only relationship inspection using concrete API lists.
//!
//! The caller supplies bounded/paginated reads. Absence is limited to returned
//! items in the stated scope; references and labels never imply ownership.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde_json::Value;

use crate::{backend::Target, custom::Type, model::Resource};

/// Inspect recorded relationships, never inferring dependencies from names.
pub fn report(
    target: &Target,
    resource: &Resource,
    list: impl FnMut(&Type, &Target) -> Result<Value>,
) -> Result<String> {
    anyhow::ensure!(
        !target.context.trim().is_empty(),
        "Relationship inspection requires an explicit context"
    );
    let raw = &resource.raw;
    let kind = text(raw, "/kind").unwrap_or("unknown");
    let version = text(raw, "/apiVersion").unwrap_or("unknown");
    let name = text(raw, "/metadata/name").unwrap_or(&resource.name);
    let uid = text(raw, "/metadata/uid").unwrap_or(&resource.uid);
    let namespace = text(raw, "/metadata/namespace").or(resource.namespace.as_deref());
    let group = version.split_once('/').map_or("", |(group, _)| group);
    let supported = matches!(
        (group, kind),
        (
            "apps",
            "Deployment" | "ReplicaSet" | "DaemonSet" | "StatefulSet"
        ) | ("batch", "Job")
            | (
                "",
                "Node" | "Pod" | "Service" | "PersistentVolumeClaim" | "PersistentVolume"
            )
            | ("karpenter.sh", "NodePool")
    );
    let cluster_scoped = supported && matches!(kind, "Node" | "PersistentVolume" | "NodePool");
    let mut inspector = Inspector {
        target,
        list,
        out: String::new(),
        lines: 0,
        cache: BTreeMap::new(),
    };
    inspector.line(&format!(
        "Relationships (read-only): {} {} [apiVersion={}, UID={}]",
        single(kind),
        single(name),
        single(version),
        single(uid)
    ));
    inspector.line(&format!("Context: {}", single(&target.context)));
    inspector.line(&format!(
        "Selected namespace filter: {}",
        target
            .namespace
            .as_deref()
            .map(single)
            .unwrap_or_else(|| "all namespaces".into())
    ));
    inspector.line(&format!(
        "Actual resource scope: {}",
        if cluster_scoped {
            "cluster-scoped".into()
        } else if let Some(namespace) = namespace {
            format!("namespace={}", single(namespace))
        } else {
            "unknown (namespace and/or API scope not recorded)".into()
        }
    ));
    inspector.line(
        "Evidence only. Empty results describe returned scoped items, not cluster-wide absence.",
    );
    inspector.owners(raw);

    if matches!(
        (group, kind),
        ("projectcontour.io", "HTTPProxy")
            | ("contour.heptio.com", "IngressRoute")
            | ("networking.k8s.io", "Ingress")
            | ("gateway.networking.k8s.io", "HTTPRoute" | "Gateway")
            | ("discovery.k8s.io", "EndpointSlice")
    ) {
        if let Some(namespace) = inspector.namespace(namespace) {
            if kind == "EndpointSlice" {
                inspector.endpoint_slice(raw, namespace);
            } else {
                let mut visited = BTreeSet::new();
                inspector.route(raw, namespace, &mut visited);
            }
        }
        return Ok(inspector.out);
    }
    match (group, kind) {
        ("apps", "Deployment") => {
            if let Some(namespace) = inspector.namespace(namespace) {
                let replicas = inspector
                    .read(
                        api("apps", "v1", "replicasets", "ReplicaSet", true),
                        Some(namespace),
                        "ReplicaSets — ownership by ownerReferences UID",
                    )
                    .map(|items| owned(items, uid));
                if let Some(replicas) = replicas {
                    inspector.entries(&replicas, &format!("owner UID={}", single(uid)));
                    if !replicas.is_empty()
                        && let Some(pods) = inspector.read(
                            pods(),
                            Some(namespace),
                            "Pods — ownership through matched ReplicaSet UIDs",
                        ) {
                            let mut count = 0;
                            for replica in &replicas {
                                inspector.line(&format!("  + ReplicaSet {}", identity(replica)));
                                let replica_uid = text(replica, "/metadata/uid").unwrap_or("");
                                if replica_uid.is_empty() {
                                    inspector.line("    unavailable: ReplicaSet UID missing");
                                    continue;
                                }
                                let children = pods
                                    .iter()
                                    .filter(|pod| owner_uid(pod, replica_uid))
                                    .collect::<Vec<_>>();
                                count += children.len();
                                for pod in &children {
                                    inspector.line(&format!(
                                        "    + {} [owner UID={}]",
                                        identity(pod),
                                        single(replica_uid)
                                    ));
                                }
                                if children.is_empty() {
                                    inspector.line("    No matches in returned scoped Pod items.");
                                }
                            }
                            if count == 0 {
                                inspector.line("  No matching Pods in returned scoped items.");
                            }
                        }
                }
            }
        }
        ("apps", "ReplicaSet" | "DaemonSet" | "StatefulSet") | ("batch", "Job") => {
            if let Some(namespace) = inspector.namespace(namespace)
                && let Some(items) = inspector.read(
                    pods(),
                    Some(namespace),
                    "Pods — ownership by ownerReferences UID",
                ) {
                    inspector.entries(&owned(items, uid), &format!("owner UID={}", single(uid)));
                }
        }
        ("", "Node") => {
            inspector.node_labels(raw);
            if let Some(items) = inspector.read(
                pods(),
                None,
                "Assigned Pods — spec.nodeName association, NOT ownership; cluster-wide/all namespaces",
            ) {
                let items = items
                    .into_iter()
                    .filter(|pod| text(pod, "/spec/nodeName") == Some(name))
                    .collect::<Vec<_>>();
                inspector.entries(
                    &items,
                    &format!("spec.nodeName={}; NOT ownership", single(name)),
                );
            }
        }
        ("", "Pod") => {
            if let Some(node) = text(raw, "/spec/nodeName").filter(|node| !node.is_empty()) {
                inspector.line(&format!(
                    "Node reference: spec.nodeName={} (assignment, NOT ownership)",
                    single(node)
                ));
                if let Some(items) = inspector.read(
                    nodes(),
                    None,
                    "Assigned Node — cluster-scoped lookup by explicit spec.nodeName",
                ) {
                    let items = items
                        .into_iter()
                        .filter(|item| text(item, "/metadata/name") == Some(node))
                        .collect::<Vec<_>>();
                    inspector.entries(&items, "spec.nodeName reference");
                    for item in &items {
                        inspector.node_labels(item);
                    }
                }
            } else {
                inspector.line("Node assignment: no spec.nodeName recorded (not assigned).");
            }
            inspector.line(
                "PVC references — spec.volumes[].persistentVolumeClaim.claimName; reference only, existence not checked, NOT ownership",
            );
            let claims = raw["spec"]["volumes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|volume| text(volume, "/persistentVolumeClaim/claimName"))
                .collect::<BTreeSet<_>>();
            if claims.is_empty() {
                inspector.line("  No PVC claimName references recorded in this Pod.");
            }
            for claim in claims {
                inspector.line(&format!(
                    "  + namespace={} claimName={}",
                    namespace.map(single).unwrap_or_else(|| "unknown".into()),
                    single(claim)
                ));
            }
        }
        ("karpenter.sh", "NodePool") => {
            let claim_version = version.split_once('/').map_or("v1", |(_, version)| version);
            if let Some(items) = inspector.read(
                api("karpenter.sh", claim_version, "nodeclaims", "NodeClaim", false),
                None,
                "NodeClaims — ownership by NodePool ownerReferences UID",
            ) {
                inspector.entries(&owned(items, uid), &format!("owner UID={}", single(uid)));
            }
            if let Some(items) = inspector.read(
                nodes(),
                None,
                "Nodes — karpenter.sh/nodepool label association, NOT ownership",
            ) {
                let items = items
                    .into_iter()
                    .filter(|item| {
                        item["metadata"]["labels"]["karpenter.sh/nodepool"].as_str() == Some(name)
                    })
                    .collect::<Vec<_>>();
                inspector.entries(
                    &items,
                    &format!("karpenter.sh/nodepool={}; NOT ownership", single(name)),
                );
            }
        }
        ("", "Service") => {
            if let Some(namespace) = inspector.namespace(namespace) {
                inspector.service(raw, namespace, None);
            }
        }
        ("", "PersistentVolumeClaim") => {
            if let Some(volume) = text(raw, "/spec/volumeName").filter(|name| !name.is_empty()) {
                inspector.line(&format!(
                    "PV binding reference: spec.volumeName={} (NOT ownership)",
                    single(volume)
                ));
                if let Some(items) = inspector.read(
                    api("", "v1", "persistentvolumes", "PersistentVolume", false),
                    None,
                    "PersistentVolume — cluster-scoped binding lookup by spec.volumeName",
                ) {
                    let items = items
                        .into_iter()
                        .filter(|item| text(item, "/metadata/name") == Some(volume))
                        .collect::<Vec<_>>();
                    inspector.entries(&items, "PVC spec.volumeName binding reference");
                    for item in items {
                        inspector.claim_ref(&item);
                        let reciprocal = !uid.is_empty()
                            && namespace.is_some()
                            && text(&item, "/spec/claimRef/uid") == Some(uid)
                            && text(&item, "/spec/claimRef/name") == Some(name)
                            && text(&item, "/spec/claimRef/namespace") == namespace;
                        inspector.line(if reciprocal {
                            "    Reciprocal binding confirmed by claimRef UID, name and namespace."
                        } else {
                            "    Reciprocal binding NOT confirmed: claimRef UID/name/namespace missing or different."
                        });
                    }
                }
            } else {
                inspector.line("PV binding: no spec.volumeName recorded in this PVC.");
            }
        }
        ("", "PersistentVolume") => inspector.claim_ref(raw),
        _ => inspector.line(
            "No relationship resolver for this API type. Unknown CRD dependencies are not inferred.",
        ),
    }
    Ok(inspector.out)
}

struct Inspector<'a, F> {
    target: &'a Target,
    list: F,
    out: String,
    lines: usize,
    cache: BTreeMap<String, Option<Vec<Value>>>,
}

impl<F: FnMut(&Type, &Target) -> Result<Value>> Inspector<'_, F> {
    fn line(&mut self, line: &str) {
        self.lines += 1;
        if self.lines == 501 {
            self.out.push_str("Display truncated after 500 lines. Narrow the scope or inspect individual resources.\n");
        }
        if self.lines > 500 {
            return;
        }
        self.out.push_str(line);
        self.out.push('\n');
    }

    fn namespace<'a>(&mut self, namespace: Option<&'a str>) -> Option<&'a str> {
        if namespace.is_none_or(str::is_empty) {
            self.line("  unavailable: resource namespace missing; refusing an ambiguous namespaced lookup");
            None
        } else {
            namespace
        }
    }

    fn read(&mut self, ty: Type, namespace: Option<&str>, heading: &str) -> Option<Vec<Value>> {
        let target = Target {
            context: self.target.context.clone(),
            namespace: namespace.map(str::to_owned),
        };
        let scope = if ty.namespaced {
            namespace
                .map(|ns| format!("namespace={}", single(ns)))
                .unwrap_or_else(|| "cluster-wide/all namespaces".into())
        } else {
            "cluster-scoped".into()
        };
        self.line(&format!("{heading} [{scope}]"));
        let key = format!("{}/{}/{}", ty.api(), ty.plural, namespace.unwrap_or("*"));
        if let Some(items) = self.cache.get(&key) {
            return items.clone();
        }
        let result = match (self.list)(&ty, &target) {
            Ok(value) => {
                let Some(items) = value.get("items").and_then(Value::as_array) else {
                    self.line("  unavailable: invalid API response (missing items array)");
                    return None;
                };
                if text(&value, "/metadata/continue").is_some_and(|token| !token.is_empty())
                    || value
                        .pointer("/metadata/remainingItemCount")
                        .and_then(Value::as_u64)
                        .is_some_and(|count| count > 0)
                {
                    self.line(
                        "  Partial listing: additional items remain; results are incomplete.",
                    );
                }
                Some(
                    items
                        .iter()
                        .filter(|item| {
                            !ty.namespaced
                                || namespace.is_none()
                                || text(item, "/metadata/namespace") == namespace
                        })
                        .cloned()
                        .collect(),
                )
            }
            Err(error) => {
                self.line(&format!("  unavailable: {}", single(&format!("{error:#}"))));
                None
            }
        };
        self.cache.insert(key, result.clone());
        result
    }

    fn route(&mut self, raw: &Value, namespace: &str, visited: &mut BTreeSet<String>) {
        let kind = text(raw, "/kind").unwrap_or("unknown");
        let key = format!("{namespace}/{kind}/{}", field(raw, "/metadata/name"));
        if !visited.insert(key.clone()) {
            self.line(&format!(
                "  Already visited {key}; duplicate or cyclic delegation stopped."
            ));
            return;
        }
        if visited.len() > 32 || self.lines > 500 {
            self.line("  Routing trace truncated: at most 32 route objects / 500 display lines.");
            return;
        }
        self.line(&format!("Route configuration: {} ({kind})", identity(raw)));
        self.line("  Configuration/reference evidence only; no DNS lookup, live request, or Envoy config verification.");
        for (label, pointer) in [
            ("Virtual host", "/spec/virtualhost"),
            ("Hostnames", "/spec/hostnames"),
            ("Ingress class", "/spec/ingressClassName"),
            ("TLS references (secrets not read)", "/spec/tls"),
            (
                "Parent Gateway references (attachment is not inferred)",
                "/spec/parentRefs",
            ),
            ("Gateway listeners", "/spec/listeners"),
            ("Gateway addresses", "/status/addresses"),
            (
                "Status (check observedGeneration and parent conditions)",
                "/status",
            ),
        ] {
            if let Some(value) = raw.pointer(pointer) {
                self.line(&format!("  {label}: {}", compact_json(value)));
            }
        }
        if let Some(class) = raw["metadata"]["annotations"]["kubernetes.io/ingress.class"].as_str()
        {
            self.line(&format!("  Ingress class annotation: {}", single(class)));
        }
        if kind == "Gateway" {
            self.line("  Gateway resource is listener configuration, not a separate guaranteed packet hop. Inspect HTTPRoutes and their status.parents for attachments.");
            return;
        }
        let mut backends = Vec::new();
        let mut delegates = Vec::new();
        match kind {
            "HTTPProxy" | "IngressRoute" => {
                for route in raw["spec"]["routes"].as_array().into_iter().flatten() {
                    self.line(&format!(
                        "  Route conditions: {}",
                        compact_json(&route["conditions"])
                    ));
                    if let Some(match_) = route.get("match") {
                        self.line(&format!("  Route match: {}", compact_json(match_)));
                    }
                    backends.extend(route["services"].as_array().into_iter().flatten().cloned());
                    if let Some(delegate) = route.get("delegate") {
                        delegates.push(delegate.clone());
                    }
                }
                delegates.extend(
                    raw["spec"]["includes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
                if raw["spec"]["tcpproxy"].is_object() {
                    self.line("  TCP proxy configured; not an HTTP hostname/path route.");
                    backends.extend(
                        raw["spec"]["tcpproxy"]["services"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .cloned(),
                    );
                }
            }
            "HTTPRoute" => {
                self.line("  Cross-namespace backend authorization is NOT inferred; inspect ReferenceGrants and ResolvedRefs status.");
                for rule in raw["spec"]["rules"].as_array().into_iter().flatten() {
                    self.line(&format!(
                        "  HTTPRoute matches: {}",
                        compact_json(&rule["matches"])
                    ));
                    if let Some(filters) = rule.get("filters") {
                        self.line(&format!(
                            "  Filters (may redirect or rewrite): {}",
                            compact_json(filters)
                        ));
                    }
                    backends.extend(
                        rule["backendRefs"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .cloned(),
                    );
                }
            }
            "Ingress" => {
                if let Some(backend) = raw["spec"]
                    .get("defaultBackend")
                    .or_else(|| raw["spec"].get("backend"))
                {
                    self.line("  Default backend:");
                    backends.push(ingress_backend(backend));
                }
                for rule in raw["spec"]["rules"].as_array().into_iter().flatten() {
                    self.line(&format!("  Host: {}", field(rule, "/host")));
                    for path in rule["http"]["paths"].as_array().into_iter().flatten() {
                        self.line(&format!(
                            "  Path: {} ({})",
                            field(path, "/path"),
                            field(path, "/pathType")
                        ));
                        backends.push(ingress_backend(&path["backend"]));
                    }
                }
            }
            _ => {}
        }
        let mut resolved = BTreeSet::new();
        for backend in backends {
            if self.lines > 500 || resolved.len() >= 32 {
                self.line(
                    "  Backend trace truncated after 32 unique references / 500 display lines.",
                );
                break;
            }
            let name = text(&backend, "/name").unwrap_or("");
            let backend_ns = text(&backend, "/namespace").unwrap_or(namespace);
            let port = backend.get("port");
            self.line(&format!("  Backend reference: {}", compact_json(&backend)));
            if backend.get("weight").and_then(Value::as_u64) == Some(0) {
                self.line("    weight=0: no forwarding is configured for this backend.");
                continue;
            }
            if name.is_empty()
                || text(&backend, "/group").is_some_and(|group| !group.is_empty())
                || text(&backend, "/kind").is_some_and(|kind| kind != "Service")
            {
                self.line("    unavailable: missing Service name or unsupported non-core-Service backend.");
                continue;
            }
            if backend_ns != namespace {
                self.line("    Cross-namespace reference only; not queried outside this route's namespace. Select the referenced namespace to inspect it.");
                continue;
            }
            if !resolved.insert(format!(
                "{name}/{}",
                port.map(compact_json).unwrap_or_default()
            )) {
                continue;
            }
            if let Some(services) = self.read(
                api("", "v1", "services", "Service", true),
                Some(namespace),
                "Backend Services",
            ) {
                if let Some(service) = services
                    .iter()
                    .find(|service| text(service, "/metadata/name") == Some(name))
                {
                    self.service(service, namespace, port);
                } else {
                    self.line("    No matching Service in returned scoped items.");
                }
            }
        }
        for delegate in delegates {
            self.line(&format!(
                "  Delegated route reference: {}",
                compact_json(&delegate)
            ));
            let name = text(&delegate, "/name").unwrap_or("");
            if name.is_empty() {
                self.line("    unavailable: delegated route name missing");
                continue;
            }
            if text(&delegate, "/namespace").unwrap_or(namespace) != namespace {
                self.line("    Cross-namespace delegation recorded, not queried; select the referenced namespace.");
                continue;
            }
            if visited.len() >= 32 || self.lines > 500 {
                self.line(
                    "    Delegation trace truncated after 32 route objects / 500 display lines.",
                );
                break;
            }
            if let Ok(ty) = crate::network::resource_type(raw)
                && let Some(routes) = self.read(ty, Some(namespace), "Delegated routes")
            {
                if let Some(child) = routes
                    .iter()
                    .find(|item| text(item, "/metadata/name") == Some(name))
                {
                    let mut child = child.clone();
                    for key in ["kind", "apiVersion"] {
                        if child.get(key).is_none() {
                            child[key] = raw[key].clone();
                        }
                    }
                    self.route(&child, namespace, visited);
                } else {
                    self.line("    No matching delegated route in returned scoped items.");
                }
            }
        }
    }

    fn service(&mut self, service: &Value, namespace: &str, route_port: Option<&Value>) {
        let name = text(service, "/metadata/name").unwrap_or("");
        let uid = text(service, "/metadata/uid").unwrap_or("");
        self.line(&format!(
            "  Service: {} [ports={}]",
            identity(service),
            compact_json(&service["spec"]["ports"])
        ));
        if let Some(port) = route_port {
            let matched = service["spec"]["ports"].as_array().is_some_and(|ports| {
                ports.iter().any(|item| {
                    item.get("port") == Some(port)
                        || (port.is_string() && item.get("name") == Some(port))
                })
            });
            self.line(if matched {
                    "    Route port matches a Service port; inspect its targetPort and EndpointSlice ports."
                } else {
                    "    WARNING: route backend port does not match a recorded Service port."
                });
        }
        if service["spec"]["type"] == "ExternalName" {
            self.line(&format!(
                "    ExternalName={} (DNS alias only; not resolved)",
                field(service, "/spec/externalName")
            ));
            return;
        }
        if let Some(items) = self.read(
            api(
                "discovery.k8s.io",
                "v1",
                "endpointslices",
                "EndpointSlice",
                true,
            ),
            Some(namespace),
            "EndpointSlices - service-name label association and/or Service owner UID",
        ) {
            let slices = items
                .iter()
                .filter(|item| {
                    item["metadata"]["labels"]["kubernetes.io/service-name"].as_str() == Some(name)
                        || owner_uid(item, uid)
                })
                .collect::<Vec<_>>();
            if slices.is_empty() {
                self.line("  No matching EndpointSlices in returned scoped items.");
            }
            for slice in slices {
                let mut evidence = Vec::new();
                if slice["metadata"]["labels"]["kubernetes.io/service-name"].as_str() == Some(name)
                {
                    evidence.push(format!(
                        "kubernetes.io/service-name={} label association, NOT ownership",
                        single(name)
                    ));
                }
                if owner_uid(slice, uid) {
                    evidence.push(format!("ownerReferences UID={}", single(uid)));
                }
                self.line(&format!(
                    "  + {} [{}]",
                    identity(slice),
                    evidence.join("; ")
                ));
                self.endpoint_slice(slice, namespace);
                if self.lines > 500 {
                    break;
                }
            }
        }
    }

    fn endpoint_slice(&mut self, slice: &Value, namespace: &str) {
        self.line(&format!(
            "  EndpointSlice ports: {}",
            compact_json(&slice["ports"])
        ));
        for endpoint in slice["endpoints"].as_array().into_iter().flatten() {
            if self.lines > 500 {
                break;
            }
            self.line(&format!(
                    "    addresses={} conditions={} (ready missing means unknown here, not verified healthy)",
                    compact_json(&endpoint["addresses"]), compact_json(&endpoint["conditions"])
                ));
            let reference = &endpoint["targetRef"];
            self.line(&format!(
                "    targetRef: {} (reference, NOT ownership)",
                compact_json(reference)
            ));
            if reference["kind"] != "Pod" {
                continue;
            }
            let pod_ns = text(reference, "/namespace").unwrap_or(namespace);
            let name = text(reference, "/name").unwrap_or("");
            let uid = text(reference, "/uid").unwrap_or("");
            if pod_ns != namespace || name.is_empty() {
                self.line(
                    "    Pod reference missing a name or outside this namespace; not queried.",
                );
                continue;
            }
            if let Some(pods) = self.read(
                pods(),
                Some(namespace),
                "Endpoint target Pods - explicit targetRef",
            ) {
                match pods
                    .iter()
                    .find(|pod| text(pod, "/metadata/name") == Some(name))
                {
                    Some(pod) if !uid.is_empty() && text(pod, "/metadata/uid") != Some(uid) => {
                        self.line("    WARNING: Pod UID differs from targetRef; it may have been replaced.");
                    }
                    Some(pod) => self.line(&format!(
                        "    + {} phase={} conditions={} [{}]",
                        identity(pod),
                        field(pod, "/status/phase"),
                        compact_json(&pod["status"]["conditions"]),
                        if uid.is_empty() {
                            "name reference only; UID missing"
                        } else {
                            "targetRef name and UID match"
                        }
                    )),
                    None => self.line("    No matching Pod in returned scoped items."),
                }
            }
        }
    }

    fn entries(&mut self, items: &[Value], evidence: &str) {
        for item in items {
            self.line(&format!("  + {} [{evidence}]", identity(item)));
        }
        if items.is_empty() {
            self.line("  No matches in returned scoped items.");
        }
    }

    fn owners(&mut self, raw: &Value) {
        self.line("Recorded ownerReferences (not resolved):");
        match raw.pointer("/metadata/ownerReferences") {
            None | Some(Value::Null) => self.line("  No ownerReferences recorded."),
            Some(Value::Array(owners)) if owners.is_empty() => {
                self.line("  No ownerReferences recorded.");
            }
            Some(Value::Array(owners)) => {
                for owner in owners {
                    let controller = owner["controller"]
                        .as_bool()
                        .map_or("unspecified", |value| if value { "true" } else { "false" });
                    self.line(&format!(
                        "  + kind={} name={} UID={} apiVersion={} controller={controller}",
                        field(owner, "/kind"),
                        field(owner, "/name"),
                        field(owner, "/uid"),
                        field(owner, "/apiVersion"),
                    ));
                }
            }
            _ => self.line("  unavailable: malformed ownerReferences"),
        }
    }

    fn node_labels(&mut self, node: &Value) {
        self.line("Nodepool label associations (NOT ownership):");
        let mut found = false;
        for key in [
            "karpenter.sh/nodepool",
            "cloud.google.com/gke-nodepool",
            "eks.amazonaws.com/nodegroup",
            "agentpool",
        ] {
            if let Some(value) = node["metadata"]["labels"][key].as_str() {
                found = true;
                self.line(&format!("  + {key}={} (label only)", single(value)));
            }
        }
        if !found {
            self.line("  No supported nodepool labels recorded on this Node.");
        }
    }

    fn claim_ref(&mut self, volume: &Value) {
        if volume
            .pointer("/spec/claimRef")
            .is_some_and(Value::is_object)
        {
            self.line(&format!(
                "  PV claimRef: namespace={} name={} UID={} (binding reference, NOT ownership; PVC existence not checked)",
                field(volume, "/spec/claimRef/namespace"),
                field(volume, "/spec/claimRef/name"),
                field(volume, "/spec/claimRef/uid"),
            ));
        } else {
            self.line("  PV claimRef: no valid spec.claimRef recorded.");
        }
    }
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

fn compact_json(value: &Value) -> String {
    let text = single(&value.to_string());
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(1024).collect();
    if chars.next().is_some() {
        out.push_str("... [truncated]");
    }
    out
}

fn ingress_backend(backend: &Value) -> Value {
    if backend["service"].is_object() {
        serde_json::json!({
            "name":backend["service"]["name"],
            "port":backend["service"]["port"].get("number").or_else(|| backend["service"]["port"].get("name")),
        })
    } else if backend.get("serviceName").is_some() {
        serde_json::json!({"name":backend["serviceName"],"port":backend["servicePort"]})
    } else {
        backend.clone()
    }
}

fn field(value: &Value, pointer: &str) -> String {
    text(value, pointer)
        .map(single)
        .unwrap_or_else(|| "<missing>".into())
}

fn single(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_control()
                || matches!(ch, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn identity(value: &Value) -> String {
    let scope = text(value, "/metadata/namespace")
        .map(|namespace| format!("{}/", single(namespace)))
        .unwrap_or_default();
    format!(
        "{scope}{} [UID={}]",
        field(value, "/metadata/name"),
        field(value, "/metadata/uid")
    )
}

fn owner_uid(value: &Value, uid: &str) -> bool {
    !uid.is_empty()
        && value["metadata"]["ownerReferences"]
            .as_array()
            .is_some_and(|owners| {
                owners
                    .iter()
                    .any(|owner| owner["uid"].as_str() == Some(uid))
            })
}

fn owned(items: Vec<Value>, uid: &str) -> Vec<Value> {
    items
        .into_iter()
        .filter(|item| owner_uid(item, uid))
        .collect()
}

fn api(group: &str, version: &str, plural: &str, kind: &str, namespaced: bool) -> Type {
    Type {
        group: group.into(),
        version: version.into(),
        plural: plural.into(),
        kind: kind.into(),
        namespaced,
    }
}

fn pods() -> Type {
    api("", "v1", "pods", "Pod", true)
}

fn nodes() -> Type {
    api("", "v1", "nodes", "Node", false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target() -> Target {
        Target {
            context: "chosen-context".into(),
            namespace: Some("selected-filter".into()),
        }
    }

    fn resource(raw: Value) -> Resource {
        Resource {
            name: text(&raw, "/metadata/name").unwrap_or("").into(),
            uid: text(&raw, "/metadata/uid").unwrap_or("").into(),
            namespace: text(&raw, "/metadata/namespace").map(str::to_owned),
            status: String::new(),
            summary: String::new(),
            raw,
        }
    }

    fn child(name: &str, uid: &str, owner_uid: &str) -> Value {
        json!({"metadata":{
            "name":name, "uid":uid, "namespace":"actual",
            "ownerReferences":[{"kind":"Deployment","name":"same-name","uid":owner_uid}]
        }})
    }

    #[test]
    fn deployment_follows_uids_not_names_and_reads_pods_only_once() {
        let selected = resource(json!({
            "apiVersion":"apps/v1","kind":"Deployment",
            "metadata":{"name":"same-name","uid":"deploy-current","namespace":"actual"}
        }));
        let mut queries = Vec::new();
        let output = report(&target(), &selected, |ty, scope| {
            assert_eq!(scope.context, "chosen-context");
            assert_eq!(scope.namespace.as_deref(), Some("actual"));
            queries.push(ty.plural.clone());
            Ok(match ty.plural.as_str() {
                "replicasets" => json!({"items":[
                    child("unrelated-name","rs-current","deploy-current"),
                    child("same-name-old","rs-old","deploy-replaced")
                ]}),
                "pods" => json!({"items":[
                    child("random-pod","p-current","rs-current"),
                    child("same-name-stale","p-old","rs-old"),
                    child("unowned","p-unowned","")
                ]}),
                _ => panic!("unexpected query"),
            })
        })
        .unwrap();
        assert_eq!(queries, ["replicasets", "pods"]);
        assert!(output.contains("unrelated-name"));
        assert!(output.contains("random-pod"));
        assert!(!output.contains("same-name-old"));
        assert!(!output.contains("same-name-stale"));
        assert!(!output.contains("unowned"));
    }

    #[test]
    fn node_assignment_is_cluster_wide_and_labels_are_not_ownership() {
        let selected = resource(json!({
            "apiVersion":"v1","kind":"Node",
            "metadata":{"name":"worker","uid":"node-uid","labels":{"karpenter.sh/nodepool":"pool-a"}}
        }));
        let output = report(&target(), &selected, |ty, scope| {
            assert_eq!(ty.plural, "pods");
            assert_eq!(scope.context, "chosen-context");
            assert_eq!(scope.namespace, None);
            Ok(json!({"items":[
                {"metadata":{"name":"assigned","namespace":"other"},"spec":{"nodeName":"worker"}},
                {"metadata":{"name":"worker-looking-name","namespace":"actual"},"spec":{"nodeName":"elsewhere"}}
            ]}))
        }).unwrap();
        assert!(output.contains("Actual resource scope: cluster-scoped"));
        assert!(output.contains("cluster-wide/all namespaces"));
        assert!(output.contains("other/assigned"));
        assert!(!output.contains("worker-looking-name"));
        assert!(output.contains("Nodepool label associations (NOT ownership)"));
        assert!(output.contains("karpenter.sh/nodepool=pool-a (label only)"));
        assert!(output.contains("No ownerReferences recorded."));
    }

    #[test]
    fn unavailable_is_not_reported_as_no_children_and_errors_are_single_line() {
        let selected = resource(json!({
            "apiVersion":"batch/v1","kind":"Job",
            "metadata":{"name":"job","uid":"job-uid","namespace":"actual"}
        }));
        let failed = report(&target(), &selected, |_, _| {
            anyhow::bail!("Forbidden\nfor chosen context\u{1b}")
        })
        .unwrap();
        let empty = report(&target(), &selected, |_, _| Ok(json!({"items":[]}))).unwrap();
        assert!(failed.contains("unavailable: Forbidden for chosen context "));
        assert!(!failed.contains("No matches"));
        assert!(!failed.contains('\u{1b}'));
        assert!(empty.contains("No matches in returned scoped items."));
        assert!(!empty.contains("unavailable"));
        let invalid = report(&target(), &selected, |_, _| Ok(json!({}))).unwrap();
        assert!(invalid.contains("unavailable: invalid API response"));
        assert!(!invalid.contains("No matches"));
    }

    #[test]
    fn pod_uses_explicit_node_and_claim_references_without_reading_secrets() {
        let selected = resource(json!({
            "apiVersion":"v1","kind":"Pod",
            "metadata":{"name":"pod\nfake","uid":"pod-uid","namespace":"actual",
                "ownerReferences":[{"kind":"ReplicaSet","name":"rs","uid":"rs-uid","controller":true}]},
            "spec":{"nodeName":"worker","volumes":[
                {"persistentVolumeClaim":{"claimName":"data"}},
                {"persistentVolumeClaim":{"claimName":"data"}},
                {"secret":{"secretName":"never-read"}}
            ]}
        }));
        let output = report(&target(), &selected, |ty, scope| {
            assert_eq!(ty.plural, "nodes");
            assert!(!ty.namespaced);
            assert_eq!(scope.namespace, None);
            Ok(json!({"items":[{"metadata":{"name":"worker","uid":"node-uid","labels":{"agentpool":"agents"}}}]}))
        }).unwrap();
        assert!(output.contains("Pod pod fake"));
        assert!(output.contains("kind=ReplicaSet name=rs UID=rs-uid"));
        assert!(output.contains("controller=true"));
        assert!(output.contains("spec.nodeName=worker (assignment, NOT ownership)"));
        assert_eq!(output.matches("claimName=data").count(), 1);
        assert!(!output.contains("never-read"));
    }

    #[test]
    fn nodepool_separates_uid_owned_claims_from_label_associated_nodes() {
        let selected = resource(json!({
            "apiVersion":"karpenter.sh/v1","kind":"NodePool",
            "metadata":{"name":"pool","uid":"pool-current"}
        }));
        let mut calls = 0;
        let output = report(&target(), &selected, |ty, scope| {
            calls += 1;
            assert_eq!(scope.namespace, None);
            Ok(match ty.plural.as_str() {
                "nodeclaims" => {
                    assert_eq!(ty.group, "karpenter.sh");
                    assert_eq!(ty.version, "v1");
                    json!({"items":[child("owned-claim","claim-uid","pool-current"),child("stale-claim","stale-uid","pool-old")]})
                }
                "nodes" => json!({"items":[
                    {"metadata":{"name":"label-node","labels":{"karpenter.sh/nodepool":"pool"}}},
                    {"metadata":{"name":"wrong-pool","labels":{"karpenter.sh/nodepool":"other"}}}
                ]}),
                _ => panic!("unexpected query"),
            })
        }).unwrap();
        assert_eq!(calls, 2);
        assert!(output.contains("owned-claim"));
        assert!(!output.contains("stale-claim"));
        assert!(output.contains("label-node"));
        assert!(!output.contains("wrong-pool"));
        assert!(output.contains("karpenter.sh/nodepool=pool; NOT ownership"));
    }

    #[test]
    fn service_distinguishes_label_from_owner_and_rejects_other_namespaces() {
        let selected = resource(json!({
            "apiVersion":"v1","kind":"Service",
            "metadata":{"name":"svc","uid":"svc-uid","namespace":"actual"}
        }));
        let output = report(&target(), &selected, |ty, scope| {
            assert_eq!(ty.group, "discovery.k8s.io");
            assert_eq!(ty.plural, "endpointslices");
            assert_eq!(scope.namespace.as_deref(), Some("actual"));
            Ok(json!({"items":[
                {"metadata":{"name":"label-slice","namespace":"actual","labels":{"kubernetes.io/service-name":"svc"}}},
                child("owned-slice","slice-uid","svc-uid"),
                child("svc-prefix-is-not-evidence","no-uid","other"),
                {"metadata":{"name":"different-namespace","namespace":"elsewhere","labels":{"kubernetes.io/service-name":"svc"}}}
            ]}))
        }).unwrap();
        assert!(output.contains("label-slice"));
        assert!(output.contains("label association, NOT ownership"));
        assert!(output.contains("owned-slice"));
        assert!(output.contains("ownerReferences UID=svc-uid"));
        assert!(!output.contains("svc-prefix-is-not-evidence"));
        assert!(!output.contains("different-namespace"));
    }

    #[test]
    fn network_route_traces_ports_endpoints_and_pod_uids_with_cached_reads() {
        let scope = Target {
            context: "chosen-context".into(),
            namespace: Some("actual".into()),
        };
        let ty = crate::network::api("projectcontour.io", "v1", "httpproxies", "HTTPProxy");
        let mut raw = crate::network::demo_list(&ty, &scope)["items"][0].clone();
        raw["kind"] = json!("HTTPProxy");
        raw["apiVersion"] = json!("projectcontour.io/v1");
        raw["spec"]["routes"][0]["services"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"gateway","port":9999}));
        let selected = resource(raw);
        let mut queries = Vec::new();
        let output = report(&scope, &selected, |ty, target| {
            assert_eq!(target, &scope);
            queries.push(ty.plural.clone());
            let mut value = crate::network::demo_list(ty, target);
            if ty.kind == "Pod" {
                value["items"][0]["metadata"]["uid"] = json!("replaced-pod");
            }
            Ok(value)
        })
        .unwrap();
        assert_eq!(queries, ["services", "endpointslices", "pods"]);
        assert!(output.contains("Route port matches"));
        assert!(output.contains("route backend port does not match"));
        assert!(output.contains("Pod UID differs"));
        assert!(output.contains("198.51.100.10"));
    }

    #[test]
    fn routing_delegation_stops_cycles_and_cross_namespace_references() {
        let selected = resource(json!({
            "kind":"HTTPProxy","apiVersion":"projectcontour.io/v1",
            "metadata":{"name":"route","namespace":"actual","uid":"route-uid"},
            "spec":{"includes":[{"name":"route"},{"name":"elsewhere","namespace":"other"}],
                "routes":[{"services":[{"name":"external","namespace":"other","port":80}]}]}
        }));
        let mut queries = 0;
        let output = report(&target(), &selected, |ty, scope| {
            assert_eq!(ty.plural, "httpproxies");
            assert_eq!(scope.namespace.as_deref(), Some("actual"));
            queries += 1;
            Ok(json!({"items":[selected.raw.clone()]}))
        })
        .unwrap();
        assert_eq!(queries, 1);
        assert!(output.contains("cyclic delegation stopped"));
        assert!(output.contains("Cross-namespace reference only"));
        assert!(output.contains("Cross-namespace delegation recorded"));
    }

    #[test]
    fn ingress_and_http_route_follow_only_core_service_backends_and_surface_denial() {
        for (group, kind, spec) in [
            (
                "networking.k8s.io",
                "Ingress",
                json!({"rules":[{"host":"api.example.invalid","http":{"paths":[{"path":"/orders","pathType":"Prefix","backend":{"service":{"name":"orders","port":{"name":"http"}}}}]}}]}),
            ),
            (
                "gateway.networking.k8s.io",
                "HTTPRoute",
                json!({"hostnames":["api.example.invalid"],"parentRefs":[{"name":"gateway"}],"rules":[{"backendRefs":[{"name":"orders","port":80},{"name":"custom","group":"example.invalid","kind":"Service","port":80}]}]}),
            ),
        ] {
            let selected = resource(json!({
                "kind":kind,"apiVersion":format!("{group}/v1"),
                "metadata":{"name":"route","namespace":"actual","uid":"route-uid"},"spec":spec
            }));
            let mut queries = 0;
            let output = report(&target(), &selected, |ty, scope| {
                assert_eq!(ty.plural, "services");
                assert_eq!(scope.namespace.as_deref(), Some("actual"));
                queries += 1;
                anyhow::bail!("Forbidden: services read denied")
            })
            .unwrap();
            assert_eq!(queries, 1);
            assert!(output.contains("api.example.invalid"));
            assert!(output.contains("unavailable: Forbidden"));
            assert!(!output.contains("No matching Service"));
            if kind == "HTTPRoute" {
                assert!(output.contains("unsupported non-core-Service"));
                assert!(output.contains("attachment is not inferred"));
            }
        }
    }

    #[test]
    fn pvc_reports_binding_and_verifies_claimref_uid() {
        let selected = resource(json!({
            "apiVersion":"v1","kind":"PersistentVolumeClaim",
            "metadata":{"name":"claim","uid":"new-claim","namespace":"actual"},
            "spec":{"volumeName":"volume"}
        }));
        for (uid, expected) in [
            ("new-claim", "Reciprocal binding confirmed"),
            ("replaced-claim", "Reciprocal binding NOT confirmed"),
        ] {
            let output = report(&target(), &selected, |ty, scope| {
                assert_eq!(ty.plural, "persistentvolumes");
                assert_eq!(scope.namespace, None);
                Ok(
                    json!({"items":[{"metadata":{"name":"volume","uid":"pv-uid"},
                    "spec":{"claimRef":{"name":"claim","namespace":"actual","uid":uid}}}]}),
                )
            })
            .unwrap();
            assert!(output.contains("spec.volumeName=volume"));
            assert!(output.contains(expected));
        }
    }

    #[test]
    fn unknown_crd_has_no_guessed_queries_and_missing_namespace_is_unavailable() {
        let selected = resource(json!({
            "apiVersion":"example.org/v1","kind":"Deployment",
            "metadata":{"name":"looks-like-deployment","uid":"custom"}
        }));
        let output = report(&target(), &selected, |_, _| panic!("must not query")).unwrap();
        assert!(output.contains("Unknown CRD dependencies are not inferred"));
        let selected = resource(json!({
            "apiVersion":"apps/v1","kind":"ReplicaSet",
            "metadata":{"name":"missing-namespace","uid":"rs"}
        }));
        let output = report(&target(), &selected, |_, _| panic!("must not query")).unwrap();
        assert!(output.contains("unavailable: resource namespace missing"));
    }
}
