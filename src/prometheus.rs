use std::{
    io::Read,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use clap::Args;
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::Value;
use url::Url;

use crate::metrics::{Availability, History, HistoryRange, Point, TimeSeries, now};

#[derive(Args, Clone, Default)]
pub struct PrometheusArgs {
    /// Prometheus base URL; queried by the Rust backend, never the browser
    #[arg(long, requires = "prometheus_context")]
    pub prometheus_url: Option<Url>,
    /// Kubernetes context associated with this Prometheus endpoint
    #[arg(long, requires = "prometheus_url")]
    pub prometheus_context: Option<String>,
    /// Optional exact Prometheus `cluster` label (required for shared endpoints)
    #[arg(long, requires = "prometheus_url")]
    pub prometheus_cluster: Option<String>,
    /// Optional PEM CA bundle for the Prometheus HTTPS connection
    #[arg(long, requires = "prometheus_url")]
    pub prometheus_ca: Option<PathBuf>,
    /// Optional Grafana dashboard URL for this same context
    #[arg(long, requires = "prometheus_url")]
    pub grafana_url: Option<Url>,
}

#[derive(Clone, Default)]
pub struct Config {
    args: PrometheusArgs,
    token: Option<String>,
}

fn validate_url(url: &Url) -> Result<()> {
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        "Metrics URLs must use HTTP or HTTPS"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Do not put credentials in metrics URLs; use KUBE_COMMANDER_PROMETHEUS_TOKEN"
    );
    ensure!(
        url.fragment().is_none(),
        "Metrics URLs must not contain a fragment"
    );
    Ok(())
}

impl Config {
    pub fn new(args: PrometheusArgs) -> Result<Self> {
        for url in [&args.prometheus_url, &args.grafana_url]
            .into_iter()
            .flatten()
        {
            validate_url(url)?;
        }
        if let Some(url) = &args.prometheus_url {
            ensure!(
                url.query().is_none(),
                "Prometheus base URL must not contain query parameters"
            );
        }
        let token = match std::env::var("KUBE_COMMANDER_PROMETHEUS_TOKEN") {
            Ok(token) => {
                ensure!(
                    !token.is_empty(),
                    "KUBE_COMMANDER_PROMETHEUS_TOKEN is empty"
                );
                Some(token)
            }
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(error).context("Cannot read Prometheus token"),
        };
        if token.is_some()
            && let Some(url) = &args.prometheus_url
        {
            ensure!(
                url.scheme() == "https"
                    || matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
                "Prometheus bearer tokens require HTTPS (except localhost)"
            );
        }
        Ok(Self { args, token })
    }

    pub fn history(&self, context: &str, range: HistoryRange, cancelled: &AtomicBool) -> History {
        let matches = self.args.prometheus_context.as_deref() == Some(context);
        let series = if !matches {
            Availability::Unavailable { reason: "Prometheus is not configured for this context. Start with --prometheus-url URL --prometheus-context CONTEXT; add --prometheus-cluster LABEL for shared endpoints.".into() }
        } else {
            Availability::from_result(self.query_all(range, cancelled))
        };
        History {
            range,
            series,
            grafana_url: matches
                .then(|| self.args.grafana_url.as_ref().map(ToString::to_string))
                .flatten(),
        }
    }

    fn query_all(&self, range: HistoryRange, cancelled: &AtomicBool) -> Result<Vec<TimeSeries>> {
        let base = self
            .args
            .prometheus_url
            .as_ref()
            .context("No Prometheus endpoint configured")?;
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .redirect(Policy::none());
        if let Some(path) = &self.args.prometheus_ca {
            let pem = std::fs::read(path).context("Cannot read Prometheus CA bundle")?;
            for certificate in reqwest::Certificate::from_pem_bundle(&pem)
                .context("Invalid Prometheus PEM CA bundle")?
            {
                builder = builder.add_root_certificate(certificate);
            }
        }
        let client = builder.build().context("Cannot create Prometheus client")?;
        let queries = queries(self.args.prometheus_cluster.as_deref());
        let end = now();
        let mut url = base.clone();
        url.set_path(&format!(
            "{}/api/v1/query_range",
            base.path().trim_end_matches('/')
        ));
        let mut result = Vec::new();
        for (label, unit, query) in queries {
            ensure!(
                !cancelled.load(Ordering::Relaxed),
                "Prometheus read cancelled"
            );
            let samples = Availability::from_result((|| {
                let mut request = client.get(url.clone()).query(&[
                    ("query", query.clone()),
                    ("start", (end - range.seconds()).to_string()),
                    ("end", end.to_string()),
                    ("step", (range.seconds() / 120).to_string()),
                    ("timeout", "5s".into()),
                ]);
                if let Some(token) = &self.token {
                    request = request.bearer_auth(token);
                }
                let response = request
                    .send()
                    .map_err(|e| anyhow!("Prometheus request failed: {}", e.without_url()))?;
                let status = response.status();
                ensure!(
                    status.is_success(),
                    "Prometheus returned HTTP {status}; check endpoint, authentication and permissions"
                );
                let mut bytes = Vec::new();
                response
                    .take(2 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .context("Cannot read Prometheus response")?;
                ensure!(
                    bytes.len() <= 2 * 1024 * 1024,
                    "Prometheus response exceeds 2 MiB"
                );
                parse_matrix(serde_json::from_slice(&bytes).context("Invalid Prometheus JSON")?)
            })());
            result.push(TimeSeries {
                label: label.into(),
                unit: unit.into(),
                query,
                samples,
            });
        }
        Ok(result)
    }
}

pub fn queries(cluster: Option<&str>) -> Vec<(&'static str, &'static str, String)> {
    let label = cluster.map(|value| {
        format!(
            "cluster={}",
            serde_json::to_string(value).expect("label string")
        )
    });
    let selector = |extra: &str| {
        let entries = [label.as_deref(), (!extra.is_empty()).then_some(extra)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(",");
        format!("{{{entries}}}")
    };
    let cpu = selector("mode=\"idle\"");
    let memory = selector("");
    let network = selector("device!=\"lo\"");
    let disk = selector("fstype!~\"tmpfs|devtmpfs|overlay|squashfs\",mountpoint=\"/\"");
    vec![
        (
            "CPU busy",
            "%",
            format!("100 * (1 - avg(rate(node_cpu_seconds_total{cpu}[5m])))"),
        ),
        (
            "Memory used",
            "GiB",
            format!(
                "sum(node_memory_MemTotal_bytes{memory} - node_memory_MemAvailable_bytes{memory}) / 1073741824"
            ),
        ),
        (
            "Network receive",
            "MiB/s",
            format!("sum(rate(node_network_receive_bytes_total{network}[5m])) / 1048576"),
        ),
        (
            "Network transmit",
            "MiB/s",
            format!("sum(rate(node_network_transmit_bytes_total{network}[5m])) / 1048576"),
        ),
        (
            "Disk used",
            "%",
            format!(
                "100 * (1 - sum(node_filesystem_avail_bytes{disk}) / sum(node_filesystem_size_bytes{disk}))"
            ),
        ),
    ]
}

pub fn parse_matrix(value: Value) -> Result<Vec<Point>> {
    ensure!(
        value["status"] == "success",
        "Prometheus query failed: {}",
        value["error"].as_str().unwrap_or("unknown error")
    );
    if let Some(warnings) = value.get("warnings").and_then(Value::as_array) {
        ensure!(
            warnings.is_empty(),
            "Prometheus returned warnings: {warnings:?}"
        );
    }
    ensure!(
        value["data"]["resultType"] == "matrix",
        "Prometheus did not return a range matrix"
    );
    let result = value["data"]["result"]
        .as_array()
        .context("Missing Prometheus result")?;
    ensure!(
        !result.is_empty(),
        "No samples for this query. Check node-exporter, metric names and cluster label."
    );
    ensure!(
        result.len() == 1,
        "Expected one aggregate series, received {}",
        result.len()
    );
    let values = result[0]["values"]
        .as_array()
        .context("Missing Prometheus values")?;
    let mut points = Vec::new();
    for pair in values {
        let timestamp = pair[0]
            .as_f64()
            .filter(|v| v.is_finite())
            .context("Invalid Prometheus timestamp")?;
        let raw = pair[1].as_str().context("Invalid Prometheus sample")?;
        let number = raw
            .parse::<f64>()
            .context("Invalid Prometheus numeric value")?;
        points.push(Point {
            timestamp,
            value: number.is_finite().then_some(number),
        });
    }
    ensure!(
        points.iter().any(|point| point.value.is_some()),
        "Prometheus returned no finite samples"
    );
    ensure!(
        points
            .windows(2)
            .all(|pair| pair[0].timestamp < pair[1].timestamp),
        "Prometheus timestamps are not ordered"
    );
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_and_nonfinite_samples_are_not_zeroes() {
        assert!(
            parse_matrix(json!({"status":"success","data":{"resultType":"matrix","result":[]}}))
                .is_err()
        );
        let points = parse_matrix(json!({"status":"success","data":{"resultType":"matrix","result":[{"values":[[1,"NaN"],[2,"2.5"]]}]}})).unwrap();
        assert_eq!(points[0].value, None);
        assert_eq!(points[1].value, Some(2.5));
        assert!(parse_matrix(json!({"status":"error","error":"denied"})).is_err());
    }

    #[test]
    fn shared_endpoint_queries_are_scoped_and_labels_are_escaped() {
        for (_, _, query) in queries(Some("stage\"west")) {
            assert!(query.contains("cluster=\"stage\\\"west\""));
        }
    }

    #[test]
    fn context_switch_cannot_relabel_another_clusters_history() {
        let config = Config {
            args: PrometheusArgs {
                prometheus_context: Some("stage".into()),
                ..Default::default()
            },
            token: None,
        };
        let history = config.history("prod", HistoryRange::Hour, &AtomicBool::new(false));
        assert!(history.series.data().is_none());
        assert!(history.grafana_url.is_none());
        assert!(validate_url(&Url::parse("https://user:secret@example.invalid").unwrap()).is_err());
    }

    #[test]
    fn queries_a_configured_prometheus_over_http_without_a_cluster() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                while !bytes.windows(4).any(|s| s == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                }
                requests.push(String::from_utf8(bytes).unwrap());
                let body = r#"{"status":"success","data":{"resultType":"matrix","result":[{"values":[[1,"1.5"],[2,"2"]]}]}}"#;
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            }
            requests
        });
        let config = Config {
            args: PrometheusArgs {
                prometheus_url: Some(Url::parse(&format!("http://{address}/prom")).unwrap()),
                prometheus_context: Some("offline".into()),
                prometheus_cluster: Some("west".into()),
                ..Default::default()
            },
            token: Some("offline-test-token".into()),
        };
        let history = config.history("offline", HistoryRange::SixHours, &AtomicBool::new(false));
        let series = history.series.data().expect("history series");
        assert_eq!(series.len(), 5);
        assert!(
            series
                .iter()
                .all(|s| s.samples.data().is_some_and(|p| p.len() == 2))
        );
        for request in server.join().unwrap() {
            assert!(request.starts_with("GET /prom/api/v1/query_range?"));
            assert!(request.contains("cluster%3D%22west%22"));
            assert!(request.contains("step=180"));
            assert!(
                request
                    .to_lowercase()
                    .contains("authorization: bearer offline-test-token")
            );
        }
    }
}
