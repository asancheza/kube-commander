use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent};
use serde_json::Value;

use crate::{backend::Target, model::Resource};

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Utility { image: String },
    Exec { container: String, shell: String },
    Forward { local: u16, remote: u16 },
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub target: Target,
    pub resource_type: String,
    pub name: String,
    pub uid: Option<String>,
    pub operation: Operation,
}

fn dns_name(value: &str, namespace: bool) -> bool {
    !value.is_empty()
        && value.len() <= if namespace { 63 } else { 253 }
        && (!namespace || !value.contains('.'))
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && label.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
}

impl Plan {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.target.context.is_empty(),
            "An explicit context is required"
        );
        ensure!(
            self.target
                .namespace
                .as_deref()
                .is_some_and(|ns| dns_name(ns, true)),
            "An explicit, valid namespace is required"
        );
        ensure!(
            matches!(self.resource_type.as_str(), "pod" | "service"),
            "Choose pod/NAME or service/NAME"
        );
        ensure!(dns_name(&self.name, false), "Invalid resource name");
        match &self.operation {
            Operation::Utility { image } => {
                ensure!(
                    self.resource_type == "pod" && self.uid.is_none(),
                    "Utility requires a new pod"
                );
                ensure!(
                    dns_name(&self.name, true),
                    "Utility pod name must be a DNS label of at most 63 characters"
                );
                ensure!(
                    !image.is_empty()
                        && image.len() <= 253
                        && !image.starts_with('-')
                        && image
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-:@".contains(&byte)),
                    "Enter a container image reference without spaces or options"
                );
            }
            Operation::Exec { container, shell } => {
                ensure!(self.resource_type == "pod", "Exec requires a pod");
                ensure!(dns_name(container, true), "Invalid container name");
                ensure!(
                    matches!(shell.as_str(), "/bin/sh" | "/bin/bash"),
                    "Choose /bin/sh or /bin/bash"
                );
                ensure!(
                    self.uid.as_ref().is_some_and(|uid| !uid.is_empty()),
                    "Refresh and select a pod before exec"
                );
            }
            Operation::Forward { local, remote } => {
                ensure!(
                    *local > 0 && *remote > 0,
                    "Ports must be between 1 and 65535"
                );
            }
        }
        Ok(())
    }

    pub fn verify(&self, current: &Value) -> Result<()> {
        self.validate()?;
        ensure!(
            !matches!(self.operation, Operation::Utility { .. }),
            "Utility creates a new pod, not an existing resource session"
        );
        let expected_kind = if self.resource_type == "pod" {
            "Pod"
        } else {
            "Service"
        };
        ensure!(
            current["kind"] == expected_kind
                && current["metadata"]["name"] == self.name
                && current["metadata"]["namespace"].as_str() == self.target.namespace.as_deref(),
            "The API returned a different resource"
        );
        if let Some(uid) = &self.uid {
            ensure!(
                current["metadata"]["uid"].as_str() == Some(uid),
                "Resource was replaced; refresh and retry"
            );
        }
        ensure!(
            current["metadata"]["deletionTimestamp"].is_null(),
            "Resource is terminating"
        );
        match &self.operation {
            Operation::Exec { container, .. } => {
                ensure!(
                    container_names(current).contains(container),
                    "Container no longer exists; refresh and retry"
                );
                let running = [
                    "containerStatuses",
                    "initContainerStatuses",
                    "ephemeralContainerStatuses",
                ]
                .iter()
                .flat_map(|key| current["status"][key].as_array().into_iter().flatten())
                .any(|status| {
                    status["name"] == *container && status["state"]["running"].is_object()
                });
                ensure!(
                    running,
                    "Selected container is not running; inspect its status or logs"
                );
            }
            Operation::Forward { remote, .. } if self.resource_type == "service" => {
                ensure!(
                    current["spec"]["selector"]
                        .as_object()
                        .is_some_and(|selector| !selector.is_empty()),
                    "kubectl port-forward requires a Service with a pod selector"
                );
                ensure!(
                    current["spec"]["ports"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|port| port["port"].as_u64() == Some(u64::from(*remote))
                            && port["protocol"].as_str().unwrap_or("TCP") == "TCP"),
                    "Choose a TCP Service port (spec.ports[].port), not its targetPort"
                );
            }
            _ => {}
        }
        Ok(())
    }

    pub fn args(&self) -> Result<Vec<String>> {
        self.validate()?;
        let mut args = vec![
            format!("--context={}", self.target.context),
            format!(
                "--namespace={}",
                self.target
                    .namespace
                    .as_deref()
                    .context("Missing namespace")?
            ),
        ];
        let resource = format!("{}/{}", self.resource_type, self.name);
        match &self.operation {
            Operation::Utility { image } => args.extend([
                "run".into(),
                self.name.clone(),
                format!("--image={image}"),
                "--restart=Never".into(),
                "--rm".into(),
                "--stdin".into(),
                "--tty".into(),
                "--pod-running-timeout=60s".into(),
                "--labels=app.kubernetes.io/managed-by=kube-commander".into(),
                format!(
                    "--overrides={}",
                    serde_json::json!({"apiVersion":"v1","kind":"Pod","spec":{
                        "automountServiceAccountToken":false,
                        "activeDeadlineSeconds":3600,
                        "securityContext":{"seccompProfile":{"type":"RuntimeDefault"}},
                        "containers":[{
                            "name":self.name,
                            "image":image,
                            "stdin":true,
                            "tty":true,
                            "command":["/bin/sh","-i"],
                            "securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
                            "resources":{
                                "requests":{"cpu":"10m","memory":"16Mi"},
                                "limits":{"cpu":"250m","memory":"128Mi"}
                            }
                        }]
                    }})
                ),
                "--command".into(),
                "--".into(),
                "/bin/sh".into(),
                "-i".into(),
            ]),
            Operation::Exec { container, shell } => args.extend([
                "exec".into(),
                "--stdin".into(),
                "--tty".into(),
                resource,
                format!("--container={container}"),
                "--".into(),
                shell.clone(),
                "-i".into(),
            ]),
            Operation::Forward { local, remote } => args.extend([
                "port-forward".into(),
                "--address=127.0.0.1".into(),
                "--pod-running-timeout=15s".into(),
                resource,
                format!("{local}:{remote}"),
            ]),
        }
        Ok(args)
    }

    pub fn label(&self) -> &'static str {
        match self.operation {
            Operation::Utility { .. } => "UTILITY",
            Operation::Exec { .. } => "EXEC",
            Operation::Forward { .. } => "FORWARD",
        }
    }

    pub fn title(&self) -> String {
        let endpoint = match &self.operation {
            Operation::Utility { image } => {
                format!("{image} /bin/sh · exit removes pod; interrupted cleanup may leave it")
            }
            Operation::Exec { container, shell } => format!("{container} {shell}"),
            Operation::Forward { local, remote } => format!("127.0.0.1:{local} -> {remote}"),
        };
        format!(
            "{} {} · {}/{}/{} · {endpoint}",
            self.label(),
            self.target.context,
            self.target.namespace.as_deref().unwrap_or("?"),
            self.resource_type,
            self.name
        )
    }
}

fn container_names(raw: &Value) -> Vec<String> {
    ["containers", "initContainers", "ephemeralContainers"]
        .iter()
        .flat_map(|key| raw["spec"][key].as_array().into_iter().flatten())
        .filter_map(|container| container["name"].as_str().map(str::to_owned))
        .collect()
}

pub struct Field {
    pub label: &'static str,
    pub value: String,
    choices: Vec<String>,
}

impl Field {
    fn text(label: &'static str, value: String) -> Self {
        Self {
            label,
            value,
            choices: vec![],
        }
    }

    fn choice(label: &'static str, choices: Vec<String>) -> Result<Self> {
        Ok(Self {
            label,
            value: choices.first().context("No containers available")?.clone(),
            choices,
        })
    }

    pub fn hint(&self) -> &'static str {
        match self.choices.len() {
            0 => "type to edit",
            1 => "fixed",
            _ => "Left/Right to choose",
        }
    }
}

pub struct Editor {
    pub context: String,
    pub fields: Vec<Field>,
    pub selected: usize,
    pub error: String,
    mode: Mode,
    original: Option<(String, String, String)>,
}

enum Mode {
    Exec,
    Forward,
    Utility,
}

impl Editor {
    pub fn new(target: &Target, pod: Option<&Resource>, exec: bool) -> Result<Self> {
        ensure!(!target.context.is_empty(), "Select a context first");
        ensure!(!exec || pod.is_some(), "Select a pod before exec");
        let namespace = pod
            .and_then(|pod| pod.namespace.clone())
            .or_else(|| target.namespace.clone())
            .unwrap_or_else(|| "default".into());
        let resource = pod.map_or_else(|| "service/".into(), |pod| format!("pod/{}", pod.name));
        let original = pod.map(|pod| (namespace.clone(), resource.clone(), pod.uid.clone()));
        let fields = if exec {
            let pod = pod.context("Select a pod")?;
            vec![
                Field::choice("Namespace", vec![namespace])?,
                Field::choice("Target", vec![resource])?,
                Field::choice("Container", container_names(&pod.raw))?,
                Field::choice("Shell", vec!["/bin/sh".into(), "/bin/bash".into()])?,
            ]
        } else {
            let remote = pod
                .and_then(|pod| pod.raw.pointer("/spec/containers/0/ports/0/containerPort"))
                .and_then(Value::as_u64)
                .filter(|port| (1..=65535).contains(port))
                .unwrap_or(80);
            vec![
                Field::text("Namespace", namespace),
                Field::text("Target (pod/NAME or service/NAME)", resource),
                Field::text("Local TCP port", "8080".into()),
                Field::text(
                    "Remote TCP port (Service: port, not targetPort)",
                    remote.to_string(),
                ),
            ]
        };
        Ok(Self {
            context: target.context.clone(),
            fields,
            selected: if exec { 2 } else { 1 },
            error: String::new(),
            mode: if exec { Mode::Exec } else { Mode::Forward },
            original,
        })
    }

    pub fn utility(target: &Target) -> Result<Self> {
        ensure!(!target.context.is_empty(), "Select a context first");
        Ok(Self {
            context: target.context.clone(),
            fields: vec![
                Field::text(
                    "Namespace",
                    target.namespace.clone().unwrap_or_else(|| "default".into()),
                ),
                Field::text("New pod name", format!("utility-{}", rand::random::<u32>())),
                Field::text(
                    "Image (F2: BusyBox / Netshoot presets)",
                    "busybox:1.37".into(),
                ),
                Field::text("Type RUN to create this pod", String::new()),
            ],
            selected: 0,
            error: String::new(),
            mode: Mode::Utility,
            original: None,
        })
    }

    pub fn title(&self) -> &'static str {
        match self.mode {
            Mode::Exec => "CONTAINER SHELL",
            Mode::Forward => "LOCALHOST PORT-FORWARD",
            Mode::Utility => "CREATE UTILITY POD",
        }
    }

    pub fn explanation(&self) -> &'static str {
        match self.mode {
            Mode::Exec => {
                "Commands run inside the selected container with your permissions. The chosen shell must exist; no automatic fallback."
            }
            Mode::Forward => {
                "Bind only to 127.0.0.1. Service targets require a selector and a TCP Service port. An occupied local port is an error, never replaced."
            }
            Mode::Utility => {
                if self.fields[2].value == crate::utility::Preset::Netshoot.image() {
                    "Netshoot: curl, dig, openssl, ip, ss; packet capture/raw sockets may be denied. Needs pods create/delete and pods/attach. No token or extra capabilities; 1h runtime limit. exit requests cleanup, interruption may leave the pod. F2 changes preset; image remains editable."
                } else {
                    "BusyBox: sh, wget, nslookup; no curl. Needs pods create/delete and pods/attach. No token or extra capabilities; 1h runtime limit. exit requests cleanup, interruption may leave the pod. F2 selects Netshoot; use an approved image."
                }
            }
        }
    }

    pub fn is_utility(&self) -> bool {
        matches!(self.mode, Mode::Utility)
    }

    pub fn key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::F(2) if self.is_utility() => {
                self.fields[2].value =
                    if self.fields[2].value == crate::utility::Preset::Busybox.image() {
                        crate::utility::Preset::Netshoot.image()
                    } else {
                        crate::utility::Preset::Busybox.image()
                    }
                    .into()
            }
            KeyCode::Tab | KeyCode::Down => self.selected = (self.selected + 1) % self.fields.len(),
            KeyCode::BackTab | KeyCode::Up => {
                self.selected = (self.selected + self.fields.len() - 1) % self.fields.len()
            }
            KeyCode::Left | KeyCode::Right => {
                let field = &mut self.fields[self.selected];
                if !field.choices.is_empty() {
                    let index = field
                        .choices
                        .iter()
                        .position(|choice| choice == &field.value)
                        .unwrap_or(0);
                    let offset = if key.code == KeyCode::Right {
                        1
                    } else {
                        field.choices.len() - 1
                    };
                    field.value = field.choices[(index + offset) % field.choices.len()].clone();
                }
            }
            KeyCode::Backspace => {
                let field = &mut self.fields[self.selected];
                if field.choices.is_empty() {
                    field.value.pop();
                }
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL)
                    && !ch.is_control() =>
            {
                let field = &mut self.fields[self.selected];
                if field.choices.is_empty() && field.value.len() < 253 {
                    field.value.push(ch);
                }
            }
            _ => {}
        }
    }

    pub fn plan(&self) -> Result<Plan> {
        let value = |index: usize| self.fields[index].value.clone();
        if matches!(self.mode, Mode::Utility) {
            ensure!(value(3) == "RUN", "Type RUN to confirm pod creation");
            let plan = Plan {
                target: Target {
                    context: self.context.clone(),
                    namespace: Some(value(0)),
                },
                resource_type: "pod".into(),
                name: value(1),
                uid: None,
                operation: Operation::Utility { image: value(2) },
            };
            plan.validate()?;
            return Ok(plan);
        }
        let resource = value(1);
        let (resource_type, name) = resource
            .split_once('/')
            .context("Use pod/NAME or service/NAME")?;
        let uid = self
            .original
            .as_ref()
            .filter(|(ns, name, _)| ns == &value(0) && name == &resource)
            .map(|(_, _, uid)| uid.clone());
        let operation = if matches!(self.mode, Mode::Exec) {
            Operation::Exec {
                container: value(2),
                shell: value(3),
            }
        } else {
            Operation::Forward {
                local: value(2)
                    .parse::<u16>()
                    .context("Local port must be 1..65535")?,
                remote: value(3)
                    .parse::<u16>()
                    .context("Remote port must be 1..65535")?,
            }
        };
        let plan = Plan {
            target: Target {
                context: self.context.clone(),
                namespace: Some(value(0)),
            },
            resource_type: resource_type.into(),
            name: name.into(),
            uid,
            operation,
        };
        plan.validate()?;
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod() -> Resource {
        Resource {
            name: "api".into(),
            namespace: Some("apps".into()),
            uid: "original".into(),
            status: "Running".into(),
            summary: String::new(),
            raw: json!({"kind":"Pod","metadata":{"name":"api","namespace":"apps","uid":"original"},
                "spec":{"containers":[{"name":"app"},{"name":"sidecar"}]},
                "status":{"containerStatuses":[{"name":"app","state":{"running":{}}}]}}),
        }
    }

    #[test]
    fn utility_requires_confirmation_and_builds_a_scoped_limited_pod() {
        let target = Target {
            context: "chosen".into(),
            namespace: Some("tools".into()),
        };
        let mut editor = Editor::utility(&target).unwrap();
        assert!(editor.plan().is_err());
        editor.fields[1].value = "utility-test".into();
        editor.fields[3].value = "RUN".into();
        let plan = editor.plan().unwrap();
        assert_eq!(plan.label(), "UTILITY");
        let args = plan.args().unwrap();
        assert_eq!(
            &args[..5],
            [
                "--context=chosen",
                "--namespace=tools",
                "run",
                "utility-test",
                "--image=busybox:1.37"
            ]
        );
        for flag in ["--rm", "--restart=Never", "--stdin", "--tty"] {
            assert!(args.iter().any(|arg| arg == flag));
        }
        let overrides: Value = serde_json::from_str(
            args.iter()
                .find_map(|arg| arg.strip_prefix("--overrides="))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(overrides["spec"]["automountServiceAccountToken"], false);
        assert_eq!(overrides["spec"]["activeDeadlineSeconds"], 3600);
        assert_eq!(overrides["spec"]["containers"][0]["name"], plan.name);
        assert_eq!(
            overrides["spec"]["containers"][0]["command"],
            json!(["/bin/sh", "-i"])
        );
        assert_eq!(
            overrides["spec"]["containers"][0]["resources"]["limits"]["memory"],
            "128Mi"
        );
        assert!(overrides["spec"]["hostNetwork"].is_null());
        assert!(overrides["spec"]["containers"][0]["securityContext"]["privileged"].is_null());
        assert!(plan.verify(&pod().raw).is_err());
        for invalid in ["--help", "../bad", "contains space", "bad.name"] {
            editor.fields[1].value = invalid.into();
            assert!(editor.plan().is_err());
        }
        editor.fields[1].value = "utility-test".into();
        for invalid in ["", "--help", "busybox;id", "busybox\n--privileged"] {
            editor.fields[2].value = invalid.into();
            assert!(editor.plan().is_err());
        }
    }

    #[test]
    fn exec_pins_actual_namespace_container_shell_and_checks_uid() {
        let target = Target {
            context: "chosen".into(),
            namespace: None,
        };
        let mut editor = Editor::new(&target, Some(&pod()), true).unwrap();
        editor.key(KeyEvent::from(KeyCode::Right));
        assert_eq!(
            editor.plan().unwrap().args().unwrap(),
            vec![
                "--context=chosen",
                "--namespace=apps",
                "exec",
                "--stdin",
                "--tty",
                "pod/api",
                "--container=sidecar",
                "--",
                "/bin/sh",
                "-i"
            ]
        );
        editor.key(KeyEvent::from(KeyCode::Left));
        let plan = editor.plan().unwrap();
        plan.verify(&pod().raw).unwrap();
        let mut replaced = pod().raw;
        replaced["metadata"]["uid"] = json!("new");
        assert!(
            plan.verify(&replaced)
                .unwrap_err()
                .to_string()
                .contains("replaced")
        );
        assert!(
            editor
                .plan()
                .unwrap()
                .args()
                .unwrap()
                .iter()
                .all(|arg| !arg.contains("timeout"))
        );
    }

    #[test]
    fn forwards_are_localhost_only_and_reject_bad_targets_and_ports() {
        let target = Target {
            context: "chosen".into(),
            namespace: Some("apps".into()),
        };
        let mut editor = Editor::new(&target, None, false).unwrap();
        editor.fields[1].value = "service/gateway".into();
        let plan = editor.plan().unwrap();
        assert_eq!(
            plan.args().unwrap(),
            vec![
                "--context=chosen",
                "--namespace=apps",
                "port-forward",
                "--address=127.0.0.1",
                "--pod-running-timeout=15s",
                "service/gateway",
                "8080:80"
            ]
        );
        let service = json!({"kind":"Service","metadata":{"name":"gateway","namespace":"apps"},
            "spec":{"selector":{"app":"gateway"},"ports":[{"port":80,"targetPort":8081}]}});
        plan.verify(&service).unwrap();
        editor.fields[3].value = "8081".into();
        assert!(editor.plan().unwrap().verify(&service).is_err());
        for invalid in ["pod/--help", "service/api;id", "deployment/api", "pod/a/b"] {
            editor.fields[1].value = invalid.into();
            assert!(editor.plan().is_err(), "{invalid}");
        }
        editor.fields[1].value = "pod/api".into();
        for invalid in ["0", "65536", "-1", "8080:80"] {
            editor.fields[2].value = invalid.into();
            assert!(editor.plan().is_err(), "{invalid}");
        }
    }
}
