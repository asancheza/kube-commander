//! Read-only CRD discovery and instance normalization.
//!
//! Callers collect all list pages before calling these functions. Definitions
//! without a served version are omitted; malformed definitions are errors, not
//! an invitation to guess a version. No discovery, network, or mutation occurs.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::model::Resource;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Type {
    pub group: String,
    pub version: String,
    pub plural: String,
    pub kind: String,
    pub namespaced: bool,
}

impl Type {
    pub fn label(&self) -> String {
        let qualified = if self.group.is_empty() {
            self.plural.clone()
        } else {
            format!("{}.{}", self.plural, self.group)
        };
        format!("{} · {qualified} · {}", self.kind, self.version)
    }

    pub fn discovered(output: &str) -> Result<Vec<Type>> {
        let mut result = Vec::new();
        for line in output.lines().filter(|line| !line.trim().is_empty()) {
            let fields: Vec<_> = line.split_whitespace().collect();
            let scope = fields
                .iter()
                .enumerate()
                .skip(2)
                .find(|(_, field)| matches!(**field, "true" | "false"))
                .map(|(index, _)| index)
                .context("Invalid api-resources output: missing namespace scope")?;
            ensure!(
                scope >= 2 && fields.len() > scope + 2,
                "Invalid api-resources columns"
            );
            let plural = fields[0];
            if plural.contains('/') {
                continue;
            }
            let api = fields[scope - 1];
            let (group, version) = api.split_once('/').unwrap_or(("", api));
            let ty = Type {
                group: group.into(),
                version: version.into(),
                plural: plural.into(),
                kind: fields[scope + 1].into(),
                namespaced: fields[scope] == "true",
            };
            if ty.group.is_empty() && ty.plural == "secrets" {
                continue;
            }
            ty.validate()?;
            let tail = fields[scope + 2..].join(" ");
            let verbs = if let Some(tail) = tail.strip_prefix('[') {
                tail.split_once(']')
                    .context("Unterminated api-resources verbs")?
                    .0
            } else {
                fields[scope + 2]
            };
            ensure!(
                verbs
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .any(|verb| verb == "list"),
                "API resource does not advertise list"
            );
            result.push(ty);
        }
        result.sort_by_key(Type::label);
        result
            .dedup_by(|a, b| a.group == b.group && a.version == b.version && a.plural == b.plural);
        Ok(result)
    }

    /// Validate before using this path; the return type deliberately stays String.
    pub fn api(&self) -> String {
        if self.group.is_empty() {
            format!("/api/{}", self.version)
        } else {
            format!("/apis/{}/{}", self.group, self.version)
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !(self.group.is_empty() && self.plural == "secrets"),
            "Core Secrets are excluded from the resource explorer"
        );
        ensure!(
            self.group.is_empty()
                || (self.group.len() <= 253 && self.group.split('.').all(dns_label)),
            "Invalid API group: {:?}",
            self.group
        );
        ensure!(
            dns_label(&self.version),
            "Invalid API version: {:?}",
            self.version
        );
        ensure!(
            dns_label(&self.plural) && self.plural.as_bytes()[0].is_ascii_lowercase(),
            "Invalid resource plural: {:?}",
            self.plural
        );
        ensure!(
            !self.kind.is_empty()
                && self.kind.len() <= 253
                && self.kind.as_bytes()[0].is_ascii_alphabetic()
                && self.kind.bytes().all(|c| c.is_ascii_alphanumeric()),
            "Invalid resource kind: {:?}",
            self.kind
        );
        Ok(())
    }
}

fn dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn required<'a>(value: &'a Value, pointer: &str) -> Result<&'a str> {
    let text = value
        .pointer(pointer)
        .and_then(Value::as_str)
        .with_context(|| format!("Missing or non-string {pointer}"))?;
    ensure!(
        !text.trim().is_empty() && !text.chars().any(char::is_control),
        "Empty or invalid {pointer}"
    );
    Ok(text)
}

fn items(value: &Value) -> Result<&Vec<Value>> {
    value
        .get("items")
        .and_then(Value::as_array)
        .context("Expected a resource list with an items array")
}

/// Prefer the served storage version, otherwise the first served version.
///
/// Establishment is not inferred from optional status conditions: the CRD's
/// advertised served versions are used, and the caller must surface read errors.
pub fn definitions(value: Value) -> Result<Vec<Type>> {
    let mut types = Vec::new();
    for (index, item) in items(&value)?.iter().enumerate() {
        let parse = || -> Result<Option<Type>> {
            let group = required(item, "/spec/group")?.to_owned();
            let plural = required(item, "/spec/names/plural")?.to_owned();
            let kind = required(item, "/spec/names/kind")?.to_owned();
            let namespaced = match required(item, "/spec/scope")? {
                "Namespaced" => true,
                "Cluster" => false,
                scope => anyhow::bail!("Invalid CRD scope: {scope:?}"),
            };
            let versions = item
                .pointer("/spec/versions")
                .and_then(Value::as_array)
                .context("Missing or invalid /spec/versions")?;
            ensure!(!versions.is_empty(), "CRD has no advertised versions");
            let mut selected = None;
            let mut storage_seen = false;
            for version in versions {
                let name = required(version, "/name")?;
                let served = version["served"]
                    .as_bool()
                    .context("Version has no boolean served flag")?;
                let storage = match version.get("storage") {
                    None => false,
                    Some(value) => value.as_bool().context("Invalid version storage flag")?,
                };
                let ty = Type {
                    group: group.clone(),
                    version: name.to_owned(),
                    plural: plural.clone(),
                    kind: kind.clone(),
                    namespaced,
                };
                ty.validate()?;
                if served && storage {
                    ensure!(
                        !storage_seen,
                        "CRD advertises multiple served storage versions"
                    );
                    selected = Some(ty);
                    storage_seen = true;
                } else if served && selected.is_none() {
                    selected = Some(ty);
                }
            }
            Ok(selected)
        };
        if let Some(ty) = parse().with_context(|| format!("Invalid CRD at items[{index}]"))? {
            ensure!(
                !types
                    .iter()
                    .any(|other: &Type| { other.group == ty.group && other.plural == ty.plural }),
                "Duplicate CRD: {}.{}",
                ty.plural,
                ty.group
            );
            types.push(ty);
        }
    }
    types.sort_by_key(Type::label);
    Ok(types)
}

/// Normalize a complete instance list without losing fields in the raw object.
///
/// Missing TypeMeta is stamped from discovery. Conflicting TypeMeta, missing
/// identity, and scope mismatches fail the whole list instead of hiding rows.
pub fn rows(ty: &Type, value: Value) -> Result<Vec<Resource>> {
    ty.validate()?;
    let api_version = if ty.group.is_empty() {
        ty.version.clone()
    } else {
        format!("{}/{}", ty.group, ty.version)
    };
    let mut resources = Vec::new();
    for (index, item) in items(&value)?.iter().enumerate() {
        let parse = || -> Result<Resource> {
            ensure!(item.is_object(), "Instance is not an object");
            let name = required(item, "/metadata/name")?.to_owned();
            let uid = required(item, "/metadata/uid")?.to_owned();
            let namespace = if ty.namespaced {
                let namespace = required(item, "/metadata/namespace")?;
                ensure!(dns_label(namespace), "Invalid namespace: {namespace:?}");
                Some(namespace.to_owned())
            } else {
                ensure!(
                    item.pointer("/metadata/namespace")
                        .is_none_or(|value| { value.is_null() || value.as_str() == Some("") }),
                    "Cluster-scoped instance unexpectedly has a namespace"
                );
                None
            };
            let mut raw = item.clone();
            for (field, expected) in [("apiVersion", &api_version), ("kind", &ty.kind)] {
                if let Some(actual) = raw.get(field) {
                    ensure!(
                        actual.as_str() == Some(expected.as_str()),
                        "Instance {field} does not match discovered type {expected}"
                    );
                } else {
                    raw[field] = json!(expected);
                }
            }
            Ok(Resource {
                name,
                uid,
                namespace,
                status: status(&raw),
                summary: summary(&raw),
                raw,
            })
        };
        resources.push(parse().with_context(|| format!("Invalid {} at items[{index}]", ty.kind))?);
    }
    resources.sort_by_key(Resource::identity);
    Ok(resources)
}

fn compact(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

fn status(raw: &Value) -> String {
    if raw
        .pointer("/metadata/deletionTimestamp")
        .is_some_and(|v| !v.is_null())
    {
        return "Terminating".into();
    }
    // A failed Job falls through so its condition can explain the reason.
    if let Some((state, _)) = crate::metrics::inventory_state(raw)
        && !(raw["kind"] == "Job" && state == "Failed")
    {
        return state.into();
    }
    let conditions = raw
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    // Error conditions have inverse polarity; never equate their True to health.
    let adverse = |c: &&Value| {
        matches!(
            c["type"].as_str(),
            Some("Failed" | "Failure" | "Degraded" | "Error" | "ErrorOccurred" | "Stalled")
        ) && c["status"] == "True"
    };
    let ready = conditions.iter().find(|c| c["type"] == "Ready");
    let condition = conditions
        .iter()
        .find(adverse)
        .or(ready)
        .or_else(|| {
            conditions
                .iter()
                .find(|c| matches!(c["status"].as_str(), Some("False" | "Unknown")))
        })
        .or_else(|| conditions.first());
    if let Some(condition) = condition {
        let generation = raw.pointer("/metadata/generation").and_then(Value::as_u64);
        let observed = condition
            .get("observedGeneration")
            .or_else(|| raw.pointer("/status/observedGeneration"))
            .and_then(Value::as_u64);
        if generation.zip(observed).is_some_and(|(g, o)| o < g) {
            return "Reconciling (stale status)".into();
        }
        let name = condition["type"].as_str().unwrap_or("Condition");
        let value = condition["status"].as_str().unwrap_or("Unknown");
        let label = match (name, value) {
            ("Ready", "True") => "Ready".into(),
            ("Ready", "False") => "NotReady".into(),
            ("Ready", "Unknown") => "Unknown".into(),
            (_, "True" | "False" | "Unknown") => format!("{name}={value}"),
            _ => format!("{name}=Unknown"),
        };
        let reason = condition["reason"].as_str().unwrap_or("");
        return compact(
            &if reason.is_empty() {
                label
            } else {
                format!("{label} ({reason})")
            },
            120,
        );
    }
    if raw["kind"] == "CronJob" {
        let active = raw
            .pointer("/status/active")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let scheduling = if raw["spec"]["suspend"] == true {
            "Suspended"
        } else {
            "Schedule enabled"
        };
        return format!("{scheduling} · {active} active Jobs");
    }
    raw.pointer("/status/phase")
        .and_then(Value::as_str)
        .filter(|phase| !phase.trim().is_empty())
        .map(|phase| compact(phase, 120))
        .unwrap_or_else(|| "Unknown".into())
}

fn summary(raw: &Value) -> String {
    let mut details = Vec::new();
    if let Some((_, Some((ready, desired)))) = crate::metrics::inventory_state(raw) {
        details.push(format!("{ready}/{desired} ready"));
    }
    for (label, pointer) in [
        ("resources", "/status/resources"),
        ("limits", "/spec/limits"),
        ("capacity", "/status/capacity"),
        ("target", "/spec/scaleTargetRef/name"),
    ] {
        if let Some(value) = raw.pointer(pointer)
            && let Some(text) = summary_value(value)
        {
            details.push(format!("{label}: {text}"));
        }
    }
    for section in ["status", "spec"] {
        if let Some(object) = raw[section].as_object() {
            for (key, value) in object {
                if matches!(
                    key.as_str(),
                    "conditions"
                        | "phase"
                        | "observedGeneration"
                        | "resources"
                        | "limits"
                        | "capacity"
                ) || value.is_object()
                    || value.is_array()
                    || value.is_null()
                {
                    continue;
                }
                if let Some(text) = summary_value(value) {
                    details.push(format!("{section}.{key}: {text}"));
                }
                if details.len() >= 6 {
                    break;
                }
            }
        }
        if details.len() >= 6 {
            break;
        }
    }
    if details.is_empty() {
        "No spec/status summary".into()
    } else {
        compact(&details.join(" · "), 220)
    }
}

fn summary_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(compact(text, 80)),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        Value::Object(object) => {
            let fields: Vec<_> = object
                .iter()
                .filter(|(_, v)| !v.is_object() && !v.is_array() && !v.is_null())
                .take(4)
                .filter_map(|(k, v)| summary_value(v).map(|v| format!("{k}={v}")))
                .collect();
            (!fields.is_empty()).then(|| fields.join(", "))
        }
        _ => None,
    }
}

pub fn demo_types() -> Vec<Type> {
    vec![
        Type {
            group: "karpenter.sh".into(),
            version: "v1".into(),
            plural: "nodepools".into(),
            kind: "NodePool".into(),
            namespaced: false,
        },
        Type {
            group: "keda.sh".into(),
            version: "v1alpha1".into(),
            plural: "scaledobjects".into(),
            kind: "ScaledObject".into(),
            namespaced: true,
        },
    ]
}

/// Synthetic rows only; unknown types intentionally have no demo instances.
pub fn demo_rows(ty: &Type) -> Vec<Resource> {
    let item = match (ty.group.as_str(), ty.plural.as_str(), ty.kind.as_str()) {
        ("karpenter.sh", "nodepools", "NodePool") if !ty.namespaced => json!({
            "metadata": {"name": "demo-workers", "uid": "demo-nodepool", "generation": 1},
            "spec": {"limits": {"cpu": "100", "memory": "400Gi"}},
            "status": {
                "resources": {"cpu": "12", "memory": "48Gi", "nodes": "3"},
                "conditions": [{"type": "Ready", "status": "True", "observedGeneration": 1}]
            }
        }),
        ("keda.sh", "scaledobjects", "ScaledObject") if ty.namespaced => json!({
            "metadata": {"name": "demo-queue", "namespace": "default", "uid": "demo-scaler"},
            "spec": {"scaleTargetRef": {"name": "demo-worker"}, "maxReplicaCount": 10},
            "status": {"conditions": [
                {"type": "Ready", "status": "False", "reason": "TriggerError"},
                {"type": "Active", "status": "Unknown"}
            ]}
        }),
        _ => return Vec::new(),
    };
    rows(ty, json!({"items": [item]})).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_discovery_resolves_plural_scope_and_served_version_without_crd_definitions() {
        let safe = Type::discovered(
            "pods po v1 true Pod get,list,watch\nsecrets v1 true Secret get,list,watch\n",
        )
        .unwrap();
        assert_eq!(safe.len(), 1);
        assert_eq!(safe[0].plural, "pods");
        let mut forbidden = safe[0].clone();
        forbidden.plural = "secrets".into();
        assert!(forbidden.validate().is_err());
        let types = Type::discovered("nodepools np karpenter.sh/v1beta1 false NodePool delete,get,list,watch all\npods po v1 true Pod get,list,watch\nwidgets example.org/v1 true Widget get,list\n").unwrap();
        let pool = types.iter().find(|ty| ty.kind == "NodePool").unwrap();
        assert_eq!(pool.api(), "/apis/karpenter.sh/v1beta1");
        assert!(!pool.namespaced && pool.label().contains("nodepools.karpenter.sh"));
        assert!(
            types
                .iter()
                .find(|ty| ty.plural == "widgets")
                .unwrap()
                .namespaced
        );
        assert!(Type::discovered("bad output").is_err());
        assert_eq!(
            Type::discovered("nodepools np karpenter.sh/v1 false NodePool [get list watch] []")
                .unwrap()[0]
                .plural,
            "nodepools"
        );
        assert!(
            Type::discovered("nodepools np karpenter.sh/../../v1 false NodePool list").is_err()
        );
    }

    #[test]
    fn cronjob_suspension_does_not_hide_active_jobs_or_imply_controller_health() {
        let mut raw = json!({"kind":"CronJob","spec":{"suspend":true},"status":{"active":[{"name":"existing"}]}});
        assert_eq!(status(&raw), "Suspended · 1 active Jobs");
        raw["spec"]["suspend"] = json!(false);
        assert_eq!(status(&raw), "Schedule enabled · 1 active Jobs");
        let retrying =
            json!({"apiVersion":"batch/v1","kind":"Job","status":{"failed":2,"active":1}});
        assert_eq!(status(&retrying), "Active");
        assert!(summary(&retrying).contains("status.failed: 2"));
        assert_eq!(
            status(&json!({"apiVersion":"batch/v1","kind":"Job",
                "status":{"conditions":[{"type":"Complete","status":"True","reason":"CompletionsReached"}]}})),
            "Succeeded"
        );
    }

    fn definition(versions: Value) -> Value {
        json!({"spec": {
            "group": "karpenter.sh", "scope": "Cluster",
            "names": {"plural": "nodepools", "kind": "NodePool"},
            "versions": versions
        }})
    }

    fn instance() -> Value {
        json!({"metadata": {"name": "workers", "uid": "pool-1"}})
    }

    #[test]
    fn selects_only_served_versions_preferring_storage() {
        let versions = json!([
            {"name": "v1alpha1", "served": false, "storage": false},
            {"name": "v1beta1", "served": true, "storage": false},
            {"name": "v1", "served": true, "storage": true}
        ]);
        let types = definitions(json!({"items": [definition(versions.clone())]})).unwrap();
        assert_eq!(types[0].version, "v1");
        let mut fallback = versions;
        fallback[2]["served"] = json!(false);
        assert_eq!(
            definitions(json!({"items": [definition(fallback)]})).unwrap()[0].version,
            "v1beta1"
        );
        assert!(
            definitions(json!({"items": [definition(json!([
                {"name": "v1", "served": false, "storage": true}
            ]))]}))
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn rejects_malformed_definitions_and_unsafe_segments() {
        for bad in [
            json!(null),
            definition(json!([])),
            definition(json!([{"name": "v1", "served": "true"}])),
            definition(json!([{"name": "../v1", "served": true}])),
        ] {
            assert!(definitions(json!({"items": [bad]})).is_err());
        }
        for bad in ["..", "../evil", "v1?watch=true", "%2f", "v1/../v2", "v1\n"] {
            let mut ty = demo_types().remove(0);
            ty.version = bad.into();
            assert!(ty.validate().is_err(), "{bad:?}");
            ty.version = "v1".into();
            ty.group = bad.into();
            assert!(ty.validate().is_err(), "{bad:?}");
            ty.group = "example.io".into();
            ty.plural = bad.into();
            assert!(ty.validate().is_err(), "{bad:?}");
        }
        let mut invalid_scope = definition(json!([{"name": "v1", "served": true}]));
        invalid_scope["spec"]["scope"] = json!("Global");
        assert!(definitions(json!({"items": [invalid_scope]})).is_err());
    }

    #[test]
    fn enforces_scope_and_stamps_missing_type_meta_without_losing_raw() {
        let mut ty = demo_types().remove(0);
        let raw = instance();
        let result = rows(&ty, json!({"items": [raw.clone()]})).unwrap();
        assert!(result[0].namespace.is_none());
        assert_eq!(result[0].raw["apiVersion"], "karpenter.sh/v1");
        assert_eq!(result[0].raw["kind"], "NodePool");
        assert_eq!(result[0].raw["metadata"], raw["metadata"]);
        assert_eq!(ty.api(), "/apis/karpenter.sh/v1");
        ty.namespaced = true;
        assert!(rows(&ty, json!({"items": [raw.clone()]})).is_err());
        let mut namespaced = raw;
        namespaced["metadata"]["namespace"] = json!("team-a");
        assert_eq!(
            rows(&ty, json!({"items": [namespaced.clone()]})).unwrap()[0].namespace,
            Some("team-a".into())
        );
        ty.namespaced = false;
        assert!(rows(&ty, json!({"items": [namespaced]})).is_err());
        ty.group.clear();
        assert_eq!(ty.api(), "/api/v1");
        assert_eq!(
            rows(&ty, json!({"items": [instance()]})).unwrap()[0].raw["apiVersion"],
            "v1"
        );
    }

    #[test]
    fn rejects_malformed_instances_instead_of_returning_partial_rows() {
        let ty = demo_types().remove(0);
        assert!(rows(&ty, json!({})).is_err());
        for bad in [
            json!(null),
            json!({"metadata": {"name": "no-uid"}}),
            json!({"metadata": {"uid": "no-name"}}),
            json!({"metadata": {"name": "", "uid": "id"}}),
            json!({"metadata": {"name": "pool", "uid": 42}}),
        ] {
            assert!(rows(&ty, json!({"items": [instance(), bad]})).is_err());
        }
        for (field, value) in [("kind", "Pod"), ("apiVersion", "karpenter.sh/v99")] {
            let mut bad = instance();
            bad[field] = json!(value);
            assert!(rows(&ty, json!({"items": [bad]})).is_err());
        }
    }

    #[test]
    fn reports_conditions_without_inventing_health() {
        for (value, expected) in [
            ("True", "Ready"),
            ("False", "NotReady"),
            ("Unknown", "Unknown"),
            ("invalid", "Ready=Unknown"),
        ] {
            assert_eq!(
                status(&json!({"status": {"conditions": [
                    {"type": "Ready", "status": value}
                ]}})),
                expected
            );
        }
        assert_eq!(status(&instance()), "Unknown");
        assert_eq!(status(&json!({"status": {"phase": "Failed"}})), "Failed");
        assert_eq!(
            status(&json!({"status": {"conditions": [
                {"type": "Active", "status": "False"}
            ]}})),
            "Active=False"
        );
        assert_eq!(
            status(&json!({"status": {"conditions": [
                {"type": "Ready", "status": "True"},
                {"type": "Degraded", "status": "True", "reason": "Broken"}
            ]}})),
            "Degraded=True (Broken)"
        );
        assert_eq!(
            status(&json!({
                "metadata": {"generation": 2},
                "status": {"conditions": [
                    {"type": "Ready", "status": "True", "observedGeneration": 1}
                ]}
            })),
            "Reconciling (stale status)"
        );
        assert_eq!(
            status(&json!({
                "metadata": {"deletionTimestamp": "2026-12-01T10:00:00Z"},
                "status": {"phase": "Running"}
            })),
            "Terminating"
        );
    }

    /// Lists opened from an Overview card must agree with the card about which
    /// resources need attention.
    #[test]
    fn built_in_inventory_status_and_health_match_the_overview_cards() {
        use crate::metrics;
        let ty = |group: &str, plural: &str, kind: &str| Type {
            group: group.into(),
            version: "v1".into(),
            plural: plural.into(),
            kind: kind.into(),
            namespaced: kind != "PersistentVolume",
        };
        let condition =
            |kind: &str| json!({"status":{"conditions":[{"type":kind,"status":"True"}]}});
        let phase = |phase: &str| json!({"status":{"phase":phase}});
        // Each case: raw spec/status, expected status, whether it needs attention.
        let check = |ty: &Type,
                     cases: Vec<(Value, &str, bool)>,
                     attention: &dyn Fn(&Value) -> usize| {
            let list = json!({"items": cases.iter().enumerate().map(|(index, (raw, _, _))| {
                let mut raw = raw.clone();
                raw["metadata"] = json!({"name":format!("item-{index}"),"uid":format!("uid-{index}")});
                if ty.namespaced {
                    raw["metadata"]["namespace"] = json!("apps");
                }
                raw
            }).collect::<Vec<_>>()});
            let rows = rows(ty, list.clone()).unwrap();
            for (row, (_, status, needs_attention)) in rows.iter().zip(&cases) {
                assert_eq!(row.status, *status, "{} {}", ty.kind, row.raw);
                assert_eq!(row.healthy(), !needs_attention, "{} {status}", ty.kind);
            }
            assert_eq!(
                rows.iter().filter(|row| !row.healthy()).count(),
                attention(&list),
                "{} list disagrees with its card",
                ty.kind
            );
        };
        let replicas = || {
            vec![
                (
                    json!({"spec":{"replicas":3},"status":{"readyReplicas":3}}),
                    "Ready",
                    false,
                ),
                (
                    json!({"spec":{"replicas":3},"status":{"readyReplicas":2}}),
                    "Degraded",
                    true,
                ),
                (json!({"spec":{"replicas":0}}), "Idle", false),
                (json!({"spec":{},"status":{}}), "Degraded", true),
            ]
        };
        check(
            &ty("apps", "statefulsets", "StatefulSet"),
            replicas(),
            &|v| metrics::statefulset_summary(v).unwrap().degraded,
        );
        check(&ty("apps", "replicasets", "ReplicaSet"), replicas(), &|v| {
            metrics::replicaset_summary(v).unwrap().degraded
        });
        check(
            &ty("apps", "daemonsets", "DaemonSet"),
            vec![
                (
                    json!({"status":{"desiredNumberScheduled":2,"numberReady":2}}),
                    "Ready",
                    false,
                ),
                (
                    json!({"status":{"desiredNumberScheduled":2,"numberReady":1}}),
                    "Degraded",
                    true,
                ),
                (
                    json!({"status":{"desiredNumberScheduled":0}}),
                    "Idle",
                    false,
                ),
            ],
            &|v| metrics::daemonset_summary(v).unwrap().degraded,
        );
        check(
            &ty("batch", "jobs", "Job"),
            vec![
                (json!({"status":{"active":1}}), "Active", false),
                (json!({"spec":{"suspend":true}}), "Suspended", false),
                (condition("Complete"), "Succeeded", false),
                (condition("Failed"), "Failed=True", true),
            ],
            &|v| metrics::job_summary(v).unwrap().failed,
        );
        let mut in_use = phase("Bound");
        in_use["status"]["conditions"] =
            json!([{"type":"Unused","status":"False","reason":"PodUsingPVC"}]);
        check(
            &ty("", "persistentvolumeclaims", "PersistentVolumeClaim"),
            vec![
                (in_use, "Bound", false),
                (phase("Pending"), "Pending", true),
                (phase("Lost"), "Lost", true),
                (json!({}), "Pending", true),
            ],
            &|v| {
                let claims = metrics::claim_summary(v).unwrap();
                claims.pending + claims.lost
            },
        );
        check(
            &ty("", "persistentvolumes", "PersistentVolume"),
            vec![
                (phase("Bound"), "Bound", false),
                (phase("Available"), "Available", false),
                (phase("Released"), "Released", false),
                (phase("Failed"), "Failed", true),
            ],
            &|v| metrics::volume_summary(v).unwrap().failed,
        );

        let sts = json!({"apiVersion":"apps/v1","kind":"StatefulSet","spec":{"replicas":3},"status":{"readyReplicas":2}});
        assert!(summary(&sts).starts_with("2/3 ready"));
        let deleting = json!({"apiVersion":"apps/v1","kind":"StatefulSet","metadata":{"deletionTimestamp":"2026-12-01T10:00:00Z"}});
        assert_eq!(status(&deleting), "Terminating");
        // A custom resource that reuses a built-in kind or phase is unaffected.
        let custom = rows(
            &ty("example.io", "jobs", "Job"),
            json!({"items":[{"metadata":{"name":"a","uid":"a","namespace":"apps"},"status":{"phase":"Released"}}]}),
        )
        .unwrap();
        assert_eq!(custom[0].status, "Released");
        assert!(!custom[0].healthy());
    }

    #[test]
    fn summarizes_nodepool_resources_and_generic_counts() {
        let pool = demo_rows(&demo_types().remove(0)).remove(0);
        assert_eq!(pool.status, "Ready");
        assert!(pool.summary.contains("resources: cpu=12"));
        assert!(pool.summary.contains("limits: cpu=100"));
        let generic = summary(&json!({
            "spec": {"completions": 4},
            "status": {"active": 1, "succeeded": 3, "capacity": {"storage": "10Gi"}}
        }));
        assert!(generic.contains("succeeded: 3"));
        assert!(generic.contains("capacity: storage=10Gi"));
        assert!(
            demo_rows(&demo_types().remove(1))[0]
                .status
                .starts_with("NotReady")
        );
    }
}
