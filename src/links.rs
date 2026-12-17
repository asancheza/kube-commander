use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use url::Url;

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    personal: Vec<Link>,
    #[serde(default)]
    global: Vec<Link>,
    #[serde(default)]
    contexts: BTreeMap<String, Vec<Link>>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    name: String,
    url: String,
}

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub url: String,
    pub scope: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Personal,
    Global,
    Cluster,
}

impl Tab {
    pub const ALL: [Self; 3] = [Self::Personal, Self::Global, Self::Cluster];

    pub fn label(self) -> &'static str {
        match self {
            Self::Personal => "Personal",
            Self::Global => "Global",
            Self::Cluster => "Cluster",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|tab| *tab == self)
            .expect("Known link tab")
    }

    pub fn next(self, reverse: bool) -> Self {
        Self::ALL[(self.index() + if reverse { 2 } else { 1 }) % 3]
    }

    pub fn contains(self, entry: &Entry) -> bool {
        match self {
            Self::Personal => entry.scope == "PERSONAL",
            Self::Global => entry.scope == "GLOBAL",
            Self::Cluster => matches!(entry.scope, "CLUSTER" | "NETWORK"),
        }
    }
}

impl Entry {
    pub fn matches(&self, query: &str) -> bool {
        format!("{} {} {}", self.scope, self.name, self.url)
            .to_lowercase()
            .contains(&query.to_lowercase())
    }
}

pub fn from_httpproxies(rows: &[crate::model::Resource]) -> (Vec<Entry>, usize) {
    let mut links = Vec::new();
    let mut skipped = 0;
    for row in rows {
        let raw = &row.raw;
        if raw["kind"] != "HTTPProxy"
            || !raw["apiVersion"]
                .as_str()
                .is_some_and(|version| version.starts_with("projectcontour.io/"))
        {
            continue;
        }
        let Some(virtualhost) = raw.pointer("/spec/virtualhost") else {
            continue;
        };
        let Some(host) = virtualhost["fqdn"].as_str() else {
            skipped += 1;
            continue;
        };
        let hostname = host.strip_suffix('.').unwrap_or(host);
        if hostname.is_empty()
            || hostname.len() > 253
            || !hostname.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        {
            skipped += 1;
            continue;
        }
        let scheme = if virtualhost["tls"].is_object() {
            "https"
        } else {
            "http"
        };
        let url = format!("{scheme}://{hostname}/");
        if validate_url(&url).is_err() {
            skipped += 1;
            continue;
        }
        links.push(Entry {
            name: format!("HTTPProxy {} · {hostname}", row.identity()),
            url,
            scope: "NETWORK",
        });
    }
    (links, skipped)
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let default = crate::config::default_path("links.json");
        let Some(file) = path.or(default.as_deref()) else {
            return Ok(Self::default());
        };
        let source = match File::open(file) {
            Ok(source) => source,
            Err(error) if path.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error).context("Cannot open links configuration"),
        };
        let mut text = String::new();
        source
            .take(65537)
            .read_to_string(&mut text)
            .context("Cannot read links configuration")?;
        ensure!(text.len() <= 65536, "Links configuration exceeds 64 KiB");
        let config: Self = serde_json::from_str(&text).context("Invalid links configuration")?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        for pattern in self.contexts.keys() {
            ensure!(
                !pattern.trim().is_empty() && !pattern.chars().any(char::is_control),
                "Invalid links context pattern"
            );
        }
        for link in self
            .personal
            .iter()
            .chain(&self.global)
            .chain(self.contexts.values().flatten())
        {
            ensure!(
                !link.name.trim().is_empty()
                    && link.name.len() <= 128
                    && !link.name.chars().any(char::is_control),
                "Link names must be nonempty plain text of at most 128 bytes"
            );
            validate_url(&link.url)
                .with_context(|| format!("Invalid URL for link {}", link.name))?;
        }
        Ok(())
    }

    pub fn for_context(&self, context: &str) -> Result<Vec<Entry>> {
        let mut links = self
            .personal
            .iter()
            .map(|link| Entry {
                name: link.name.clone(),
                url: link.url.clone(),
                scope: "PERSONAL",
            })
            .collect::<Vec<_>>();
        links.extend(
            self.global
                .iter()
                .map(|link| Entry {
                    name: link.name.clone(),
                    url: link.url.clone(),
                    scope: "GLOBAL",
                })
                .collect::<Vec<_>>(),
        );
        let cluster = if let Some(exact) = self.contexts.get(context) {
            Some(exact)
        } else if context.is_empty() {
            None
        } else {
            let mut matches = self.contexts.iter().filter(|(pattern, _)| {
                pattern.contains('*') && crate::config::context_matches(pattern, context)
            });
            let first = matches.next();
            ensure!(
                matches.next().is_none(),
                "Multiple links patterns match context '{context}'; add an exact entry or use non-overlapping patterns"
            );
            first.map(|(_, links)| links)
        };
        if let Some(cluster) = cluster {
            links.extend(cluster.iter().map(|link| Entry {
                name: link.name.clone(),
                url: link.url.clone(),
                scope: "CLUSTER",
            }));
        }
        Ok(links)
    }
}

fn validate_url(value: &str) -> Result<()> {
    ensure!(
        value.len() <= 8192 && !value.chars().any(char::is_control),
        "Invalid link URL"
    );
    let url = Url::parse(value).context("Link is not an absolute URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        "Links must use HTTP or HTTPS"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Do not put credentials in link URLs"
    );
    Ok(())
}

fn browser_command(url: &str) -> Result<Command> {
    validate_url(url)?;
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg("--");
        command
    } else if cfg!(target_os = "windows") {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else if cfg!(unix) {
        Command::new("xdg-open")
    } else {
        anyhow::bail!("Opening browser links is unsupported on this platform");
    };
    command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

fn open(url: &str) -> Result<()> {
    let mut child = browser_command(url)?
        .spawn()
        .context("Cannot start the desktop browser opener")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child
            .try_wait()
            .context("Cannot read browser opener status")?
        {
            ensure!(
                status.success(),
                "Desktop browser opener exited with {status}"
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            child
                .kill()
                .context("Cannot stop timed-out browser opener")?;
            child.wait().context("Cannot reap browser opener")?;
            anyhow::bail!("Desktop browser opener timed out; check your browser before retrying");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub struct OpenResult {
    pub name: String,
    pub result: Result<()>,
}

pub struct BrowserWorker {
    sender: mpsc::Sender<Entry>,
    pub results: mpsc::Receiver<OpenResult>,
}

impl BrowserWorker {
    pub fn start() -> Self {
        let (sender, requests) = mpsc::channel::<Entry>();
        let (replies, results) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(link) = requests.recv() {
                let result = open(&link.url);
                if replies
                    .send(OpenResult {
                        name: link.name,
                        result,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self { sender, results }
    }

    pub fn open(&self, link: Entry) -> Result<()> {
        self.sender
            .send(link)
            .context("Browser worker disconnected")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn proxy(host: &str, tls: bool) -> crate::model::Resource {
        let mut raw = json!({
            "apiVersion":"projectcontour.io/v1","kind":"HTTPProxy",
            "spec":{"virtualhost":{"fqdn":host}}
        });
        if tls {
            raw["spec"]["virtualhost"]["tls"] = json!({"secretName":"dashboard-tls"});
        }
        crate::model::Resource {
            name: "grafana".into(),
            namespace: Some("monitoring".into()),
            uid: "proxy-1".into(),
            status: "valid".into(),
            summary: String::new(),
            raw,
        }
    }

    #[test]
    fn httpproxy_links_use_virtualhost_tls_and_keep_resource_provenance() {
        let (links, skipped) = from_httpproxies(&[
            proxy("grafana.example.org", true),
            proxy("wiki.example.org.", false),
        ]);
        assert_eq!(skipped, 0);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].url, "https://grafana.example.org/");
        assert_eq!(links[1].url, "http://wiki.example.org/");
        assert_eq!(links[0].scope, "NETWORK");
        assert!(links[0].name.contains("monitoring/grafana"));
        assert!(links[0].matches("httpproxy"));
    }

    #[test]
    fn httpproxy_links_skip_wildcard_invalid_and_delegated_hosts_without_guessing() {
        let mut rows = [
            "*.example.org",
            "user@example.org",
            "example.org/path",
            "example.org:443",
            "example.org?x=1",
            "-bad.example.org",
            "",
            "example.org\n",
        ]
        .into_iter()
        .map(|host| proxy(host, true))
        .collect::<Vec<_>>();
        let mut delegated = proxy("unused.example.org", false);
        delegated.raw["spec"] = json!({"routes":[]});
        rows.push(delegated);
        let mut unrelated = proxy("unused.example.org", false);
        unrelated.raw["apiVersion"] = json!("other.example.org/v1");
        rows.push(unrelated);
        let (links, skipped) = from_httpproxies(&rows);
        assert!(links.is_empty());
        assert_eq!(skipped, 8);
    }

    #[test]
    fn personal_links_remain_separate_from_global_and_cluster_links() {
        let config: Config = serde_json::from_value(json!({
            "personal":[{"name":"My Jira","url":"https://jira.example.org/"}],
            "global":[{"name":"Team Jira","url":"https://jira.example.org/"}],
            "contexts":{"dev":[{"name":"Dashboard","url":"https://grafana.example.org/"}]}
        }))
        .unwrap();
        config.validate().unwrap();
        let links = config.for_context("dev").unwrap();
        assert_eq!(links.len(), 3);
        for tab in Tab::ALL {
            assert_eq!(links.iter().filter(|link| tab.contains(link)).count(), 1);
        }
        assert_eq!(config.for_context("").unwrap().len(), 2);
    }

    #[test]
    fn global_and_context_links_follow_exact_and_wildcard_scope() {
        let config: Config = serde_json::from_value(json!({
            "global":[{"name":"Wiki","url":"https://wiki.example.org/"}],
            "contexts":{
                "ethos*-dev-*":[{"name":"Grafana","url":"https://grafana.example.org/?orgId=1"}],
                "ethos05-dev-va7":[{"name":"Specific","url":"https://specific.example.org/"}]
            }
        }))
        .unwrap();
        config.validate().unwrap();
        let exact = config.for_context("ethos05-dev-va7").unwrap();
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[1].name, "Specific");
        assert_eq!(exact[0].scope, "GLOBAL");
        assert_eq!(exact[1].scope, "CLUSTER");
        let wildcard = config.for_context("ethos12-dev-nld2").unwrap();
        assert_eq!(wildcard[1].name, "Grafana");
        assert!(wildcard[1].matches("GRAFANA"));
        assert_eq!(config.for_context("ethos05-prod-va7").unwrap().len(), 1);
        assert_eq!(config.for_context("").unwrap().len(), 1);
    }

    #[test]
    fn config_rejects_ambiguous_scopes_and_unsafe_urls() {
        let config: Config =
            serde_json::from_value(json!({"contexts":{"*":[],"ethos*":[]}})).unwrap();
        assert!(config.for_context("ethos05-dev-va7").is_err());
        for value in [
            "file:///tmp/file",
            "javascript:alert(1)",
            "https://user:password@example.org",
            "https://example.org\n",
        ] {
            assert!(validate_url(value).is_err());
        }
        assert!(validate_url("https://example.org/wiki#section").is_ok());
        let config: Config =
            serde_json::from_value(json!({"global":[{"name":"","url":"https://example.org"}]}))
                .unwrap();
        assert!(config.validate().is_err());
    }

    #[test]
    fn explicit_config_errors_and_browser_arguments_are_not_shell_evaluated() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Config::load(Some(&dir.path().join("missing.json"))).is_err());
        let path = dir.path().join("links.json");
        std::fs::write(&path, "{\"global\":[]}").unwrap();
        assert!(Config::load(Some(&path)).is_ok());
        std::fs::write(&path, "{\"unknown\":true}").unwrap();
        assert!(Config::load(Some(&path)).is_err());
        let url = "https://example.org/dashboard?a=1&b=2";
        let command = browser_command(url).unwrap();
        assert_eq!(command.get_args().last().unwrap(), url);
    }
}
