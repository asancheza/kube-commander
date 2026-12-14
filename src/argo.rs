use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::model::{Resource, clean};

pub const API: &str = "/apis/argoproj.io/v1alpha1";
pub const TYPES: [(&str, &str); 3] = [
    ("applications", "Application"),
    ("applicationsets", "ApplicationSet"),
    ("workflows", "Workflow"),
];

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    Loading { count: usize },
    Available { count: usize },
    NotServed,
    Unavailable { reason: String, loaded: usize },
}

#[derive(Clone, Debug, Serialize)]
pub struct Source {
    pub resource: String,
    #[serde(flatten)]
    pub state: State,
}

impl Source {
    pub fn summary(&self) -> String {
        let value = match &self.state {
            State::Loading { count: 0 } => "pending".into(),
            State::Loading { count } => format!("{count}+ loading"),
            State::Available { count } => count.to_string(),
            State::NotServed => "not served".into(),
            State::Unavailable { loaded, .. } => format!("ERROR ({loaded} loaded)"),
        };
        format!("{}: {value}", self.resource)
    }
}

#[derive(Serialize)]
pub struct Inventory {
    pub rows: Vec<Resource>,
    pub sources: Vec<Source>,
}

impl Inventory {
    pub fn partial(&self) -> bool {
        self.sources.iter().any(|source| {
            matches!(
                source.state,
                State::Unavailable { .. } | State::Loading { .. }
            )
        })
    }
}

pub fn report(sources: &[Source]) -> String {
    let mut lines = vec![
        "Discovery and reads use only the selected context and namespace scope.".into(),
        "Argo CD Applications report sync and health. ApplicationSets report controller conditions, not application sync. Workflows belong to Argo Workflows, independently of Argo CD.".into(),
        String::new(),
    ];
    for source in sources {
        lines.push(source.summary());
        if let State::Unavailable { reason, .. } = &source.state {
            lines.push(clean(reason));
        }
    }
    lines.join("\n")
}

pub fn normalize(kind: &str, mut list: Value) -> Result<Vec<Resource>> {
    for item in list["items"]
        .as_array_mut()
        .context("Argo list has no items")?
    {
        anyhow::ensure!(item.is_object(), "Argo list contains a non-object item");
        item["kind"] = json!(kind);
        item["apiVersion"] = json!("argoproj.io/v1alpha1");
    }
    crate::model::resources(crate::model::Kind::Argo, list)
}

pub fn resource_name(resource: &Resource) -> Result<&'static str> {
    match resource.raw["kind"].as_str() {
        Some("Application") => Ok("applications.argoproj.io"),
        Some("ApplicationSet") => Ok("applicationsets.argoproj.io"),
        Some("Workflow") => Ok("workflows.argoproj.io"),
        _ => anyhow::bail!("Unknown Argo resource type"),
    }
}

pub fn describe(raw: &Value) -> Result<(String, String)> {
    let read = |path| {
        raw.pointer(path)
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
    };
    let kind = raw["kind"].as_str().context("Argo resource has no kind")?;
    let (status, detail) = match kind {
        "Application" => (
            format!(
                "{} / {}",
                read("/status/sync/status"),
                read("/status/health/status")
            ),
            format!(
                "project {} · destination {}",
                read("/spec/project"),
                read("/spec/destination/name")
            ),
        ),
        "ApplicationSet" => {
            let condition = |name| {
                raw["status"]["conditions"]
                    .as_array()
                    .and_then(|conditions| {
                        conditions
                            .iter()
                            .find(|condition| condition["type"] == name)
                    })
                    .and_then(|condition| condition["status"].as_str())
            };
            let status = if condition("ErrorOccurred") == Some("True") {
                "Error"
            } else {
                match condition("ResourcesUpToDate") {
                    Some("True") => "UpToDate",
                    Some("False") => "NotUpToDate",
                    _ => "Unknown",
                }
            };
            (
                status.into(),
                "controller conditions · application sync is separate".into(),
            )
        }
        "Workflow" => (
            read("/status/phase").into(),
            format!(
                "template {} · {}",
                read("/spec/workflowTemplateRef/name"),
                read("/status/message")
            ),
        ),
        _ => anyhow::bail!("Unsupported Argo kind: {kind}"),
    };
    Ok((
        clean(&status),
        format!(
            "{kind} · {}",
            clean(&detail).chars().take(180).collect::<String>()
        ),
    ))
}

pub fn demo_items() -> Vec<Value> {
    vec![
        json!({"apiVersion":"argoproj.io/v1alpha1","kind":"Application","metadata":{"name":"platform","namespace":"argocd","uid":"demo-argo-app-1"},"spec":{"project":"default","destination":{"name":"demo-europe","namespace":"platform"}},"status":{"sync":{"status":"Synced","revision":"demo-revision"},"health":{"status":"Healthy"}}}),
        json!({"apiVersion":"argoproj.io/v1alpha1","kind":"Application","metadata":{"name":"payments","namespace":"argocd","uid":"demo-argo-app-2"},"spec":{"project":"default","destination":{"name":"demo-europe","namespace":"payments"}},"status":{"sync":{"status":"OutOfSync"},"health":{"status":"Degraded"}}}),
        json!({"apiVersion":"argoproj.io/v1alpha1","kind":"ApplicationSet","metadata":{"name":"regional-services","namespace":"argocd","uid":"demo-argo-set-1"},"status":{"conditions":[{"type":"ErrorOccurred","status":"False"},{"type":"ResourcesUpToDate","status":"True"}]}}),
        json!({"apiVersion":"argoproj.io/v1alpha1","kind":"Workflow","metadata":{"name":"maintenance-example","namespace":"workflows","uid":"demo-argo-workflow-1"},"spec":{"workflowTemplateRef":{"name":"maintenance"}},"status":{"phase":"Failed","startedAt":"2026-12-01T10:00:00Z","finishedAt":"2026-12-01T10:02:00Z","message":"Synthetic step failure","nodes":{"step-1":{"displayName":"inspect","phase":"Succeeded"},"step-2":{"displayName":"verify","phase":"Failed","message":"Synthetic failure"}}}}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_health_and_applicationset_conditions_are_distinct() {
        assert_eq!(describe(&json!({"kind":"Application","status":{"sync":{"status":"Synced"},"health":{"status":"Degraded"}}})).unwrap().0,"Synced / Degraded");
        assert_eq!(
            describe(&json!({"kind":"ApplicationSet"})).unwrap().0,
            "Unknown"
        );
        assert_eq!(describe(&json!({"kind":"ApplicationSet","status":{"conditions":[{"type":"ResourcesUpToDate","status":"True"},{"type":"ErrorOccurred","status":"True"}]}})).unwrap().0,"Error");
        assert_eq!(
            describe(&json!({"kind":"Workflow","status":{"phase":"Failed"}}))
                .unwrap()
                .0,
            "Failed"
        );
    }
}
