use serde_json::{Value, json};
use std::path::Path;

pub fn snapshot(kubeconfig: Option<&Path>, theme: crate::theme::Theme) -> Value {
    let path = |name| crate::config::default_path(name).map(|p| p.display().to_string());
    let available = |program: &str| {
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|path| {
                let file = path.join(program);
                file.is_file() && {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        file.metadata()
                            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
                    }
                    #[cfg(not(unix))]
                    {
                        true
                    }
                }
            })
        })
    };
    json!({"version":env!("CARGO_PKG_VERSION"),"theme":theme,
        "configuration":{"views":path("views.yaml"),"preferences":path("preferences.json"),
            "costs":path("costs.json"),"ssh":path("ssh.json"),"links":path("links.json")},
        "kubeconfig":crate::config::kubeconfig_help(kubeconfig),
        "dependencies":{"kubectl":available("kubectl"),"git":available("git"),"ssh":available("ssh"),
            "sh":available("sh"),"gh":available("gh")},
        "note":"Metadata only; no Kubernetes requests or credential plugins executed"})
}
