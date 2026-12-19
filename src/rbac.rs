//! RBAC grant tracing, not an authorization decision. Only supplied user groups
//! are considered. Namespace-scoped grants never authorize non-resource URLs.

use std::collections::HashSet;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::Resource;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Subject {
    pub kind: String,
    pub name: String,
    pub namespace: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
}

fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 256 && !text.chars().any(char::is_control)
}

fn valid_namespace(namespace: &str) -> bool {
    !namespace.is_empty()
        && namespace.len() <= 63
        && namespace
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && namespace.as_bytes()[0].is_ascii_alphanumeric()
        && namespace.as_bytes()[namespace.len() - 1].is_ascii_alphanumeric()
}

impl Subject {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.kind.as_str(), "User" | "Group" | "ServiceAccount"),
            "Subject kind must be User, Group or ServiceAccount"
        );
        ensure!(
            valid_text(&self.name),
            "Subject name must contain 1–256 control-free bytes"
        );
        ensure!(
            self.groups.len() <= 128 && self.groups.iter().all(|g| valid_text(g)),
            "At most 128 control-free group names of 1–256 bytes are allowed"
        );
        if let Some(namespace) = &self.namespace {
            ensure!(valid_namespace(namespace), "Invalid subject namespace");
        }
        if self.kind == "ServiceAccount" {
            ensure!(
                self.namespace.is_some(),
                "ServiceAccount requires an explicit namespace"
            );
            ensure!(
                self.name.len() <= 253 && self.name.split('.').all(valid_namespace),
                "Invalid ServiceAccount name"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Inventory {
    pub subject: Subject,
    pub rows: Vec<Resource>,
    pub warnings: Vec<String>,
}

fn items<'a>(value: &'a Value, label: &str) -> Result<&'a [Value]> {
    ensure!(
        value.get("status").and_then(Value::as_str) != Some("Failure"),
        "{label} returned a Kubernetes error: {value}"
    );
    let values = value
        .get("items")
        .and_then(Value::as_array)
        .with_context(|| format!("{label} must be a Kubernetes List with an items array"))?;
    for item in values {
        ensure!(item.is_object(), "{label} item must be an object");
        ensure!(
            item.pointer("/metadata/name")
                .and_then(Value::as_str)
                .is_some_and(valid_text),
            "{label} item has no valid metadata.name"
        );
    }
    Ok(values)
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

fn warning(warnings: &mut Vec<String>, message: String) {
    if !warnings.contains(&message) {
        warnings.push(message);
    }
}

fn subject_matches(
    binding_subject: &Value,
    subject: &Subject,
    binding_namespace: Option<&str>,
) -> bool {
    let kind = text(binding_subject, "/kind");
    let name = text(binding_subject, "/name");
    if let Some(api_group) = text(binding_subject, "/apiGroup")
        && api_group
            != if kind == Some("ServiceAccount") {
                ""
            } else {
                "rbac.authorization.k8s.io"
            }
    {
        return false;
    }
    match kind {
        Some("User") => {
            let identity = if subject.kind == "ServiceAccount" {
                format!(
                    "system:serviceaccount:{}:{}",
                    subject.namespace.as_deref().unwrap_or(""),
                    subject.name
                )
            } else {
                subject.name.clone()
            };
            subject.kind != "Group" && name == Some(identity.as_str())
        }
        Some("Group") => {
            let Some(name) = name else { return false };
            (subject.kind == "Group" && name == subject.name)
                || (subject.kind != "Group" && subject.groups.iter().any(|group| group == name))
                || (subject.kind == "ServiceAccount"
                    && (name == "system:serviceaccounts"
                        || name == "system:authenticated"
                        || name
                            == format!(
                                "system:serviceaccounts:{}",
                                subject.namespace.as_deref().unwrap_or("")
                            )))
        }
        Some("ServiceAccount") => {
            subject.kind == "ServiceAccount"
                && name == Some(subject.name.as_str())
                && text(binding_subject, "/namespace").or(binding_namespace)
                    == subject.namespace.as_deref()
        }
        _ => false,
    }
}

// Selectors are checked before evaluation; malformed selectors must not select
// every role accidentally. Kubernetes ANDs requirements within each selector.
fn selector_matches(selector: &Value, role: &Value) -> Result<bool> {
    ensure!(
        selector.is_object(),
        "Aggregation selector must be an object"
    );
    ensure!(
        selector
            .as_object()
            .unwrap()
            .keys()
            .all(|key| matches!(key.as_str(), "matchLabels" | "matchExpressions")),
        "Unsupported aggregation selector field"
    );
    let labels = role.pointer("/metadata/labels").and_then(Value::as_object);
    let mut matches = true;
    if let Some(required) = selector.get("matchLabels") {
        let required = required
            .as_object()
            .context("matchLabels must be an object")?;
        for (key, expected) in required {
            ensure!(valid_label_key(key), "Invalid selector label key: {key}");
            let expected = expected
                .as_str()
                .context("Selector label value must be a string")?;
            ensure!(
                valid_label_value(expected),
                "Invalid selector label value: {expected}"
            );
            matches &= labels
                .and_then(|labels| labels.get(key))
                .and_then(Value::as_str)
                == Some(expected);
        }
    }
    if let Some(expressions) = selector.get("matchExpressions") {
        for expression in expressions
            .as_array()
            .context("matchExpressions must be an array")?
        {
            let key = text(expression, "/key").context("Selector expression has no key")?;
            ensure!(valid_label_key(key), "Invalid selector label key: {key}");
            let operator =
                text(expression, "/operator").context("Selector expression has no operator")?;
            let values = match expression.get("values") {
                None => Vec::new(),
                Some(value) => value
                    .as_array()
                    .context("Selector values must be an array")?
                    .iter()
                    .map(|value| {
                        let value = value.as_str().context("Selector value must be a string")?;
                        ensure!(valid_label_value(value), "Invalid selector label value");
                        Ok(value)
                    })
                    .collect::<Result<Vec<_>>>()?,
            };
            let actual = labels
                .and_then(|labels| labels.get(key))
                .and_then(Value::as_str);
            matches &= match operator {
                "In" => {
                    ensure!(!values.is_empty(), "In selector requires values");
                    actual.is_some_and(|value| values.contains(&value))
                }
                "NotIn" => {
                    ensure!(!values.is_empty(), "NotIn selector requires values");
                    actual.is_none_or(|value| !values.contains(&value))
                }
                "Exists" => {
                    ensure!(values.is_empty(), "Exists selector cannot have values");
                    actual.is_some()
                }
                "DoesNotExist" => {
                    ensure!(
                        values.is_empty(),
                        "DoesNotExist selector cannot have values"
                    );
                    actual.is_none()
                }
                _ => anyhow::bail!("Unsupported selector operator: {operator}"),
            };
        }
    }
    Ok(matches)
}

fn valid_label_value(value: &str) -> bool {
    value.is_empty()
        || (value.len() <= 63
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric())
}

fn valid_label_key(key: &str) -> bool {
    let parts: Vec<_> = key.split('/').collect();
    match parts.as_slice() {
        [name] => !name.is_empty() && valid_label_value(name),
        [prefix, name] => {
            !name.is_empty()
                && valid_label_value(name)
                && !prefix.is_empty()
                && prefix.len() <= 253
                && prefix.split('.').all(valid_namespace)
        }
        _ => false,
    }
}

fn policy_rules(role: &Value) -> Result<Vec<Value>> {
    let Some(rules) = role.get("rules").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let rules = rules.as_array().context("Role rules must be an array")?;
    for rule in rules {
        ensure!(rule.is_object(), "Policy rule must be an object");
        for key in [
            "apiGroups",
            "resources",
            "verbs",
            "resourceNames",
            "nonResourceURLs",
        ] {
            if let Some(value) = rule.get(key) {
                ensure!(
                    value
                        .as_array()
                        .is_some_and(|values| values.iter().all(Value::is_string)),
                    "Policy-rule {key} must be an array of strings"
                );
            }
        }
        ensure!(
            rule.get("verbs")
                .and_then(Value::as_array)
                .is_some_and(|values| !values.is_empty()),
            "Policy rule requires verbs"
        );
        if rule
            .get("resources")
            .and_then(Value::as_array)
            .is_some_and(|values| !values.is_empty())
        {
            ensure!(
                rule.get("apiGroups")
                    .and_then(Value::as_array)
                    .is_some_and(|values| !values.is_empty()),
                "Resource policy rule requires apiGroups"
            );
        }
        ensure!(
            rule.get("resources")
                .and_then(Value::as_array)
                .is_some_and(|values| !values.is_empty())
                || rule
                    .get("nonResourceURLs")
                    .and_then(Value::as_array)
                    .is_some_and(|values| !values.is_empty()),
            "Policy rule requires resources or nonResourceURLs"
        );
    }
    Ok(rules.clone())
}

fn resolve_rules(
    role: &Value,
    cluster_roles: &[Value],
    path: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<Vec<Value>> {
    let name = text(role, "/metadata/name").context("Role has no name")?;
    if path.iter().any(|ancestor| ancestor == name) {
        warning(
            warnings,
            format!(
                "ClusterRole aggregation cycle: {} -> {name}; cyclic branch ignored.",
                path.join(" -> ")
            ),
        );
        return Ok(Vec::new());
    }
    let Some(aggregation) = role.get("aggregationRule").filter(|value| !value.is_null()) else {
        return policy_rules(role);
    };
    let selectors = aggregation
        .get("clusterRoleSelectors")
        .and_then(Value::as_array)
        .context("aggregationRule must have a clusterRoleSelectors array")?;
    // Validate all selectors even when no candidate roles exist.
    for selector in selectors {
        if let Err(error) = selector_matches(selector, &json!({})) {
            warning(
                warnings,
                format!(
                    "ClusterRole {name} has an invalid aggregation selector: {error}; no aggregated grants inferred."
                ),
            );
            return Ok(Vec::new());
        }
    }
    path.push(name.to_owned());
    let mut rules = Vec::new();
    for candidate in cluster_roles {
        let selected = selectors.iter().try_fold(false, |selected, selector| {
            Ok::<_, anyhow::Error>(selected | selector_matches(selector, candidate)?)
        })?;
        if selected {
            rules.extend(resolve_rules(candidate, cluster_roles, path, warnings)?);
        }
    }
    path.pop();
    // The controller owns an aggregated role's `rules`; derive them from the
    // selectors rather than trusting potentially stale stored controller output.
    let mut seen = HashSet::new();
    rules.retain(|rule| seen.insert(rule.to_string()));
    Ok(rules)
}

fn summary(rules: &[Value]) -> String {
    fn join(rule: &Value, key: &str) -> String {
        rule[key]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default()
    }
    let snippets: Vec<_> = rules
        .iter()
        .take(3)
        .map(|rule| {
            let names = join(rule, "resourceNames");
            let urls = join(rule, "nonResourceURLs");
            format!(
                "{} [{}] {}{}{}",
                join(rule, "verbs"),
                join(rule, "apiGroups"),
                join(rule, "resources"),
                if names.is_empty() {
                    String::new()
                } else {
                    format!(" names={names}")
                },
                if urls.is_empty() {
                    String::new()
                } else {
                    format!(" URLs={urls}")
                }
            )
        })
        .collect();
    let text = format!(
        "{} rule(s) · {}{}",
        rules.len(),
        snippets.join("; "),
        if rules.len() > 3 { "; …" } else { "" }
    );
    let mut compact: String = text.chars().take(400).collect();
    if text.chars().count() > 400 {
        compact.push('…');
    }
    compact
}

/// One row per matching binding/role with complete `raw.effectiveRules`.
/// A namespace filter limits RoleBindings but preserves ClusterRoleBindings.
/// Aggregated roles are resolved from selectors, ignoring stale controller rules.
pub fn inventory(
    roles: &Value,
    cluster_roles: &Value,
    bindings: &Value,
    cluster_bindings: &Value,
    subject: &Subject,
    namespace: Option<&str>,
) -> Result<Inventory> {
    subject.validate()?;
    if let Some(namespace) = namespace {
        ensure!(valid_namespace(namespace), "Invalid namespace filter");
    }
    let roles = items(roles, "Roles")?;
    let cluster_roles = items(cluster_roles, "ClusterRoles")?;
    let bindings = items(bindings, "RoleBindings")?;
    let cluster_bindings = items(cluster_bindings, "ClusterRoleBindings")?;
    let mut warnings = vec![
        "This explorer shows RBAC grants, NOT full authorization; ABAC, webhooks, admission, and other authorizers are not evaluated.".into(),
        "Only supplied groups are considered for users; no unspecified user groups are inferred. ServiceAccounts additionally use their Kubernetes identity and known service-account/authenticated groups.".into(),
    ];
    let mut rows = Vec::new();
    for (cluster, binding) in bindings
        .iter()
        .map(|b| (false, b))
        .chain(cluster_bindings.iter().map(|b| (true, b)))
    {
        let binding_name = text(binding, "/metadata/name").unwrap();
        let binding_namespace = if cluster {
            None
        } else {
            let ns = text(binding, "/metadata/namespace")
                .context("RoleBinding requires metadata.namespace")?;
            ensure!(valid_namespace(ns), "Invalid RoleBinding namespace");
            Some(ns)
        };
        if !cluster && namespace.is_some_and(|ns| Some(ns) != binding_namespace) {
            continue;
        }
        let Some(subjects) = binding.get("subjects").filter(|value| !value.is_null()) else {
            continue;
        };
        let subjects = subjects
            .as_array()
            .context("Binding subjects must be an array")?;
        let matched: Vec<_> = subjects
            .iter()
            .filter(|s| subject_matches(s, subject, binding_namespace))
            .cloned()
            .collect();
        if matched.is_empty() {
            continue;
        }
        let role_kind = text(binding, "/roleRef/kind").context("Binding roleRef has no kind")?;
        let role_name = text(binding, "/roleRef/name").context("Binding roleRef has no name")?;
        if text(binding, "/roleRef/apiGroup") != Some("rbac.authorization.k8s.io")
            || !matches!(role_kind, "Role" | "ClusterRole")
            || (cluster && role_kind != "ClusterRole")
        {
            warning(
                &mut warnings,
                format!("Binding {binding_name} has an invalid roleRef; no grant inferred."),
            );
            continue;
        }
        let candidates = if role_kind == "Role" {
            roles
        } else {
            cluster_roles
        };
        let matching: Vec<_> = candidates
            .iter()
            .filter(|role| {
                text(role, "/metadata/name") == Some(role_name)
                    && (role_kind != "Role"
                        || text(role, "/metadata/namespace") == binding_namespace)
            })
            .collect();
        if matching.len() != 1 {
            warning(
                &mut warnings,
                format!(
                    "Binding {}/{binding_name} references {} {role_name}: {}; no grant inferred.",
                    binding_namespace.unwrap_or("cluster"),
                    role_kind,
                    if matching.is_empty() {
                        "referenced role is missing from inventory"
                    } else {
                        "referenced role is ambiguous"
                    }
                ),
            );
            continue;
        }
        let role = matching[0];
        let mut rules = if role_kind == "ClusterRole" {
            resolve_rules(role, cluster_roles, &mut Vec::new(), &mut warnings)?
        } else {
            policy_rules(role)?
        };
        if !cluster {
            let had_urls = rules
                .iter()
                .any(|rule| rule.get("nonResourceURLs").is_some());
            for rule in &mut rules {
                rule.as_object_mut().unwrap().remove("nonResourceURLs");
            }
            rules.retain(|rule| {
                rule.get("resources")
                    .and_then(Value::as_array)
                    .is_some_and(|r| !r.is_empty())
            });
            if had_urls {
                warning(
                    &mut warnings,
                    format!(
                        "RoleBinding {}/{binding_name} cannot grant non-resource URL access; URL rules remain in the source role, not effective namespace grants.",
                        binding_namespace.unwrap()
                    ),
                );
            }
        }
        if rules.is_empty() {
            warning(
                &mut warnings,
                format!(
                    "Binding {}/{binding_name} has no effective rules in its grant scope.",
                    binding_namespace.unwrap_or("cluster")
                ),
            );
            continue;
        }
        let binding_kind = if cluster {
            "ClusterRoleBinding"
        } else {
            "RoleBinding"
        };
        let identity = format!(
            "{binding_kind}:{}/{binding_name}->{role_kind}:{role_name}",
            binding_namespace.unwrap_or("cluster")
        );
        let uid = text(binding, "/metadata/uid")
            .map(|uid| format!("{uid}->{role_kind}:{role_name}"))
            .unwrap_or(identity);
        rows.push(Resource {
            name: format!("{binding_kind}/{binding_name} → {role_kind}/{role_name}"),
            namespace: binding_namespace.map(str::to_owned),
            uid,
            status: "Granted".into(),
            summary: summary(&rules),
            raw: json!({
                "binding": binding, "role": role,
                "scope": if cluster { json!({"kind":"Cluster", "namespace":null}) } else { json!({"kind":"Namespace", "namespace":binding_namespace}) },
                "effectiveRules": rules, "matchedSubjects": matched,
                "authorizationCaveat": "RBAC grants only, not a complete authorization decision."
            }),
        });
    }
    rows.sort_by_key(Resource::identity);
    Ok(Inventory {
        subject: subject.clone(),
        rows,
        warnings,
    })
}

pub fn demo(subject: &Subject, namespace: Option<&str>) -> Result<Inventory> {
    let roles = json!({"items":[{
        "kind":"Role", "metadata":{"name":"app-reader", "namespace":"default"},
        "rules":[{"apiGroups":[""],"resources":["pods","services"],"verbs":["get","list","watch"]}]
    }]});
    let cluster_roles = json!({"items":[{
        "kind":"ClusterRole", "metadata":{"name":"diagnostics"},
        "rules":[
            {"apiGroups":[""],"resources":["nodes"],"verbs":["get","list"]},
            {"nonResourceURLs":["/healthz"],"verbs":["get"]}
        ]
    }]});
    let subjects = json!([
        {"kind":"User","name":"alice"},
        {"kind":"Group","name":"developers"},
        {"kind":"ServiceAccount","name":"default","namespace":"default"}
    ]);
    let bindings = json!({"items":[{
        "kind":"RoleBinding", "metadata":{"name":"app-readers","namespace":"default","uid":"demo-app-readers"},
        "subjects":subjects,
        "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"Role","name":"app-reader"}
    }]});
    let cluster_bindings = json!({"items":[{
        "kind":"ClusterRoleBinding", "metadata":{"name":"diagnostics","uid":"demo-diagnostics"},
        "subjects":subjects,
        "roleRef":{"apiGroup":"rbac.authorization.k8s.io","kind":"ClusterRole","name":"diagnostics"}
    }]});
    inventory(
        &roles,
        &cluster_roles,
        &bindings,
        &cluster_bindings,
        subject,
        namespace,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn subject(kind: &str, name: &str) -> Subject {
        Subject {
            kind: kind.into(),
            name: name.into(),
            namespace: (kind == "ServiceAccount").then(|| "default".into()),
            groups: vec![],
        }
    }

    fn binding(
        name: &str,
        ns: Option<&str>,
        role_kind: &str,
        role: &str,
        subjects: Value,
    ) -> Value {
        json!({
            "metadata":{"name":name, "namespace":ns},
            "roleRef":{"apiGroup":"rbac.authorization.k8s.io", "kind":role_kind, "name":role},
            "subjects":subjects
        })
    }

    fn role(name: &str, ns: Option<&str>) -> Value {
        json!({"metadata":{"name":name,"namespace":ns}, "rules":[
            {"apiGroups":["apps"],"resources":["deployments"],"verbs":["get"],"resourceNames":["checkout"]},
            {"nonResourceURLs":["/healthz/*"],"verbs":["get"]}
        ]})
    }

    #[test]
    fn traces_users_groups_and_service_accounts() {
        for subject in [
            subject("User", "alice"),
            subject("Group", "developers"),
            subject("ServiceAccount", "default"),
        ] {
            assert_eq!(demo(&subject, None).unwrap().rows.len(), 2);
        }
        let mut user = subject("User", "bob");
        assert!(demo(&user, None).unwrap().rows.is_empty());
        user.groups.push("developers".into());
        assert_eq!(demo(&user, None).unwrap().rows.len(), 2);
        let sa = subject("ServiceAccount", "default");
        for matched in [
            json!({"kind":"User","name":"system:serviceaccount:default:default"}),
            json!({"kind":"Group","name":"system:serviceaccounts"}),
            json!({"kind":"Group","name":"system:serviceaccounts:default"}),
            json!({"kind":"Group","name":"system:authenticated"}),
            json!({"kind":"ServiceAccount","name":"default"}),
        ] {
            assert!(subject_matches(&matched, &sa, Some("default")));
        }
        assert!(!subject_matches(
            &json!({"kind":"ServiceAccount","name":"default"}),
            &sa,
            None
        ));
        assert!(!subject_matches(
            &json!({"kind":"Group","name":"system:authenticated"}),
            &user,
            None
        ));
        assert!(!subject_matches(
            &json!({"kind":"Group","name":"system:serviceaccounts:payments"}),
            &sa,
            None
        ));
    }

    #[test]
    fn preserves_restrictions_and_namespace_cluster_scope() {
        let empty = json!({"items":[]});
        let cluster_roles = json!({"items":[role("restricted", None)]});
        let subjects = json!([{"kind":"User","name":"alice"}]);
        let bindings = json!({"items":[
            binding("default-read", Some("default"), "ClusterRole", "restricted", subjects.clone()),
            binding("payments-read", Some("payments"), "ClusterRole", "restricted", subjects.clone())
        ]});
        let cluster_bindings =
            json!({"items":[binding("global", None, "ClusterRole", "restricted", subjects)]});
        let result = inventory(
            &empty,
            &cluster_roles,
            &bindings,
            &cluster_bindings,
            &subject("User", "alice"),
            Some("default"),
        )
        .unwrap();
        assert_eq!(result.rows.len(), 2);
        let cluster = result
            .rows
            .iter()
            .find(|row| row.namespace.is_none())
            .unwrap();
        assert_eq!(
            cluster.raw["effectiveRules"][0]["resourceNames"],
            json!(["checkout"])
        );
        assert_eq!(
            cluster.raw["effectiveRules"][1]["nonResourceURLs"],
            json!(["/healthz/*"])
        );
        let local = result
            .rows
            .iter()
            .find(|row| row.namespace.is_some())
            .unwrap();
        assert_eq!(local.raw["effectiveRules"].as_array().unwrap().len(), 1);
        assert_eq!(
            local.raw["effectiveRules"][0]["resourceNames"],
            json!(["checkout"])
        );
        assert_eq!(
            local.raw["role"]["rules"][1]["nonResourceURLs"],
            json!(["/healthz/*"])
        );
        assert_eq!(local.raw["scope"]["namespace"], "default");
        assert_eq!(
            result
                .rows
                .iter()
                .map(|row| &row.uid)
                .collect::<BTreeSet<_>>()
                .len(),
            2
        );
    }

    #[test]
    fn missing_and_wrong_namespace_roles_do_not_invent_grants() {
        let empty = json!({"items":[]});
        let roles = json!({"items":[role("reader", Some("payments"))]});
        let bindings = json!({"items":[binding("read", Some("default"), "Role", "reader", json!([{"kind":"User","name":"alice"}]))]});
        let result = inventory(
            &roles,
            &empty,
            &bindings,
            &empty,
            &subject("User", "alice"),
            None,
        )
        .unwrap();
        assert!(result.rows.is_empty());
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("missing"))
        );
        let mut valid_roles = roles;
        valid_roles["items"][0]["metadata"]["namespace"] = json!("default");
        assert_eq!(
            inventory(
                &valid_roles,
                &empty,
                &bindings,
                &empty,
                &subject("User", "alice"),
                None
            )
            .unwrap()
            .rows
            .len(),
            1
        );
    }

    #[test]
    fn aggregation_selectors_and_cycles_are_bounded_and_honest() {
        let empty = json!({"items":[]});
        let leaf = json!({"metadata":{"name":"leaf","labels":{"team":"dev","enabled":"yes"}}, "rules":[
            {"apiGroups":[""],"resources":["secrets"],"resourceNames":["one"],"verbs":["get"]}
        ]});
        let a = json!({"metadata":{"name":"a","labels":{"cycle":"b"}}, "aggregationRule":{"clusterRoleSelectors":[
            {"matchLabels":{"team":"dev"},"matchExpressions":[{"key":"enabled","operator":"In","values":["yes"]}]},
            {"matchLabels":{"cycle":"a"}}
        ]}, "rules":[{"apiGroups":["*"],"resources":["*"],"verbs":["*"]}]});
        let b = json!({"metadata":{"name":"b","labels":{"cycle":"a"}}, "aggregationRule":{"clusterRoleSelectors":[{"matchLabels":{"cycle":"b"}}]}});
        let cluster_roles = json!({"items":[a,b,leaf]});
        let bindings = json!({"items":[binding("aggregated", None, "ClusterRole", "a", json!([{"kind":"User","name":"alice"}]))]});
        let result = inventory(
            &empty,
            &cluster_roles,
            &empty,
            &bindings,
            &subject("User", "alice"),
            None,
        )
        .unwrap();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(
            result.rows[0].raw["effectiveRules"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            result.rows[0].raw["effectiveRules"][0]["resourceNames"],
            json!(["one"])
        );
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("cycle"))
        );
        let mut cycle_only = cluster_roles.clone();
        cycle_only["items"].as_array_mut().unwrap().pop();
        let result = inventory(
            &empty,
            &cycle_only,
            &empty,
            &bindings,
            &subject("User", "alice"),
            None,
        )
        .unwrap();
        assert!(result.rows.is_empty());
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("cycle"))
        );
        for (operator, values) in [
            ("NotIn", json!(["no"])),
            ("Exists", json!([])),
            ("DoesNotExist", json!([])),
        ] {
            let key = if operator == "DoesNotExist" {
                "absent"
            } else {
                "enabled"
            };
            assert!(
                selector_matches(
                    &json!({"matchExpressions":[{"key":key,"operator":operator,"values":values}]}),
                    &cluster_roles["items"][2]
                )
                .unwrap()
            );
        }
        let mut invalid = cluster_roles.clone();
        invalid["items"][0]["aggregationRule"]["clusterRoleSelectors"] =
            json!([{"matchExpressions":[{"key":"team","operator":"In","values":[]}]}]);
        let result = inventory(
            &empty,
            &invalid,
            &empty,
            &bindings,
            &subject("User", "alice"),
            None,
        )
        .unwrap();
        assert!(result.rows.is_empty());
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("invalid aggregation"))
        );
    }

    #[test]
    fn validates_input_and_keeps_cluster_grants_in_demo() {
        assert!(subject("ServiceAccount", "default").validate().is_ok());
        let mut sa = subject("ServiceAccount", "default");
        sa.namespace = None;
        assert!(sa.validate().is_err());
        sa.namespace = Some("BAD/namespace".into());
        assert!(sa.validate().is_err());
        assert!(subject("User", "alice\n").validate().is_err());
        assert!(subject("Unknown", "alice").validate().is_err());
        let result = demo(&subject("User", "alice"), Some("payments")).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert!(result.rows[0].namespace.is_none());
        assert!(
            result
                .warnings
                .iter()
                .any(|warning| warning.contains("NOT full authorization"))
        );
    }
}
