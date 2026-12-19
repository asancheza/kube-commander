use crate::backend::Target;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    #[default]
    Busybox,
    Netshoot,
}

impl Preset {
    pub fn image(self) -> &'static str {
        match self {
            Self::Busybox => "busybox:1.37",
            Self::Netshoot => "nicolaka/netshoot:v0.13",
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Busybox => {
                "BusyBox: sh, wget, nslookup and basic Unix tools; no curl. Needs pods create/delete; TUI also pods/attach, external shells pods/exec. No service-account token."
            }
            Self::Netshoot => {
                "Netshoot: curl, dig, openssl, ip and ss. Needs pods create/delete; TUI also pods/attach, external shells pods/exec. No privileged mode or added capabilities: packet capture/raw-socket tools may be denied."
            }
        }
    }
}

pub fn manifest(target: &Target, name: &str, preset: Preset) -> Result<Value> {
    crate::sessions::Plan {
        target: target.clone(),
        resource_type: "pod".into(),
        name: name.into(),
        uid: None,
        operation: crate::sessions::Operation::Utility {
            image: preset.image().into(),
        },
    }
    .validate()?;
    ensure!(target.namespace.is_some(), "Choose an explicit namespace");
    Ok(json!({"apiVersion":"v1","kind":"Pod",
        "metadata":{"name":name,"namespace":target.namespace,"labels":{"app.kubernetes.io/managed-by":"kube-commander"}},
        "spec":{"restartPolicy":"Never","automountServiceAccountToken":false,"activeDeadlineSeconds":3600,
            "securityContext":{"seccompProfile":{"type":"RuntimeDefault"}},
            "containers":[{"name":name,"image":preset.image(),"command":["/bin/sh","-c","sleep 3600"],
                "securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
                "resources":{"requests":{"cpu":"10m","memory":"16Mi"},"limits":{"cpu":"250m","memory":"128Mi"}}}]}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utility_requires_namespace_and_never_grants_privilege() {
        let mut target = Target {
            context: "demo".into(),
            namespace: None,
        };
        assert!(manifest(&target, "tools", Preset::Netshoot).is_err());
        target.namespace = Some("default".into());
        let pod = manifest(&target, "tools", Preset::Netshoot).unwrap();
        assert_eq!(pod["spec"]["automountServiceAccountToken"], false);
        assert_eq!(
            pod["spec"]["containers"][0]["securityContext"]["capabilities"]["drop"],
            json!(["ALL"])
        );
        assert!(manifest(&target, "--bad", Preset::Busybox).is_err());
    }
}
