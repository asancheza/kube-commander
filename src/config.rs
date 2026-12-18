use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

struct KubeconfigSource {
    label: &'static str,
    paths: Vec<PathBuf>,
}

impl KubeconfigSource {
    fn resolve(explicit: Option<&Path>, environment: Option<&OsStr>, home: Option<&OsStr>) -> Self {
        if let Some(path) = explicit {
            return Self {
                label: "--kubeconfig",
                paths: vec![path.to_owned()],
            };
        }
        if let Some(value) = environment.filter(|value| !value.is_empty()) {
            return Self {
                label: "KUBECONFIG",
                paths: std::env::split_paths(value)
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect(),
            };
        }
        Self {
            label: "default (KUBECONFIG is not set)",
            paths: home
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".kube/config"))
                .into_iter()
                .collect(),
        }
    }

    fn current(explicit: Option<&Path>) -> Self {
        Self::resolve(
            explicit,
            std::env::var_os("KUBECONFIG").as_deref(),
            std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .or_else(|| std::env::var_os("USERPROFILE"))
                .as_deref(),
        )
    }

    fn summary(&self) -> String {
        format!(
            "{}: {}",
            self.label,
            if self.paths.is_empty() {
                "no file paths resolved".into()
            } else {
                self.paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" + ")
            }
        )
    }

    fn report(&self) -> String {
        let mut report = format!("KUBECONFIG SOURCE\n{}\n", self.summary());
        for path in &self.paths {
            let state = match std::fs::metadata(path) {
                Ok(metadata) if metadata.is_dir() => "directory, not a config file".into(),
                Ok(metadata) if metadata.len() == 0 => "empty file".into(),
                Ok(_) => "exists; kubectl validates its contents and access".into(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => "not found".into(),
                Err(error) => format!("cannot inspect: {error}"),
            };
            report.push_str(&format!("\n{} [{state}]", path.display()));
        }
        report.push_str(
            "\n\nKUBECONFIG does not need to be exported when using ~/.kube/config.\n\
             --kubeconfig selects one file and overrides KUBECONFIG.\n\
             KUBECONFIG may list multiple files; kubectl merges them and may skip missing files.\n\n\
             Use an existing config:\n\
               kube-commander --kubeconfig /path/to/config\n\
             Or set KUBECONFIG in the shell that launches the application.\n\
             Check contexts with kubectl config get-contexts (use the same --kubeconfig if supplied).\n\n\
             kubectl must be installed and on PATH. The installer does not create a kubeconfig.\n\
             If you have no cluster config, obtain one from your cluster provider or administrator.\n\
             For an offline preview: kube-commander --demo",
        );
        report
    }
}

pub fn kubeconfig_source(explicit: Option<&Path>) -> String {
    KubeconfigSource::current(explicit).summary()
}

pub fn kubeconfig_help(explicit: Option<&Path>) -> String {
    KubeconfigSource::current(explicit).report()
}

pub fn default_path(file: &str) -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|path| path.join("kube-commander").join(file))
}

pub fn context_matches(pattern: &str, context: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == context;
    };
    let Some(mut remaining) = context.strip_prefix(prefix) else {
        return false;
    };
    let mut parts = rest.split('*').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return remaining.ends_with(part);
        }
        let Some(index) = remaining.find(part) else {
            return false;
        };
        remaining = &remaining[index + part.len()..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kubeconfig_sources_follow_kubectl_precedence_and_merge_path_lists() {
        let paths = std::env::join_paths([
            Path::new(""),
            Path::new("/first/config"),
            Path::new(""),
            Path::new("/second/config"),
        ])
        .unwrap();
        let explicit = KubeconfigSource::resolve(
            Some(Path::new("/explicit/config")),
            Some(&paths),
            Some(OsStr::new("/home/test")),
        );
        assert_eq!(explicit.paths, [Path::new("/explicit/config")]);
        assert_eq!(explicit.label, "--kubeconfig");
        let merged = KubeconfigSource::resolve(None, Some(&paths), Some(OsStr::new("/home/test")));
        assert_eq!(
            merged.paths,
            [Path::new("/first/config"), Path::new("/second/config")]
        );
        assert_eq!(merged.label, "KUBECONFIG");
        for environment in [None, Some(OsStr::new(""))] {
            let default =
                KubeconfigSource::resolve(None, environment, Some(OsStr::new("/home/test")));
            assert_eq!(default.paths, [Path::new("/home/test/.kube/config")]);
            assert!(default.summary().contains("default"));
        }
        for home in [None, Some(OsStr::new(""))] {
            assert!(KubeconfigSource::resolve(None, None, home).paths.is_empty());
        }
    }

    #[test]
    fn kubeconfig_reports_missing_empty_and_present_files_without_reading_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing");
        let empty = directory.path().join("empty");
        let present = directory.path().join("present");
        std::fs::write(&empty, "").unwrap();
        std::fs::write(&present, "a-secret-that-must-not-appear").unwrap();
        let source = KubeconfigSource {
            label: "KUBECONFIG",
            paths: vec![missing, empty, present, directory.path().to_owned()],
        };
        let report = source.report();
        assert!(report.contains("[not found]"));
        assert!(report.contains("[empty file]"));
        assert!(report.contains("exists; kubectl validates"));
        assert!(report.contains("[directory, not a config file]"));
        assert!(!report.contains("a-secret-that-must-not-appear"));
        assert!(report.contains("does not need to be exported"));
        assert!(report.contains("--demo"));
    }

    #[test]
    fn empty_environment_entries_do_not_fall_back_to_the_default_file() {
        let empty = std::env::join_paths([Path::new(""), Path::new("")]).unwrap();
        let source = KubeconfigSource::resolve(None, Some(&empty), Some(OsStr::new("/home/test")));
        assert!(source.paths.is_empty());
        assert_eq!(source.label, "KUBECONFIG");
        assert!(source.summary().contains("no file paths resolved"));
    }
}
