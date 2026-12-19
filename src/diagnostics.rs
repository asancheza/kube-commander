//! Local, selected diagnostic JSON exports. Callers must show the preview and
//! obtain explicit confirmation before writing or sharing it.

use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::Path,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const REDACTED: &str = "[REDACTED]";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const ALLOWED: &[&str] = &[
    "info",
    "overview",
    "resources",
    "events",
    "rbac",
    "config",
    "metrics",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bundle {
    pub created_at: String,
    pub entries: BTreeMap<String, Value>,
    pub warnings: Vec<String>,
}

fn normalized(key: &str) -> String {
    key.trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn sensitive(key: &str) -> bool {
    matches!(
        normalized(key).as_str(),
        "token"
            | "password"
            | "passwd"
            | "clientkey"
            | "clientkeydata"
            | "clientcertificate"
            | "clientcertificatedata"
            | "certificateauthority"
            | "certificateauthoritydata"
            | "authorization"
            | "accesskey"
            | "accesskeyid"
            | "secretaccesskey"
            | "awsaccesskeyid"
            | "awssecretaccesskey"
            | "privatekey"
            | "privatekeydata"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "apikey"
            | "apitoken"
            | "bearertoken"
            | "credentials"
            | "credentialplugin"
            | "credentialpluginoutput"
            | "credentialoutput"
    )
}

/// Best-effort structured and common textual redaction, not a guarantee that
/// arbitrary prose contains no sensitive information.
pub fn redact(value: &Value) -> Value {
    redact_inner(value, false)
}

fn redact_inner(value: &Value, env: bool) -> Value {
    match value {
        Value::Object(map) => {
            let secret = map.iter().any(|(k, v)| {
                normalized(k) == "kind"
                    && v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("secret"))
            });
            let credential = map.iter().any(|(k, v)| {
                normalized(k) == "kind"
                    && v.as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("execcredential"))
            });
            Value::Object(
                map.iter()
                    .map(|(key, value)| {
                        let name = normalized(key);
                        let hide = sensitive(key)
                            || (secret && matches!(name.as_str(), "data" | "stringdata"))
                            || name == "stringdata"
                            || name == "annotations"
                            || name == "exec"
                            || (credential
                                && matches!(name.as_str(), "output" | "stdout" | "stderr"))
                            || (env && name == "value");
                        let value = if hide {
                            Value::String(REDACTED.into())
                        } else if matches!(name.as_str(), "env" | "environment")
                            && value.is_object()
                        {
                            // Environment maps have arbitrary variable names, unlike EnvVar arrays.
                            Value::Object(
                                value
                                    .as_object()
                                    .unwrap()
                                    .keys()
                                    .map(|k| (k.clone(), Value::String(REDACTED.into())))
                                    .collect(),
                            )
                        } else {
                            redact_inner(
                                value,
                                matches!(name.as_str(), "env" | "environment") || env,
                            )
                        };
                        (key.clone(), value)
                    })
                    .collect(),
            )
        }
        Value::Array(values) => Value::Array(values.iter().map(|v| redact_inner(v, env)).collect()),
        Value::String(text) => Value::String(redact_text(text)),
        _ => value.clone(),
    }
}

fn redact_urls(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("://") {
        let prefix = &rest[..start];
        let scheme_start = prefix
            .rfind(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '.'))
            .map_or(0, |i| i + 1);
        result.push_str(&rest[..scheme_start]);
        rest = &rest[scheme_start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .unwrap_or(rest.len());
        let token = &rest[..end];
        let url_text = token.trim_end_matches(['.', ',', ';', ')', ']', '}']);
        if let Ok(mut url) = url::Url::parse(url_text) {
            let mut changed = false;
            if !url.username().is_empty() || url.password().is_some() {
                let _ = url.set_username("REDACTED");
                let _ = url.set_password(None);
                changed = true;
            }
            let pairs: Vec<_> = url
                .query_pairs()
                .map(|(k, v)| {
                    let hide = sensitive(&k);
                    changed |= hide;
                    (
                        k.into_owned(),
                        if hide {
                            REDACTED.into()
                        } else {
                            v.into_owned()
                        },
                    )
                })
                .collect();
            if changed {
                if url.query().is_some() {
                    url.query_pairs_mut().clear().extend_pairs(pairs);
                }
                result.push_str(url.as_str());
            } else {
                result.push_str(url_text);
            }
        } else {
            // Do not echo malformed URL userinfo that a parser cannot sanitize.
            if url_text.contains('@') {
                result.push_str(REDACTED);
            } else {
                result.push_str(url_text);
            }
        }
        result.push_str(&token[url_text.len()..]);
        rest = &rest[end..];
    }
    result.push_str(rest);
    result
}

pub fn redact_text(text: &str) -> String {
    let text = redact_urls(text);
    let mut result = String::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("-----BEGIN ")
            && let Some(header_end) = rest.find("-----\n").or_else(|| rest.find("-----\r"))
        {
            let label = &rest[11..header_end];
            if label.ends_with("PRIVATE KEY") {
                let end_marker = format!("-----END {label}-----");
                let end = rest
                    .find(&end_marker)
                    .map_or(rest.len(), |p| p + end_marker.len());
                result.push_str(REDACTED);
                i += end;
                continue;
            }
        }
        let first = rest.chars().next().unwrap();
        let boundary = i == 0 || !text[..i].chars().next_back().unwrap().is_alphanumeric();
        if first.is_ascii_alphabetic() && boundary {
            let word_end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
                .unwrap_or(rest.len());
            let word = &rest[..word_end];
            let tail = &rest[word_end..];
            let bearer =
                word.eq_ignore_ascii_case("bearer") && tail.starts_with(char::is_whitespace);
            let separator = tail.trim_start_matches([' ', '\t', '"', '\'']);
            let assignment =
                sensitive(word) && (separator.starts_with(':') || separator.starts_with('='));
            if bearer || assignment {
                let mut value_tail = if bearer {
                    tail.trim_start_matches([' ', '\t'])
                } else {
                    separator[1..].trim_start_matches([' ', '\t'])
                };
                if assignment && normalized(word) == "authorization" {
                    for scheme in ["Bearer", "Basic"] {
                        if value_tail
                            .get(..scheme.len())
                            .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
                            && value_tail[scheme.len()..].starts_with(char::is_whitespace)
                        {
                            value_tail = value_tail[scheme.len()..].trim_start_matches([' ', '\t']);
                            break;
                        }
                    }
                }
                let quote = value_tail
                    .chars()
                    .next()
                    .filter(|c| matches!(c, '"' | '\''));
                let value_start = text.len() - value_tail.len();
                let skip = usize::from(quote.is_some());
                let value = &value_tail[skip..];
                let value_end = if let Some(quote) = quote {
                    value.find(quote).unwrap_or(value.len())
                } else {
                    value
                        .find(|c: char| {
                            c.is_whitespace()
                                || matches!(c, ',' | ';' | '&' | '"' | '\'' | '}' | ']')
                        })
                        .unwrap_or(value.len())
                };
                result.push_str(&text[i..value_start + skip]);
                result.push_str(REDACTED);
                i = value_start + skip + value_end;
                continue;
            }
        }
        result.push(first);
        i += first.len_utf8();
    }
    result
}

/// Select only explicitly named, available diagnostic sections and redact them.
pub fn validate_selection(selected: &[String]) -> Result<()> {
    if selected.is_empty() || selected.len() > ALLOWED.len() {
        bail!("select between 1 and 7 unique diagnostic sections");
    }
    let mut unique = std::collections::BTreeSet::new();
    for name in selected {
        if !ALLOWED.contains(&name.as_str()) || !unique.insert(name) {
            bail!("unknown or duplicate diagnostic section: {name}");
        }
    }
    Ok(())
}

impl Bundle {
    pub fn push_warning(&mut self, warning: String) {
        self.warnings.push(redact_text(&warning));
    }
}

pub fn preview(entries: BTreeMap<String, Value>, selected: &[String]) -> Result<Bundle> {
    validate_selection(selected)?;
    let mut collection = BTreeMap::new();
    for name in selected {
        let value = entries
            .get(name)
            .with_context(|| format!("diagnostic section unavailable: {name}"))?;
        collection.insert(name.clone(), redact(value));
    }
    let bundle = Bundle {
        created_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)?,
        entries: collection,
        warnings: vec![
            format!("Scope: selected sections only ({}); no files, kubeconfig or logs are read by this exporter.", selected.join(", ")),
            "Structured credentials, Secret payloads, environment values, annotations and exec configuration are redacted; URL credentials and common credential text patterns are scrubbed.".into(),
            "Review this preview before sharing and explicitly confirm export. Redaction cannot guarantee arbitrary human text contains no sensitive data.".into(),
        ],
    };
    serialized(&bundle)?;
    Ok(bundle)
}

struct LimitedBuffer(Vec<u8>);

impl Write for LimitedBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_BYTES.saturating_sub(self.0.len()) {
            return Err(io::Error::other("diagnostic bundle exceeds 8 MiB"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized(bundle: &Bundle) -> Result<Vec<u8>> {
    let mut buffer = LimitedBuffer(Vec::new());
    serde_json::to_writer_pretty(&mut buffer, bundle)
        .context("cannot serialize diagnostic bundle (maximum 8 MiB)")?;
    Ok(buffer.0)
}

/// Write local JSON atomically without overwriting an existing path.
/// The caller is responsible for preview and explicit confirmation.
pub fn write_bundle(bundle: &Bundle, path: &Path) -> Result<()> {
    let bytes = serialized(bundle)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .context("cannot create private diagnostic export in destination directory")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(&bytes)
        .context("cannot write diagnostic bundle")?;
    file.as_file()
        .sync_all()
        .context("cannot sync diagnostic bundle")?;
    file.persist_noclobber(path)
        .map_err(|e| e.error)
        .context("cannot publish diagnostic bundle; destination must not exist")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_nested_credentials_without_losing_identity_or_metrics() {
        let value = json!({
            "items": [
                {"kind": "Secret", "metadata": {"name": "db", "namespace": "prod",
                    "annotations": {"kubectl.kubernetes.io/last-applied-configuration": "{\"data\":{\"password\":\"hidden\"}}"}},
                    "data": {"key": "hidden"}, "stringData": {"key": "hidden"}},
                {"kind": "Pod", "status": {"phase": "Running"}, "spec": {"containers": [{
                    "env": [{"name": "CUSTOM", "value": "hidden"}, {"name": "REF", "valueFrom": {"secretKeyRef": {"name": "db", "key": "key"}}}]
                }]}}
            ],
            "users": [{"name": "operator", "user": {"CLIENT_KEY_DATA": "hidden",
                "client-certificate": "hidden", "certificate_authority": "hidden",
                "token": "hidden", "exec": {"command": "helper", "args": ["hidden"]}}}],
            "plugin": {"kind": "ExecCredential", "status": {"token": "hidden", "expirationTimestamp": "later"}},
            "credential_plugin": {"output": {"opaque": "hidden"}},
            "environment": {"CUSTOM": "hidden"},
            "metrics": {"cpu": 12, "memory": 100},
            "message": "ordinary failure evidence"
        });
        let cleaned = redact(&value);
        assert!(!cleaned.to_string().contains("hidden"));
        assert_eq!(cleaned["items"][0]["metadata"]["name"], "db");
        assert_eq!(cleaned["items"][1]["status"]["phase"], "Running");
        assert_eq!(cleaned["metrics"], value["metrics"]);
        assert_eq!(cleaned["message"], value["message"]);
        assert_eq!(
            cleaned["items"][1]["spec"]["containers"][0]["env"][1]["valueFrom"]["secretKeyRef"]["name"],
            "db"
        );
    }

    #[test]
    fn scrubs_urls_and_common_text_patterns() {
        let value = json!({"message": "failed https://alice:hidden@example.com/api?access_key=hidden&count=4; Bearer hidden password='hidden value' TOKEN: hidden\nnormal status",
            "pem": "-----BEGIN RSA PRIVATE KEY-----\nhidden\n-----END RSA PRIVATE KEY-----",
            "note": "tokenization passwordless public certificate metrics",
            "url": "https://example.com/?%74oken=hidden&public=yes"});
        let cleaned = redact(&value);
        assert!(!cleaned.to_string().contains("hidden"));
        assert!(cleaned["message"].as_str().unwrap().contains("count=4"));
        assert!(
            cleaned["message"]
                .as_str()
                .unwrap()
                .contains("normal status")
        );
        assert!(cleaned["url"].as_str().unwrap().contains("public=yes"));
        assert_eq!(cleaned["note"], value["note"]);
        let authorization = redact(&json!(
            "Authorization: Bearer hidden\nAuthorization=Basic hidden"
        ));
        assert!(!authorization.as_str().unwrap().contains("hidden"));
    }

    #[test]
    fn selects_only_requested_entries_and_rejects_invalid_selection() {
        let entries = BTreeMap::from([
            ("info".into(), json!({"name": "cluster", "token": "hidden"})),
            ("metrics".into(), json!({"cpu": 10})),
            ("unexpected".into(), json!("hidden")),
        ]);
        let bundle = preview(entries.clone(), &["info".into()]).unwrap();
        assert_eq!(bundle.entries.len(), 1);
        assert_eq!(bundle.entries["info"]["token"], REDACTED);
        assert!(bundle.warnings.iter().any(|w| w.contains("Review")));
        assert!(
            bundle
                .warnings
                .iter()
                .any(|w| w.contains("cannot guarantee"))
        );
        assert!(preview(entries.clone(), &[]).is_err());
        assert!(preview(entries.clone(), &["unexpected".into()]).is_err());
        assert!(preview(entries, &["events".into()]).is_err());
    }

    #[test]
    fn refuses_oversized_preview_and_export_without_destination() {
        let entries = BTreeMap::from([("events".into(), json!("x".repeat(MAX_BYTES)))]);
        assert!(preview(entries.clone(), &["events".into()]).is_err());
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().join("oversized.json");
        let bundle = Bundle {
            created_at: "now".into(),
            entries,
            warnings: vec![],
        };
        assert!(write_bundle(&bundle, &path).is_err());
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn writes_private_json_and_refuses_overwrite() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().join("bundle.json");
        let bundle = preview(
            BTreeMap::from([("info".into(), json!({"name": "cluster"}))]),
            &["info".into()],
        )
        .unwrap();
        write_bundle(&bundle, &path).unwrap();
        let original = std::fs::read(&path).unwrap();
        let decoded: Bundle = serde_json::from_slice(&original).unwrap();
        assert_eq!(decoded.entries, bundle.entries);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(write_bundle(&bundle, &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
