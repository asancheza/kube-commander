//! Validated mutation plans only: this module never runs kubectl or checks RBAC.

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{backend::Target, model::Resource};

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Scale { replicas: u32 },
    Suspend { suspend: bool },
    Trigger { job_name: String },
    Delete { kind: DeleteKind },
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeleteKind {
    Pod,
    Job,
    Namespace,
}

impl DeleteKind {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Pod => "Pod",
            Self::Job => "Job",
            Self::Namespace => "Namespace",
        }
    }
}

fn dns_name(name: &str, max_len: usize) -> bool {
    !name.is_empty()
        && name.len() <= max_len
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

fn expected_kind(change: &Change) -> &'static str {
    match change {
        Change::Scale { .. } => "Deployment",
        Change::Suspend { .. } | Change::Trigger { .. } => "CronJob",
        Change::Delete { kind } => kind.kind(),
    }
}

fn identity(value: &Value, resource: &Resource, kind: &str) -> Result<()> {
    ensure!(value["kind"].as_str() == Some(kind), "Expected {kind}");
    ensure!(
        value["metadata"]["name"].as_str() == Some(resource.name.as_str()),
        "Resource name changed or is missing"
    );
    ensure!(
        value["metadata"]["namespace"].as_str() == resource.namespace.as_deref(),
        "Resource namespace changed or is missing"
    );
    ensure!(
        value["metadata"]["uid"].as_str() == Some(resource.uid.as_str()),
        "Resource UID changed or is missing; refresh before retrying"
    );
    ensure!(
        value["metadata"]["deletionTimestamp"].is_null(),
        "Resource is being deleted"
    );
    Ok(())
}

fn validate<'a>(
    target: &Target,
    resource: &'a Resource,
    change: &Change,
) -> Result<Option<&'a str>> {
    ensure!(
        !target.context.trim().is_empty() && !target.context.chars().any(char::is_control),
        "An explicit context without control characters is required"
    );
    let namespace = if matches!(
        change,
        Change::Delete {
            kind: DeleteKind::Namespace
        }
    ) {
        ensure!(
            resource.namespace.is_none(),
            "Namespace deletion must be cluster-scoped"
        );
        ensure!(
            dns_name(&resource.name, 63) && !resource.name.contains('.'),
            "Invalid Namespace name"
        );
        None
    } else {
        let namespace = resource
            .namespace
            .as_deref()
            .context("Resource has no namespace")?;
        ensure!(
            dns_name(namespace, 63) && !namespace.contains('.'),
            "Invalid resource namespace"
        );
        Some(namespace)
    };
    ensure!(dns_name(&resource.name, 253), "Invalid resource name");
    ensure!(
        !resource.uid.trim().is_empty()
            && resource.uid != "-"
            && !resource.uid.chars().any(char::is_control),
        "Resource has no valid UID"
    );
    identity(&resource.raw, resource, expected_kind(change))?;
    if let Change::Trigger { job_name } = change {
        ensure!(
            dns_name(job_name, 63),
            "Invalid DNS Job name (maximum 63 bytes)"
        );
    }
    Ok(namespace)
}

fn resource_version(current: &Value) -> Result<&str> {
    current["metadata"]["resourceVersion"]
        .as_str()
        .filter(|version| !version.trim().is_empty() && !version.chars().any(char::is_control))
        .context("Current resourceVersion is required")
}

fn replicas(value: &Value) -> Result<u32> {
    let spec = value.get("spec").context("Deployment spec is missing")?;
    ensure!(spec.is_object(), "Deployment spec must be an object");
    match spec.get("replicas") {
        None => Ok(1),
        Some(value) => value
            .as_u64()
            .and_then(|replicas| u32::try_from(replicas).ok())
            .context("Current spec.replicas must be a nonnegative u32 integer"),
    }
}

/// Review the selected identity and intent, not live permissions or reconciliation state.
pub fn review(target: &Target, resource: &Resource, change: &Change) -> Result<String> {
    let namespace = validate(target, resource, change)?;
    let mut result = format!(
        "Context: {:?}\nNamespace: {}\n{}: {}\nUID: {:?}\n\n",
        target.context,
        namespace.unwrap_or("CLUSTER-SCOPED (selected namespace filter is ignored)"),
        expected_kind(change),
        resource.name,
        resource.uid
    );
    result.push_str(&format!(
        "Confirmation identity: {}\n\n",
        resource.identity()
    ));
    match change {
        Change::Scale { replicas: desired } => {
            let old = replicas(&resource.raw)?;
            result.push_str(&format!(
                "WARNING: HPA/KEDA autoscalers and GitOps/operators may override scaling. \
                 Prefer changing their source configuration; no external reconciliation can be ruled out.\n\
                 Scale replicas: {old} -> {desired}.\n\
                 Scaling down terminates pods and may reduce availability; zero stops all deployment replicas.\n\
                 The command requires the freshly read replica count and resourceVersion to still match.\n"
            ));
        }
        Change::Suspend { suspend } => {
            result.push_str(if *suspend {
                "Suspend future CronJob scheduling. Already running Jobs are not stopped.\n"
            } else {
                "Resume CronJob scheduling. Missed schedules may run immediately, subject to the CronJob policy.\n"
            });
            result.push_str(
                "The patch tests UID and resourceVersion before changing only spec.suspend.\n",
            );
        }
        Change::Trigger { job_name } => {
            result.push_str(&format!(
                "Create Job {job_name} from this CronJob's template, even if scheduling is suspended.\n\
                 This can duplicate work and does not enforce the CronJob concurrency policy.\n\
                 The create command cannot atomically pin the source UID/resourceVersion; \
                 its identity or template may change after validation. An existing Job name fails, not replaces.\n"
            ));
        }
        Change::Delete { kind } => {
            result.push_str("DELETE REQUEST: this cannot be undone by this tool.\n");
            result.push_str(match kind {
                DeleteKind::Pod => "Deletes this Pod using normal graceful termination. A controller may recreate it. Direct Pod deletion does NOT honor PodDisruptionBudgets; this is not an eviction/drain.\n",
                DeleteKind::Job => "Deletes this Job and requests background garbage collection of its owned Pods, including running Pods. A CronJob may create future Jobs. This is not a request to delete only completed history.\n",
                DeleteKind::Namespace => "DANGER: deletes the ENTIRE namespace and ALL namespaced resources inside it, including workloads, Secrets, and PVCs. PVC deletion may delete backing storage depending on reclaim policy. The UI filter does not limit this deletion.\n",
            });
            result.push_str("The server dry-run and real DELETE include UID/resourceVersion preconditions. No force, zero grace period, or finalizer removal. Acceptance is not completion; finalizers may keep the resource Terminating.\n");
        }
    }
    result.push_str(
        "\nWARNING: GitOps/operators or other controllers may revert or supersede this change; \
         absence of management metadata cannot guarantee no external reconciliation.\n\
         This is a command plan, not an RBAC check or permission guarantee. \
         API admission/authorization may reject it; acceptance does not mean work has completed.\n",
    );
    if let Some(owners) = resource.raw.pointer("/metadata/ownerReferences") {
        result.push_str(&format!("Owner references: {owners}\n"));
    }
    if let Some(annotations) = resource
        .raw
        .pointer("/metadata/annotations")
        .and_then(Value::as_object)
    {
        for (key, value) in annotations {
            if key.starts_with("argocd.argoproj.io/")
                || key.starts_with("fluxcd.io/")
                || key.contains("toolkit.fluxcd.io/")
                || key.starts_with("meta.helm.sh/")
                || key.to_ascii_lowercase().contains("tracking")
            {
                result.push_str(&format!("Management annotation {:?}: {value}\n", key));
            }
        }
    }
    Ok(result)
}

/// Build argv for direct process execution (never a shell), scoped to the row's namespace.
///
/// `current` must be a fresh read from the same explicit context and namespace.
/// Triggering a Job has no atomic source-object precondition in kubectl.
pub fn args(
    target: &Target,
    resource: &Resource,
    current: &Value,
    change: &Change,
) -> Result<Vec<String>> {
    let namespace = validate(target, resource, change)?;
    identity(current, resource, expected_kind(change))?;
    let mut args = vec![format!("--context={}", target.context)];
    if let Some(namespace) = namespace {
        args.push(format!("--namespace={namespace}"));
    }
    match change {
        Change::Scale { replicas: desired } => {
            let old = replicas(current)?;
            ensure!(
                old == replicas(&resource.raw)?,
                "Replica count changed since review; refresh before retrying"
            );
            let version = resource_version(current)?;
            args.extend([
                "scale".into(),
                "deployment".into(),
                resource.name.clone(),
                format!("--replicas={desired}"),
                format!("--current-replicas={old}"),
                format!("--resource-version={version}"),
            ]);
        }
        Change::Suspend { suspend } => {
            ensure!(
                current["spec"].is_object(),
                "CronJob spec must be an object"
            );
            if let Some(value) = current["spec"].get("suspend") {
                ensure!(value.is_boolean(), "Current spec.suspend must be a boolean");
            }
            let version = resource_version(current)?;
            let patch = json!([
                {"op":"test","path":"/metadata/uid","value":resource.uid},
                {"op":"test","path":"/metadata/resourceVersion","value":version},
                {"op":"add","path":"/spec/suspend","value":suspend}
            ]);
            args.extend([
                "patch".into(),
                "cronjob".into(),
                resource.name.clone(),
                "--type=json".into(),
                format!("--patch={patch}"),
            ]);
        }
        Change::Trigger { job_name } => args.extend([
            "create".into(),
            "job".into(),
            job_name.clone(),
            format!("--from=cronjob/{}", resource.name),
        ]),
        Change::Delete { .. } => {
            anyhow::bail!("Deletion requires a preconditioned DeleteOptions body")
        }
    }
    Ok(args)
}

pub fn deletion(
    target: &Target,
    resource: &Resource,
    current: &Value,
    kind: DeleteKind,
) -> Result<(Vec<String>, Value)> {
    let namespace = validate(target, resource, &Change::Delete { kind })?;
    identity(current, resource, kind.kind())?;
    let version = resource_version(current)?;
    let path = match kind {
        DeleteKind::Pod => format!(
            "/api/v1/namespaces/{}/pods/{}",
            namespace.context("Missing namespace")?,
            resource.name
        ),
        DeleteKind::Job => format!(
            "/apis/batch/v1/namespaces/{}/jobs/{}",
            namespace.context("Missing namespace")?,
            resource.name
        ),
        DeleteKind::Namespace => format!("/api/v1/namespaces/{}", resource.name),
    };
    Ok((
        vec![
            format!("--context={}", target.context),
            "--request-timeout=15s".into(),
            "delete".into(),
            format!("--raw={path}"),
        ],
        json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":resource.uid,"resourceVersion":version},"propagationPolicy":"Background"}),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_pins_uid_and_version_and_never_uses_force_or_ambiguous_scope() {
        for kind in [DeleteKind::Pod, DeleteKind::Job, DeleteKind::Namespace] {
            let (target, mut resource) = fixture(kind.kind());
            if matches!(kind, DeleteKind::Namespace) {
                resource.namespace = None;
                resource.raw["metadata"]
                    .as_object_mut()
                    .unwrap()
                    .remove("namespace");
            }
            let (args, options) = deletion(&target, &resource, &resource.raw, kind).unwrap();
            assert_eq!(
                options["preconditions"],
                json!({"uid":"original-uid","resourceVersion":"10"})
            );
            assert_eq!(options["propagationPolicy"], "Background");
            assert!(options.get("gracePeriodSeconds").is_none());
            assert!(options.get("dryRun").is_none());
            assert!(!args.iter().any(|arg| arg.contains("--force")
                || arg.contains("--all")
                || arg.contains("--namespace=")));
            let path = args.iter().find(|arg| arg.starts_with("--raw=")).unwrap();
            if matches!(kind, DeleteKind::Namespace) {
                assert_eq!(path, "--raw=/api/v1/namespaces/worker");
                assert!(
                    review(&target, &resource, &Change::Delete { kind })
                        .unwrap()
                        .contains("ALL namespaced resources")
                );
            } else {
                assert!(path.contains("/namespaces/payments/"));
            }
            let mut replaced = resource.raw.clone();
            replaced["metadata"]["uid"] = json!("replacement");
            assert!(deletion(&target, &resource, &replaced, kind).is_err());
            replaced = resource.raw.clone();
            replaced["metadata"]
                .as_object_mut()
                .unwrap()
                .remove("resourceVersion");
            assert!(deletion(&target, &resource, &replaced, kind).is_err());
        }
    }

    fn fixture(kind: &str) -> (Target, Resource) {
        (
            Target {
                context: "production".into(),
                namespace: Some("wrong-namespace".into()),
            },
            Resource {
                name: "worker".into(),
                namespace: Some("payments".into()),
                uid: "original-uid".into(),
                status: String::new(),
                summary: String::new(),
                raw: json!({
                    "kind":kind,
                    "metadata":{"name":"worker","namespace":"payments","uid":"original-uid","resourceVersion":"10","deletionTimestamp":null},
                    "spec":{}
                }),
            },
        )
    }

    #[test]
    fn scale_pins_scope_and_fresh_preconditions_without_an_arbitrary_cap() {
        let (target, mut resource) = fixture("Deployment");
        resource.raw["spec"]["replicas"] = json!(4);
        let mut current = resource.raw.clone();
        current["spec"]["replicas"] = json!(4);
        current["metadata"]["resourceVersion"] = json!("11");
        assert_eq!(
            args(
                &target,
                &resource,
                &current,
                &Change::Scale { replicas: u32::MAX }
            )
            .unwrap(),
            [
                "--context=production",
                "--namespace=payments",
                "scale",
                "deployment",
                "worker",
                "--replicas=4294967295",
                "--current-replicas=4",
                "--resource-version=11"
            ]
        );
        let (_, default_resource) = fixture("Deployment");
        let default = args(
            &target,
            &default_resource,
            &default_resource.raw,
            &Change::Scale { replicas: 0 },
        )
        .unwrap();
        assert!(default.iter().any(|arg| arg == "--current-replicas=1"));
        let mut changed = resource.raw.clone();
        changed["spec"]["replicas"] = json!(5);
        assert!(
            args(&target, &resource, &changed, &Change::Scale { replicas: 6 })
                .unwrap_err()
                .to_string()
                .contains("changed since review")
        );
    }

    #[test]
    fn scale_rejects_malformed_counts_and_missing_versions() {
        let (target, resource) = fixture("Deployment");
        let change = Change::Scale { replicas: 2 };
        for value in [
            json!(null),
            json!(-1),
            json!(1.5),
            json!("2"),
            json!(4294967296u64),
            json!(true),
        ] {
            let mut current = resource.raw.clone();
            current["spec"]["replicas"] = value;
            assert!(args(&target, &resource, &current, &change).is_err());
        }
        for value in [json!(null), json!(""), json!(10)] {
            let mut current = resource.raw.clone();
            current["metadata"]["resourceVersion"] = value;
            assert!(args(&target, &resource, &current, &change).is_err());
        }
    }

    #[test]
    fn suspend_patch_tests_identity_and_version_before_add_for_missing_or_existing_field() {
        let (target, resource) = fixture("CronJob");
        for old in [None, Some(true), Some(false)] {
            for suspend in [true, false] {
                let mut current = resource.raw.clone();
                if let Some(old) = old {
                    current["spec"]["suspend"] = json!(old);
                }
                current["metadata"]["resourceVersion"] = json!("new-version");
                let planned =
                    args(&target, &resource, &current, &Change::Suspend { suspend }).unwrap();
                assert_eq!(
                    &planned[..5],
                    [
                        "--context=production",
                        "--namespace=payments",
                        "patch",
                        "cronjob",
                        "worker"
                    ]
                );
                let patch: Value =
                    serde_json::from_str(planned.last().unwrap().strip_prefix("--patch=").unwrap())
                        .unwrap();
                assert_eq!(
                    patch,
                    json!([
                        {"op":"test","path":"/metadata/uid","value":"original-uid"},
                        {"op":"test","path":"/metadata/resourceVersion","value":"new-version"},
                        {"op":"add","path":"/spec/suspend","value":suspend}
                    ])
                );
            }
        }
    }

    #[test]
    fn trigger_only_creates_a_namespaced_job() {
        let (mut target, resource) = fixture("CronJob");
        target.namespace = None;
        assert_eq!(
            args(
                &target,
                &resource,
                &resource.raw,
                &Change::Trigger {
                    job_name: "manual-2026".into()
                }
            )
            .unwrap(),
            [
                "--context=production",
                "--namespace=payments",
                "create",
                "job",
                "manual-2026",
                "--from=cronjob/worker"
            ]
        );
    }

    #[test]
    fn rejects_job_name_injection_and_invalid_dns_names() {
        let (target, resource) = fixture("CronJob");
        for name in [
            "",
            "-bad",
            "job --force",
            "$(touch owned)",
            "job;true",
            "job\nnext",
            "job/name",
            "UPPER",
            ".job",
            "job.",
            "a..b",
            "job_name",
            &"x".repeat(64),
        ] {
            let change = Change::Trigger {
                job_name: name.into(),
            };
            assert!(review(&target, &resource, &change).is_err(), "{name:?}");
            assert!(
                args(&target, &resource, &resource.raw, &change).is_err(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn rejects_wrong_kinds_changed_identity_and_deletion_for_every_operation() {
        for (kind, change) in [
            ("Deployment", Change::Scale { replicas: 2 }),
            ("CronJob", Change::Suspend { suspend: true }),
            (
                "CronJob",
                Change::Trigger {
                    job_name: "manual".into(),
                },
            ),
        ] {
            let (target, resource) = fixture(kind);
            for (pointer, value) in [
                ("/kind", json!("Job")),
                ("/metadata/name", json!("other")),
                ("/metadata/namespace", json!("other")),
                ("/metadata/uid", json!("recreated-uid")),
                ("/metadata/deletionTimestamp", json!("2026-01-01T00:00:00Z")),
            ] {
                let mut current = resource.raw.clone();
                *current
                    .pointer_mut(pointer)
                    .unwrap_or_else(|| panic!("missing {pointer}")) = value.clone();
                assert!(args(&target, &resource, &current, &change).is_err());
                let mut selected = resource.clone();
                selected.raw = current;
                assert!(review(&target, &selected, &change).is_err());
            }
        }
    }

    #[test]
    fn requires_explicit_context_and_resource_namespace() {
        let (mut target, mut resource) = fixture("Deployment");
        let change = Change::Scale { replicas: 2 };
        target.context.clear();
        assert!(review(&target, &resource, &change).is_err());
        target.context = "production".into();
        resource.namespace = None;
        assert!(args(&target, &resource, &resource.raw, &change).is_err());
    }

    #[test]
    fn context_is_a_single_literal_argument_never_shell_interpolated() {
        let (mut target, resource) = fixture("Deployment");
        target.context = "$(touch owned); echo nope".into();
        let planned = args(
            &target,
            &resource,
            &resource.raw,
            &Change::Scale { replicas: 1 },
        )
        .unwrap();
        assert_eq!(planned[0], "--context=$(touch owned); echo nope");
        assert_eq!(planned.len(), 8);
    }

    #[test]
    fn review_warns_about_reconciliation_and_does_not_claim_rbac_checks() {
        let (target, mut resource) = fixture("Deployment");
        resource.raw["metadata"]["ownerReferences"] = json!([{"kind":"Operator","name":"manager"}]);
        resource.raw["metadata"]["annotations"] =
            json!({"argocd.argoproj.io/tracking-id":"source"});
        let text = review(&target, &resource, &Change::Scale { replicas: 0 }).unwrap();
        for warning in [
            "HPA/KEDA",
            "GitOps",
            "Operator",
            "tracking-id",
            "no external reconciliation",
            "not an RBAC check",
        ] {
            assert!(text.contains(warning), "{warning}");
        }
    }
}
