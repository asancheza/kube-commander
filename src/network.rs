//! Namespace-scoped, read-only network inventory. Discovery is not a health check.

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::{backend::Target, custom::Type, model::Resource};

#[derive(serde::Serialize)]
pub struct Inventory {
    pub rows: Vec<Resource>,
    pub report: String,
    pub partial: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Services,
    EndpointSlices,
    Ingress,
    IngressRoutes,
    HTTPProxy,
    HTTPRoute,
    Gateways,
    ReferenceGrants,
    NetworkPolicies,
    CiliumNetworkPolicies,
    Components,
}

impl Filter {
    pub const ALL: [Self; 12] = [
        Self::All,
        Self::Services,
        Self::EndpointSlices,
        Self::Ingress,
        Self::IngressRoutes,
        Self::HTTPProxy,
        Self::HTTPRoute,
        Self::Gateways,
        Self::ReferenceGrants,
        Self::NetworkPolicies,
        Self::CiliumNetworkPolicies,
        Self::Components,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All resources",
            Self::Services => "Services",
            Self::EndpointSlices => "EndpointSlices",
            Self::Ingress => "Ingress",
            Self::IngressRoutes => "IngressRoutes",
            Self::HTTPProxy => "HTTPProxy",
            Self::HTTPRoute => "HTTPRoute",
            Self::Gateways => "Gateways",
            Self::ReferenceGrants => "ReferenceGrants",
            Self::NetworkPolicies => "NetworkPolicies",
            Self::CiliumNetworkPolicies => "CiliumNetworkPolicies",
            Self::Components => "Component Pods (DNS / Envoy / Contour / Cilium)",
        }
    }

    pub fn matches(self, row: &Resource) -> bool {
        let kind = match self {
            Self::All => return true,
            Self::Services => "Service",
            Self::EndpointSlices => "EndpointSlice",
            Self::Ingress => "Ingress",
            Self::IngressRoutes => "IngressRoute",
            Self::HTTPProxy => "HTTPProxy",
            Self::HTTPRoute => "HTTPRoute",
            Self::Gateways => "Gateway",
            Self::ReferenceGrants => "ReferenceGrant",
            Self::NetworkPolicies => "NetworkPolicy",
            Self::CiliumNetworkPolicies => "CiliumNetworkPolicy",
            Self::Components => "Pod",
        };
        row.raw["kind"].as_str() == Some(kind)
    }
}

pub fn supported(ty: &Type) -> bool {
    matches!(
        (ty.group.as_str(), ty.kind.as_str()),
        ("", "Service" | "Pod")
            | ("discovery.k8s.io", "EndpointSlice")
            | ("networking.k8s.io", "Ingress" | "NetworkPolicy")
            | ("projectcontour.io", "HTTPProxy")
            | ("contour.heptio.com", "IngressRoute")
            | (
                "gateway.networking.k8s.io",
                "Gateway" | "HTTPRoute" | "ReferenceGrant"
            )
            | ("cilium.io", "CiliumNetworkPolicy")
    ) && ty.namespaced
}

pub fn inventory(
    target: &Target,
    discovered: Result<Vec<Type>>,
    mut list: impl FnMut(&Type, &Target) -> Result<Value>,
) -> Result<Inventory> {
    inventory_pages(
        target,
        discovered,
        |ty, scope, page| {
            let value = list(ty, scope)?;
            ensure!(
                value
                    .pointer("/metadata/continue")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                    && value
                        .pointer("/metadata/remainingItemCount")
                        .and_then(Value::as_u64)
                        .is_none_or(|n| n == 0),
                "Incomplete resource list: additional pages remain"
            );
            let items = value["items"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("Network source has no items array"))?;
            page(items)
        },
        |_| Ok(()),
    )
}

pub fn inventory_pages(
    target: &Target,
    discovered: Result<Vec<Type>>,
    mut list: impl FnMut(&Type, &Target, &mut dyn FnMut(&[Value]) -> Result<()>) -> Result<()>,
    mut publish: impl FnMut(Vec<Resource>) -> Result<()>,
) -> Result<Inventory> {
    ensure!(
        !target.context.trim().is_empty(),
        "Network inspection requires an explicit context"
    );
    let mut result = Inventory {
        rows: vec![],
        report: format!(
            "Network (read-only)\nContext: {}\nScope: {}\n\
             Configured hostnames only: no DNS queries, exec, probes, or mutations.\n\
             Component pods are naming/label/image evidence, not installation or health checks.\n\
             A namespace filter can exclude shared DNS and ingress components.\n\n",
            target.context,
            target.namespace.as_deref().unwrap_or("all namespaces"),
        ),
        partial: false,
    };
    let mut types = match discovered {
        Ok(types) => types.into_iter().filter(supported).collect::<Vec<_>>(),
        Err(error) => {
            result.partial = true;
            result.report.push_str(&format!(
                "API discovery unavailable: {error:#}\nOnly known core Services and Pods are attempted; optional APIs are unknown.\n"
            ));
            vec![
                api("", "v1", "services", "Service"),
                api("", "v1", "pods", "Pod"),
            ]
        }
    };
    if types.is_empty() {
        result
            .report
            .push_str("No supported network APIs advertised by this discovery response.\n");
    }
    // Show useful routing data before the potentially large component-pod scan.
    types.sort_by_key(|ty| match ty.kind.as_str() {
        "Service" => 0,
        "HTTPProxy" | "HTTPRoute" | "Ingress" | "IngressRoute" => 1,
        "Gateway" => 2,
        "EndpointSlice" => 3,
        "Pod" => 5,
        _ => 4,
    });
    for ty in types {
        let mut count = 0;
        let before = result.rows.len();
        let loaded = list(&ty, target, &mut |items| {
            let retained = rows(&ty, target, json!({"items":items}))?;
            ensure!(
                result.rows.len() + retained.len() <= 100_000,
                "Network inventory exceeds 100,000 resources; narrow the namespace scope"
            );
            publish(retained.clone())?;
            count += items.len();
            result.rows.extend(retained);
            Ok(())
        });
        let displayed = result.rows.len() - before;
        match loaded {
            Ok(()) => {
                result.report.push_str(&format!(
                    "{}: {count} returned, {displayed} displayed\n",
                    ty.label(),
                ));
            }
            Err(error) => {
                result.partial = true;
                result.report.push_str(&format!(
                    "{}: unavailable: {error:#}; {count} returned, {displayed} displayed from completed pages (PARTIAL)\n",
                    ty.label(),
                ));
            }
        }
    }
    result.rows.sort_by_key(|row| {
        (
            row.namespace.clone(),
            row.raw["kind"].as_str().unwrap_or("").to_owned(),
            row.name.clone(),
        )
    });
    result.report.push_str("\nOptional APIs not advertised are not queried. Zero returned items is scoped absence, not an RBAC failure.\nSelect a route or Service and press o for recorded backend relationships.\n");
    Ok(result)
}

fn rows(ty: &Type, target: &Target, value: Value) -> Result<Vec<Resource>> {
    let mut retained = Vec::new();
    for mut row in crate::custom::rows(ty, value)? {
        if target.namespace.is_some() && row.namespace != target.namespace {
            continue;
        }
        if ty.kind == "Pod" {
            let evidence = crate::components::scan(&json!({"items":[row.raw.clone()]}))?;
            let names = evidence
                .iter()
                .filter(|c| {
                    c.signal == crate::components::Signal::Workload
                        && matches!(
                            c.name.as_str(),
                            "CoreDNS"
                                | "External DNS"
                                | "Cilium"
                                | "Contour"
                                | "Envoy"
                                | "Kapcom"
                                | "Pathfinder"
                                | "Node-local DNS"
                                | "dnsmasq"
                                | "Ingress NGINX"
                        )
                })
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>();
            if names.is_empty() {
                continue;
            }
            row.summary = format!("Pod · component evidence: {}", names.join(", "));
        } else {
            row.summary = summary(&row.raw);
        }
        if let Some(status) = row.raw["status"]["currentStatus"].as_str() {
            row.status = status.to_owned();
        }
        retained.push(row);
    }
    Ok(retained)
}

fn summary(raw: &Value) -> String {
    let kind = raw["kind"].as_str().unwrap_or("Unknown");
    let mut details = Vec::new();
    for pointer in [
        "/spec/virtualhost/fqdn",
        "/spec/virtualhost/secretName",
        "/spec/ingressClassName",
    ] {
        if let Some(text) = raw.pointer(pointer).and_then(Value::as_str) {
            details.push(text.to_owned());
        }
    }
    if let Some(class) = raw["metadata"]["annotations"]["kubernetes.io/ingress.class"].as_str() {
        details.push(format!("class={class}"));
    }
    if let Some(hosts) = raw["spec"]["hostnames"].as_array() {
        details.extend(hosts.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    if let Some(rules) = raw["spec"]["rules"].as_array() {
        details.extend(
            rules
                .iter()
                .filter_map(|rule| rule["host"].as_str())
                .map(str::to_owned),
        );
    }
    if kind == "Service" {
        details.push(format!(
            "{} · IP={}",
            raw["spec"]["type"].as_str().unwrap_or("ClusterIP"),
            raw["spec"]["clusterIP"].as_str().unwrap_or("not reported")
        ));
    }
    if kind == "EndpointSlice" {
        details.push(format!(
            "service={}",
            raw["metadata"]["labels"]["kubernetes.io/service-name"]
                .as_str()
                .unwrap_or("not reported")
        ));
    }
    for address in raw["status"]["loadBalancer"]["ingress"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(text) = address["hostname"]
            .as_str()
            .or_else(|| address["ip"].as_str())
        {
            details.push(format!("LB={text}"));
        }
    }
    format!(
        "{kind} · {}",
        if details.is_empty() {
            "o relationships · Enter JSON".into()
        } else {
            details.join(" · ")
        }
    )
}

pub fn api(group: &str, version: &str, plural: &str, kind: &str) -> Type {
    Type {
        group: group.into(),
        version: version.into(),
        plural: plural.into(),
        kind: kind.into(),
        namespaced: true,
    }
}

pub fn resource_type(raw: &Value) -> Result<Type> {
    use anyhow::Context;
    let kind = raw["kind"]
        .as_str()
        .context("Network resource kind is missing")?;
    let version = raw["apiVersion"]
        .as_str()
        .context("Network API version is missing")?;
    let (group, version) = version.split_once('/').unwrap_or(("", version));
    let plural = match (group, kind) {
        ("", "Service") => "services",
        ("", "Pod") => "pods",
        ("discovery.k8s.io", "EndpointSlice") => "endpointslices",
        ("networking.k8s.io", "Ingress") => "ingresses",
        ("networking.k8s.io", "NetworkPolicy") => "networkpolicies",
        ("projectcontour.io", "HTTPProxy") => "httpproxies",
        ("contour.heptio.com", "IngressRoute") => "ingressroutes",
        ("gateway.networking.k8s.io", "Gateway") => "gateways",
        ("gateway.networking.k8s.io", "HTTPRoute") => "httproutes",
        ("gateway.networking.k8s.io", "ReferenceGrant") => "referencegrants",
        ("cilium.io", "CiliumNetworkPolicy") => "ciliumnetworkpolicies",
        _ => anyhow::bail!("Unsupported network API type: {group}/{kind}"),
    };
    let ty = api(group, version, plural, kind);
    ty.validate()?;
    Ok(ty)
}

pub fn demo_types() -> Vec<Type> {
    vec![
        api("", "v1", "services", "Service"),
        api("", "v1", "pods", "Pod"),
        api("discovery.k8s.io", "v1", "endpointslices", "EndpointSlice"),
        api("projectcontour.io", "v1", "httpproxies", "HTTPProxy"),
    ]
}

pub fn demo_list(ty: &Type, target: &Target) -> Value {
    let ns = target.namespace.as_deref().unwrap_or("default");
    let items = match ty.kind.as_str() {
        "HTTPProxy" => vec![json!({
            "metadata":{"name":"gateway-route","namespace":ns,"uid":"demo-network-route","annotations":{"kubernetes.io/ingress.class":"contour-public"}},
            "spec":{"virtualhost":{"fqdn":"api.example.invalid","tls":{"secretName":"gateway-tls"}},"routes":[{"conditions":[{"prefix":"/"}],"services":[{"name":"gateway","port":80}]}]},
            "status":{"currentStatus":"valid"}
        })],
        "Service" => vec![json!({
            "metadata":{"name":"gateway","namespace":ns,"uid":"demo-network-service"},
            "spec":{"type":"ClusterIP","clusterIP":"198.51.100.40","ports":[{"port":80,"targetPort":8080}]}
        })],
        "EndpointSlice" => vec![json!({
            "metadata":{"name":"gateway-endpoints","namespace":ns,"uid":"demo-network-slice","labels":{"kubernetes.io/service-name":"gateway"}},
            "ports":[{"port":8080,"protocol":"TCP"}],
            "endpoints":[{"addresses":["198.51.100.10"],"conditions":{"ready":true},"targetRef":{"kind":"Pod","name":"gateway-backend","namespace":ns,"uid":"demo-network-pod"}}]
        })],
        "Pod" => vec![
            json!({"metadata":{"name":"gateway-backend","namespace":ns,"uid":"demo-network-pod"},"spec":{"containers":[{"name":"api","image":"example.invalid/api:v1"}]},"status":{"phase":"Running"}}),
            json!({"metadata":{"name":"envoy-demo","namespace":ns,"uid":"demo-network-envoy","labels":{"app":"envoy"}},"spec":{"containers":[{"name":"envoy","image":"envoyproxy/envoy:v1"}]},"status":{"phase":"Running"}}),
        ],
        _ => vec![],
    };
    json!({"items":items})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target {
            context: "chosen".into(),
            namespace: Some("payments".into()),
        }
    }

    #[test]
    fn pages_are_published_before_source_completion_and_retained_on_late_failure() {
        let published = std::cell::RefCell::new(Vec::new());
        let inventory = inventory_pages(
            &target(),
            Ok(vec![api("", "v1", "services", "Service")]),
            |ty, scope, page| {
                let value = demo_list(ty, scope);
                page(value["items"].as_array().unwrap())?;
                assert_eq!(
                    published.borrow().len(),
                    1,
                    "First page must already be visible while the source is reading"
                );
                anyhow::bail!("Second page denied");
            },
            |rows| {
                published.borrow_mut().extend(rows);
                Ok(())
            },
        )
        .unwrap();
        assert!(inventory.partial);
        assert_eq!(inventory.rows.len(), 1);
        assert_eq!(inventory.rows[0].uid, published.borrow()[0].uid);
        assert!(
            inventory
                .report
                .contains("1 displayed from completed pages (PARTIAL)")
        );
        assert!(inventory.report.contains("Second page denied"));
    }

    #[test]
    fn inventory_discovers_routes_filters_component_pods_and_preserves_scope() {
        let mut queries = Vec::new();
        let mut types = demo_types();
        types.push(api("example.invalid", "v1", "httpproxies", "HTTPProxy"));
        let inventory = inventory(&target(), Ok(types), |ty, scope| {
            assert_eq!(scope, &target());
            queries.push(ty.plural.clone());
            Ok(demo_list(ty, scope))
        })
        .unwrap();
        assert!(!inventory.partial);
        assert_eq!(queries.len(), 4);
        assert_eq!(inventory.rows.len(), 4);
        assert!(
            inventory
                .rows
                .iter()
                .all(|r| r.namespace.as_deref() == Some("payments"))
        );
        assert!(
            inventory
                .rows
                .iter()
                .any(|r| r.summary.contains("api.example.invalid") && r.status == "valid")
        );
        assert!(inventory.rows.iter().any(|r| r.summary.contains("Envoy")));
        assert!(!inventory.rows.iter().any(|r| r.name == "gateway-backend"));
    }

    #[test]
    fn denied_source_is_not_zero_and_other_sources_remain_visible() {
        let inventory = inventory(&target(), Ok(demo_types()), |ty, scope| {
            if ty.kind == "HTTPProxy" {
                anyhow::bail!("Forbidden: cannot list httpproxies");
            }
            Ok(demo_list(ty, scope))
        })
        .unwrap();
        assert!(inventory.partial);
        assert!(inventory.report.contains("unavailable: Forbidden"));
        assert!(inventory.rows.iter().any(|r| r.raw["kind"] == "Service"));
        let empty = inventory_for_empty();
        assert!(!empty.partial);
        assert!(empty.report.contains("0 returned"));
        assert!(!empty.report.contains("unavailable"));
    }

    fn inventory_for_empty() -> Inventory {
        inventory(&target(), Ok(demo_types()), |_, _| Ok(json!({"items":[]}))).unwrap()
    }

    #[test]
    fn discovery_failure_keeps_optional_apis_unknown_and_rejects_incomplete_lists() {
        let failed = inventory(
            &target(),
            Err(anyhow::anyhow!("discovery denied")),
            |ty, _| {
                assert!(matches!(ty.kind.as_str(), "Service" | "Pod"));
                Ok(json!({"items":[]}))
            },
        )
        .unwrap();
        assert!(failed.partial && failed.report.contains("optional APIs are unknown"));
        let partial = inventory(&target(), Ok(demo_types()), |_, _| {
            Ok(json!({"metadata":{"continue":"next"},"items":[]}))
        })
        .unwrap();
        assert!(partial.partial && partial.report.contains("additional pages remain"));
    }
}
