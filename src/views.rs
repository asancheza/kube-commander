use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    custom,
    metrics::Usage,
    model::{Kind, Resource},
};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, deserialize_with = "unique_views")]
    views: BTreeMap<String, View>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub columns: Vec<Column>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<Sort>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Sort {
    pub column: String,
    #[serde(default)]
    pub descending: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Column {
    Builtin(Builtin),
    Field(Field),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    name: String,
    path: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Builtin {
    Name,
    Namespace,
    Identity,
    Status,
    Summary,
    Type,
    ApiVersion,
    Age,
    Created,
    Ready,
    Restarts,
    Node,
    InternalIp,
    Version,
    Cpu,
    Memory,
    Sample,
    Window,
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let default = crate::config::default_path("views.yaml");
        let Some(file) = path.or(default.as_deref()) else {
            return Ok(Self::default());
        };
        let source = match File::open(file) {
            Ok(source) => source,
            Err(error) if path.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Cannot open views configuration {}", file.display())
                });
            }
        };
        let mut text = String::new();
        source
            .take(65537)
            .read_to_string(&mut text)
            .with_context(|| format!("Cannot read views configuration {}", file.display()))?;
        Self::parse(&text)
            .with_context(|| format!("Invalid views configuration {}", file.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        ensure!(text.len() <= 65536, "Views configuration exceeds 64 KiB");
        let config: Self = serde_yaml_ng::from_str(text).context(
            "Expected views: mapping with columns: [NAME, STATUS, ...]; custom columns use {name: HEADER, path: /json/pointer}",
        )?;
        for (key, view) in &config.views {
            validate_key(key)?;
            ensure!(
                !view.columns.is_empty() && view.columns.len() <= 16,
                "View '{key}' must contain between 1 and 16 columns"
            );
            let mut headers = std::collections::BTreeSet::new();
            for column in &view.columns {
                let header = column.header();
                ensure!(
                    !header.trim().is_empty()
                        && header.len() <= 64
                        && !header.chars().any(char::is_control),
                    "Invalid column header in view '{key}'"
                );
                ensure!(
                    headers.insert(header),
                    "Duplicate column header '{header}' in view '{key}'"
                );
                if key.starts_with("metrics/") {
                    ensure!(
                        matches!(
                            column,
                            Column::Builtin(
                                Builtin::Name
                                    | Builtin::Namespace
                                    | Builtin::Identity
                                    | Builtin::Cpu
                                    | Builtin::Memory
                                    | Builtin::Sample
                                    | Builtin::Window
                            )
                        ),
                        "Unsupported metrics column '{header}' in view '{key}'"
                    );
                } else {
                    ensure!(
                        !matches!(
                            column,
                            Column::Builtin(
                                Builtin::Cpu | Builtin::Memory | Builtin::Sample | Builtin::Window
                            )
                        ),
                        "Column '{header}' is only available in metrics views"
                    );
                }
                if let Some(sort) = &view.sort {
                    ensure!(
                        view.columns
                            .iter()
                            .any(|column| column.header() == sort.column),
                        "Sort column '{}' is not in view '{key}'",
                        sort.column
                    );
                }
                if let Column::Field(field) = column {
                    ensure!(
                        valid_pointer(&field.path),
                        "Invalid JSON pointer '{}' in view '{key}'",
                        field.path
                    );
                }
            }
        }
        Ok(config)
    }

    pub fn resource(&self, kind: Kind, ty: &custom::Type) -> Option<&View> {
        let qualified = match kind {
            Kind::Nodes => "v1/nodes".into(),
            Kind::Pods => "v1/pods".into(),
            Kind::Deployments => "apps/v1/deployments".into(),
            Kind::Namespaces => "v1/namespaces".into(),
            Kind::ResourceQuotas => "v1/resourcequotas".into(),
            Kind::Custom if ty.group.is_empty() => format!("{}/{}", ty.version, ty.plural),
            Kind::Custom => format!("{}/{}/{}", ty.group, ty.version, ty.plural),
            Kind::Argo | Kind::Network => kind.resource().into(),
        };
        self.views
            .get(&qualified)
            .or_else(|| self.views.get(kind.resource()))
    }

    pub fn metrics(&self, group: usize) -> Option<&View> {
        self.views.get(match group {
            0 => "metrics/nodes",
            1 => "metrics/namespaces",
            _ => "metrics/pods",
        })
    }

    pub fn named(&self, name: &str) -> Option<&View> {
        self.views.get(name)
    }

    pub fn sort_rows(&self, name: &str, rows: &mut [Resource], override_sort: Option<&Sort>) {
        sort_resources(self.named(name), rows, override_sort);
    }
}

pub fn sort_resources(view: Option<&View>, rows: &mut [Resource], override_sort: Option<&Sort>) {
    let sort = override_sort.or_else(|| view.and_then(|view| view.sort.as_ref()));
    if let Some(sort) = sort {
        let column = view
            .and_then(|view| {
                view.columns
                    .iter()
                    .find(|column| column.header() == sort.column)
            })
            .cloned()
            .or_else(|| default_column(&sort.column));
        if let Some(column) = column {
            rows.sort_by(|a, b| {
                let order = if column.is(Builtin::Age) {
                    natural_cmp(&column_value_created(b), &column_value_created(a))
                } else {
                    natural_cmp(&column.resource(a), &column.resource(b))
                };
                let order = if sort.descending {
                    order.reverse()
                } else {
                    order
                };
                order.then_with(|| a.identity().cmp(&b.identity()))
            });
        }
    }
}

pub fn default_usage_column(header: &str) -> Option<Column> {
    [
        Builtin::Name,
        Builtin::Namespace,
        Builtin::Identity,
        Builtin::Cpu,
        Builtin::Memory,
        Builtin::Sample,
        Builtin::Window,
    ]
    .into_iter()
    .map(Column::Builtin)
    .find(|column| column.header() == header)
}

pub fn sort_usage(
    view: Option<&View>,
    rows: &mut [Usage],
    namespace_group: bool,
    override_sort: Option<&Sort>,
) {
    let Some(sort) = override_sort.or_else(|| view.and_then(|v| v.sort.as_ref())) else {
        return;
    };
    let Some(column) = view
        .and_then(|v| v.columns.iter().find(|c| c.header() == sort.column))
        .cloned()
        .or_else(|| default_usage_column(&sort.column))
    else {
        return;
    };
    rows.sort_by(|a, b| {
        let order = if column.is(Builtin::Cpu) {
            a.cpu_cores.total_cmp(&b.cpu_cores)
        } else if column.is(Builtin::Memory) {
            a.memory_bytes.total_cmp(&b.memory_bytes)
        } else {
            natural_cmp(
                &column.usage(a, namespace_group),
                &column.usage(b, namespace_group),
            )
        };
        (if sort.descending {
            order.reverse()
        } else {
            order
        })
        .then_with(|| a.identity().cmp(&b.identity()))
    });
}
fn column_value_created(row: &Resource) -> String {
    scalar(row.raw.pointer("/metadata/creationTimestamp"))
}

pub fn default_column(header: &str) -> Option<Column> {
    [
        Builtin::Name,
        Builtin::Namespace,
        Builtin::Identity,
        Builtin::Status,
        Builtin::Summary,
        Builtin::Type,
        Builtin::ApiVersion,
        Builtin::Age,
        Builtin::Created,
        Builtin::Ready,
        Builtin::Restarts,
        Builtin::Node,
        Builtin::InternalIp,
        Builtin::Version,
    ]
    .into_iter()
    .map(Column::Builtin)
    .find(|column| column.header() == header)
}

pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    if let (Ok(a), Ok(b)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>())
        && a.is_finite()
        && b.is_finite()
    {
        return a.total_cmp(&b);
    }
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (start_a, start_b) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let digits_a = &a[start_a..i];
            let digits_b = &b[start_b..j];
            let a = digits_a
                .iter()
                .position(|c| *c != b'0')
                .map_or(&digits_a[digits_a.len()..], |n| &digits_a[n..]);
            let b = digits_b
                .iter()
                .position(|c| *c != b'0')
                .map_or(&digits_b[digits_b.len()..], |n| &digits_b[n..]);
            let order = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
            if !order.is_eq() {
                return order;
            }
        } else {
            let order = a[i].cmp(&b[j]);
            if !order.is_eq() {
                return order;
            }
            i += 1;
            j += 1;
        }
    }
    a.len().saturating_sub(i).cmp(&b.len().saturating_sub(j))
}

fn unique_views<'de, D>(deserializer: D) -> std::result::Result<BTreeMap<String, View>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = BTreeMap<String, View>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a mapping of unique view names")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut result = BTreeMap::new();
            while let Some((key, view)) = map.next_entry::<String, View>()? {
                if result.insert(key.clone(), view).is_some() {
                    return Err(serde::de::Error::custom(format!("Duplicate view '{key}'")));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(Visitor)
}

fn validate_key(key: &str) -> Result<()> {
    if Kind::ALL.iter().any(|kind| key == kind.resource())
        || matches!(
            key,
            "events" | "rbac" | "metrics/nodes" | "metrics/namespaces" | "metrics/pods"
        )
    {
        return Ok(());
    }
    let parts: Vec<_> = key.split('/').collect();
    let (group, version, plural) = match parts.as_slice() {
        [version, plural] => ("", *version, *plural),
        [group, version, plural] => (*group, *version, *plural),
        _ => bail!("Unknown view '{key}'; use a resource name or group/version/plural"),
    };
    ensure!(
        version.starts_with('v') && version.as_bytes().get(1).is_some_and(u8::is_ascii_digit),
        "Invalid API version in view '{key}'"
    );
    custom::Type {
        group: group.into(),
        version: version.into(),
        plural: plural.into(),
        kind: "Resource".into(),
        namespaced: true,
    }
    .validate()
    .with_context(|| format!("Invalid view '{key}'"))
}

fn valid_pointer(pointer: &str) -> bool {
    if !pointer.starts_with('/') || pointer.len() > 1024 || pointer.chars().any(char::is_control) {
        return false;
    }
    let mut chars = pointer.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return false;
        }
    }
    true
}

impl Column {
    pub fn header(&self) -> &str {
        match self {
            Self::Field(field) => &field.name,
            Self::Builtin(column) => match column {
                Builtin::Name => "NAME",
                Builtin::Namespace => "NAMESPACE",
                Builtin::Identity => "NAME / NAMESPACE",
                Builtin::Status => "STATUS",
                Builtin::Summary => "SUMMARY",
                Builtin::Type => "TYPE",
                Builtin::ApiVersion => "API VERSION",
                Builtin::Age => "AGE",
                Builtin::Created => "CREATED",
                Builtin::Ready => "READY",
                Builtin::Restarts => "RESTARTS",
                Builtin::Node => "NODE",
                Builtin::InternalIp => "INTERNAL IP",
                Builtin::Version => "VERSION",
                Builtin::Cpu => "CPU cores",
                Builtin::Memory => "RAM MiB",
                Builtin::Sample => "SAMPLE",
                Builtin::Window => "WINDOW",
            },
        }
    }

    pub fn weight(&self) -> u32 {
        match self {
            Self::Builtin(
                Builtin::Age | Builtin::Ready | Builtin::Restarts | Builtin::Cpu | Builtin::Memory,
            ) => 9,
            _ => 20,
        }
    }

    pub fn is(&self, builtin: Builtin) -> bool {
        matches!(self, Self::Builtin(column) if *column == builtin)
    }

    pub fn resource(&self, row: &Resource) -> String {
        let raw = &row.raw;
        let value = match self {
            Self::Field(field) => scalar(raw.pointer(&field.path)),
            Self::Builtin(column) => match column {
                Builtin::Name => row.name.clone(),
                Builtin::Namespace => row.namespace.clone().unwrap_or_else(|| "-".into()),
                Builtin::Identity => row.identity(),
                Builtin::Status => row.status.clone(),
                Builtin::Summary => row.summary.clone(),
                Builtin::Type => scalar(raw.get("kind")),
                Builtin::ApiVersion => scalar(raw.get("apiVersion")),
                Builtin::Created => scalar(raw.pointer("/metadata/creationTimestamp")),
                Builtin::Age => age(
                    raw.pointer("/metadata/creationTimestamp"),
                    OffsetDateTime::now_utc(),
                ),
                Builtin::Ready => ready(raw),
                Builtin::Restarts if raw["kind"] == "Pod" => raw
                    .pointer("/status/containerStatuses")
                    .and_then(Value::as_array)
                    .map(|statuses| {
                        statuses
                            .iter()
                            .filter_map(|status| status["restartCount"].as_u64())
                            .sum::<u64>()
                            .to_string()
                    })
                    .unwrap_or_else(|| "-".into()),
                Builtin::Node => scalar(raw.pointer("/spec/nodeName")),
                Builtin::InternalIp => {
                    let ips = raw
                        .pointer("/status/addresses")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter(|address| address["type"] == "InternalIP")
                        .filter_map(|address| address["address"].as_str())
                        .collect::<Vec<_>>();
                    if ips.is_empty() {
                        "-".into()
                    } else {
                        ips.join(", ")
                    }
                }
                Builtin::Version => scalar(raw.pointer("/status/nodeInfo/kubeletVersion")),
                _ => "-".into(),
            },
        };
        plain(value)
    }

    pub fn usage(&self, row: &Usage, namespace_group: bool) -> String {
        plain(match self {
            Self::Builtin(Builtin::Name) => row.name.clone(),
            Self::Builtin(Builtin::Namespace) if namespace_group => row.name.clone(),
            Self::Builtin(Builtin::Namespace) => {
                row.namespace.clone().unwrap_or_else(|| "-".into())
            }
            Self::Builtin(Builtin::Identity) => row.identity(),
            Self::Builtin(Builtin::Cpu) => format!("{:.3}", row.cpu_cores),
            Self::Builtin(Builtin::Memory) => format!("{:.1}", row.memory_bytes / 1048576.0),
            Self::Builtin(Builtin::Sample) => row.timestamp.clone(),
            Self::Builtin(Builtin::Window) if !row.window.is_empty() => row.window.clone(),
            _ => "-".into(),
        })
    }
}

fn scalar(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(value)) => value.clone(),
        Some(value @ (Value::Bool(_) | Value::Number(_))) => value.to_string(),
        Some(Value::Array(_)) => "[array]".into(),
        Some(Value::Object(_)) => "{object}".into(),
        _ => "-".into(),
    }
}

fn plain(value: String) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

fn ready(raw: &Value) -> String {
    if raw["kind"] == "Pod" {
        let Some(containers) = raw.pointer("/spec/containers").and_then(Value::as_array) else {
            return "-".into();
        };
        let count = raw
            .pointer("/status/containerStatuses")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|status| status["ready"] == true)
            .count();
        return format!("{count}/{}", containers.len());
    }
    if matches!(
        raw["kind"].as_str(),
        Some("Deployment" | "ReplicaSet" | "StatefulSet")
    ) {
        return format!(
            "{}/{}",
            raw["status"]["readyReplicas"].as_u64().unwrap_or(0),
            raw["spec"]["replicas"].as_u64().unwrap_or(1)
        );
    }
    if raw["kind"] == "DaemonSet" {
        let Some(desired) = raw["status"]["desiredNumberScheduled"].as_u64() else {
            return "-".into();
        };
        return format!(
            "{}/{desired}",
            raw["status"]["numberReady"].as_u64().unwrap_or(0)
        );
    }
    "-".into()
}

fn age(value: Option<&Value>, now: OffsetDateTime) -> String {
    let Some(created) = value
        .and_then(Value::as_str)
        .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
    else {
        return "-".into();
    };
    let seconds = (now - created).whole_seconds();
    if seconds < 0 {
        return "-".into();
    }
    for (unit, size) in [("d", 86400), ("h", 3600), ("m", 60), ("s", 1)] {
        if seconds >= size || size == 1 {
            return format!("{}{unit}", seconds / size);
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ty() -> custom::Type {
        custom::Type {
            group: "karpenter.sh".into(),
            version: "v1".into(),
            plural: "nodepools".into(),
            kind: "NodePool".into(),
            namespaced: false,
        }
    }

    #[test]
    fn metric_sort_uses_unrounded_numeric_values_in_both_directions() {
        let row = |name: &str, cpu, memory| Usage {
            name: name.into(),
            namespace: None,
            cpu_cores: cpu,
            memory_bytes: memory,
            timestamp: "2026-01-01T00:00:00Z".into(),
            window: "30s".into(),
        };
        let mut rows = vec![row("a", 0.00049, 1.15), row("z", 0.00041, 1.25)];
        sort_usage(
            None,
            &mut rows,
            false,
            Some(&Sort {
                column: "CPU cores".into(),
                descending: false,
            }),
        );
        assert_eq!(rows[0].name, "z");
        sort_usage(
            None,
            &mut rows,
            false,
            Some(&Sort {
                column: "RAM MiB".into(),
                descending: true,
            }),
        );
        assert_eq!(rows[0].name, "z");
        sort_usage(
            None,
            &mut rows,
            false,
            Some(&Sort {
                column: "RAM MiB".into(),
                descending: false,
            }),
        );
        assert_eq!(rows[0].name, "a");
    }

    #[test]
    fn qualified_views_override_aliases_and_explorer_defaults_without_changing_other_views() {
        let config = Config::parse(
            "views:
  pods:
    columns: [NAME]
  v1/pods:
    columns: [NAMESPACE, NAME, STATUS]
  explorer:
    columns: [NAME, SUMMARY]
  karpenter.sh/v1/nodepools:
    columns: [NAME, {name: CPU LIMIT, path: /spec/limits/cpu}]
  metrics/namespaces:
    columns: [NAMESPACE, CPU, MEMORY]
",
        )
        .unwrap();
        let headers = |view: &View| {
            view.columns
                .iter()
                .map(|column| column.header().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            headers(config.resource(Kind::Pods, &ty()).unwrap()),
            ["NAMESPACE", "NAME", "STATUS"]
        );
        assert!(config.resource(Kind::Nodes, &ty()).is_none());
        assert_eq!(
            headers(config.resource(Kind::Custom, &ty()).unwrap()),
            ["NAME", "CPU LIMIT"]
        );
        let mut other = ty();
        other.version = "v1beta1".into();
        assert_eq!(
            headers(config.resource(Kind::Custom, &other).unwrap()),
            ["NAME", "SUMMARY"]
        );
        assert_eq!(
            headers(config.metrics(1).unwrap()),
            ["NAMESPACE", "CPU cores", "RAM MiB"]
        );
        assert!(config.metrics(0).is_none());
    }

    #[test]
    fn invalid_configuration_is_rejected_instead_of_silently_using_defaults() {
        for yaml in [
            "views:\n  pods: {columns: []}",
            "views:\n  pods: {columns: [NAME, TYPO]}",
            "views:\n  pods: {columns: [NAME, NAME]}",
            "views:\n  pods: {columns: [NAME, {name: NAME, path: /spec/nodeName}]}",
            "views:\n  pods: {columns: [NAME], sortColumn: AGE:desc}",
            "views:\n  pods: {columns: [NAME]}\n  pods: {columns: [STATUS]}",
            "views:\n  overview: {columns: [NAME]}",
            "views:\n  metrics/pod: {columns: [NAME]}",
            "views:\n  metrics/pods: {columns: [STATUS]}",
            "views:\n  pods: {columns: [CPU]}",
            "views:\n  metrics/pods: {columns: [{name: TEST, path: /name}]}",
            "views:\n  pods: {columns: [{name: TEST, path: spec/nodeName}]}",
            "views:\n  pods: {columns: [{name: TEST, path: '/metadata/labels/a~2b'}]}",
            "views:\n  pods: {columns: [{name: TEST, path: /name, command: id}]}",
        ] {
            assert!(Config::parse(yaml).is_err(), "Accepted {yaml}");
        }
        let columns = (0..17)
            .map(|i| format!("{{name: FIELD{i}, path: /field{i}}}"))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(Config::parse(&format!("views:\n  pods:\n    columns: [{columns}]")).is_err());
        assert!(Config::parse(&" ".repeat(65537)).is_err());
    }

    #[test]
    fn explicit_configuration_paths_are_loaded_or_reported_as_errors() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("views.yaml");
        assert!(Config::load(Some(&path)).is_err());
        std::fs::write(&path, "views:\n  pods: {columns: [NAME]}").unwrap();
        assert!(
            Config::load(Some(&path))
                .unwrap()
                .resource(Kind::Pods, &ty())
                .is_some()
        );
        std::fs::write(&path, "views: invalid").unwrap();
        assert!(format!("{:#}", Config::load(Some(&path)).err().unwrap()).contains("views.yaml"));
        std::fs::write(&path, " ".repeat(65537)).unwrap();
        assert!(Config::load(Some(&path)).is_err());
    }

    #[test]
    fn columns_read_pod_fields_in_order_and_handle_missing_or_inapplicable_values() {
        let raw = json!({
            "apiVersion":"v1", "kind":"Pod",
            "metadata":{"name":"api", "uid":"p1", "namespace":"apps"},
            "spec":{"nodeName":"worker-1", "containers":[{"name":"web"},{"name":"proxy"}]},
            "status":{"phase":"Running","containerStatuses":[
                {"ready":true,"restartCount":2},{"ready":false,"restartCount":1}
            ]}
        });
        let row = crate::model::resources(Kind::Pods, json!({"items":[raw]}))
            .unwrap()
            .remove(0);
        let columns = [
            Builtin::Name,
            Builtin::Namespace,
            Builtin::Ready,
            Builtin::Restarts,
            Builtin::Node,
            Builtin::Version,
        ];
        let values = columns.map(|column| Column::Builtin(column).resource(&row));
        assert_eq!(values, ["api", "apps", "1/2", "3", "worker-1", "-"]);
        let mut pending = row.clone();
        pending.raw["status"] = json!({"phase":"Pending"});
        assert_eq!(Column::Builtin(Builtin::Restarts).resource(&pending), "-");
        assert_eq!(Column::Builtin(Builtin::Ready).resource(&pending), "0/2");
    }

    #[test]
    fn custom_fields_use_json_pointer_escapes_and_keep_table_cells_single_line() {
        let config = Config::parse(
            "views:
  pods:
    columns:
      - {name: TEAM, path: /metadata/labels/example.org~1team}
      - {name: ENABLED, path: /spec/enabled}
      - {name: MISSING, path: /spec/absent}
      - {name: OBJECT, path: /spec}
",
        )
        .unwrap();
        let mut row = crate::model::demo_resources(Kind::Pods, None).remove(0);
        row.raw["metadata"]["labels"]["example.org/team"] = json!("one\n\ttwo\u{1b}");
        row.raw["spec"]["enabled"] = json!(false);
        let columns = &config.resource(Kind::Pods, &ty()).unwrap().columns;
        assert_eq!(
            columns
                .iter()
                .map(|column| column.resource(&row))
                .collect::<Vec<_>>(),
            ["one  two ", "false", "-", "{object}"]
        );
    }

    #[test]
    fn age_handles_unit_boundaries_offsets_and_unavailable_timestamps() {
        let now = OffsetDateTime::parse("2026-12-17T12:00:00Z", &Rfc3339).unwrap();
        for (elapsed, expected) in [
            (0, "0s"),
            (59, "59s"),
            (60, "1m"),
            (3599, "59m"),
            (3600, "1h"),
            (86400, "1d"),
        ] {
            let created = now - time::Duration::seconds(elapsed);
            let value = json!(created.format(&Rfc3339).unwrap());
            assert_eq!(age(Some(&value), now), expected);
        }
        assert_eq!(age(Some(&json!("2026-12-17T13:00:00+01:00")), now), "0s");
        assert_eq!(age(Some(&json!("2026-12-18T12:00:00Z")), now), "-");
        assert_eq!(age(Some(&json!("invalid")), now), "-");
        assert_eq!(age(None, now), "-");
    }

    #[test]
    fn metric_columns_preserve_units_and_namespace_aggregation_identity() {
        let row = Usage {
            name: "api".into(),
            namespace: Some("apps".into()),
            cpu_cores: 0.125,
            memory_bytes: 1048576.0 * 12.5,
            timestamp: "sample".into(),
            window: "30s".into(),
        };
        assert_eq!(Column::Builtin(Builtin::Cpu).usage(&row, false), "0.125");
        assert_eq!(Column::Builtin(Builtin::Memory).usage(&row, false), "12.5");
        let namespace = crate::metrics::namespace_usage(&[row]).remove(0);
        assert_eq!(
            Column::Builtin(Builtin::Namespace).usage(&namespace, true),
            "apps"
        );
        assert_eq!(
            Column::Builtin(Builtin::Window).usage(&namespace, true),
            "-"
        );
    }
}
