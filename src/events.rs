//! Event normalization. Reason and `kind/name` resource filters are case-insensitive
//! substrings; namespace selection belongs to the caller. Unknown times are excluded
//! when a time window is requested, and otherwise marked in normalized metadata.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::model::Resource;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub event_type: Option<String>,
    pub resource: Option<String>,
    pub reason: Option<String>,
    pub since_seconds: Option<u64>,
}

impl Filter {
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("event_type", &self.event_type),
            ("resource", &self.resource),
            ("reason", &self.reason),
        ] {
            if let Some(value) = value {
                ensure!(
                    !value.trim().is_empty()
                        && value.len() <= 256
                        && !value.chars().any(char::is_control),
                    "{name} must contain 1–256 control-free bytes"
                );
            }
        }
        if let Some(event_type) = &self.event_type {
            ensure!(
                matches!(event_type.as_str(), "Normal" | "Warning"),
                "event_type must be Normal or Warning"
            );
        }
        if let Some(seconds) = self.since_seconds {
            ensure!(
                seconds <= 31_536_000,
                "since_seconds must be at most one year"
            );
        }
        Ok(())
    }
}

fn field<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

fn latest_time(event: &Value) -> Result<Option<OffsetDateTime>> {
    let mut latest = None;
    for pointer in [
        "/series/lastObservedTime",
        "/lastTimestamp",
        "/deprecatedLastTimestamp",
        "/eventTime",
        "/firstTimestamp",
        "/deprecatedFirstTimestamp",
    ] {
        if let Some(value) = event.pointer(pointer).filter(|v| !v.is_null()) {
            let text = value
                .as_str()
                .with_context(|| format!("Event {pointer} must be a timestamp string"))?;
            // Kubernetes legacy timestamps may be empty when no observation is known.
            if text.is_empty() {
                continue;
            }
            let timestamp = OffsetDateTime::parse(text, &Rfc3339)
                .with_context(|| format!("Invalid event timestamp at {pointer}: {text}"))?;
            let timestamp = timestamp.to_offset(time::UtcOffset::UTC);
            latest = Some(latest.map_or(timestamp, |previous: OffsetDateTime| {
                previous.max(timestamp)
            }));
        }
    }
    if latest.is_none()
        && let Some(value) = event
            .pointer("/metadata/creationTimestamp")
            .filter(|value| !value.is_null())
    {
        let text = value
            .as_str()
            .context("Event creationTimestamp must be a timestamp string")?;
        if !text.is_empty() {
            latest = Some(
                OffsetDateTime::parse(text, &Rfc3339)
                    .context("Invalid event metadata.creationTimestamp")?
                    .to_offset(time::UtcOffset::UTC),
            );
        }
    }
    Ok(latest)
}

fn matches_text(value: &str, filter: &Option<String>) -> bool {
    filter
        .as_ref()
        .is_none_or(|query| value.to_lowercase().contains(&query.to_lowercase()))
}

/// Preserve source fields and add `raw.eventBrowser` with normalized time/count.
/// Observation timestamps take precedence over the creation-time fallback.
pub fn list(value: Value, filter: &Filter, now: OffsetDateTime) -> Result<Vec<Resource>> {
    filter.validate()?;
    ensure!(
        value.get("status").and_then(Value::as_str) != Some("Failure"),
        "Kubernetes returned an error: {value}"
    );
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .context("Events response must be a Kubernetes List with an items array")?;
    let mut rows = Vec::new();
    for event in items {
        ensure!(event.is_object(), "Event list item must be an object");
        if let Some(kind) = event.get("kind") {
            ensure!(kind == "Event", "Expected Event, got {kind}");
        }
        let name = field(event, "/metadata/name")
            .filter(|name| !name.is_empty())
            .context("Event has no metadata.name")?;
        let namespace = field(event, "/metadata/namespace").map(str::to_owned);
        let status = field(event, "/type").context("Event has no type")?;
        ensure!(
            matches!(status, "Normal" | "Warning"),
            "Unknown event type: {status}"
        );
        let reason = field(event, "/reason").context("Event has no reason")?;
        let reference = event
            .get("regarding")
            .or_else(|| event.get("involvedObject"))
            .context("Event has no regarding or involvedObject")?;
        let resource_kind = field(reference, "/kind").context("Event resource has no kind")?;
        let resource_name = field(reference, "/name").context("Event resource has no name")?;
        let resource = format!("{resource_kind}/{resource_name}");
        let message = field(event, "/note")
            .or_else(|| field(event, "/message"))
            .unwrap_or("");
        let timestamp = latest_time(event)?;
        let count_value = ["/series/count", "/count", "/deprecatedCount"]
            .into_iter()
            .find_map(|pointer| event.pointer(pointer).filter(|value| !value.is_null()));
        let count = match count_value {
            Some(value) => value
                .as_u64()
                .context("Event count must be a nonnegative integer")?,
            None => 1,
        };
        if filter
            .event_type
            .as_ref()
            .is_some_and(|kind| kind != status)
            || !matches_text(reason, &filter.reason)
            || !matches_text(&resource, &filter.resource)
        {
            continue;
        }
        if let Some(seconds) = filter.since_seconds {
            let Some(timestamp) = timestamp else {
                continue;
            };
            let age = now - timestamp;
            if age.is_negative() || age > time::Duration::seconds(seconds as i64) {
                continue;
            }
        }
        let time_text = timestamp.map(|time| time.format(&Rfc3339)).transpose()?;
        let mut raw = event.clone();
        raw["eventBrowser"] = json!({
            "resource": resource,
            "reason": reason,
            "message": message,
            "count": count,
            "latestTimestamp": time_text,
            "timestampKnown": timestamp.is_some(),
            "timeFilterPolicy": "Unknown timestamps are excluded from requested time windows; future timestamps are excluded.",
            "textFilterPolicy": "Case-insensitive substring on reason and kind/name."
        });
        let uid = field(event, "/metadata/uid")
            .filter(|uid| !uid.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("event:{}/{name}", namespace.as_deref().unwrap_or("")));
        rows.push((
            timestamp,
            Resource {
                name: name.to_owned(),
                namespace,
                uid,
                status: status.to_owned(),
                summary: format!(
                    "{reason} · {resource} · {count}× · {} · {message}",
                    time_text.as_deref().unwrap_or("unknown time")
                ),
                raw,
            },
        ));
    }
    rows.sort_by(|(left_time, left), (right_time, right)| {
        right_time
            .cmp(left_time)
            .then_with(|| left.identity().cmp(&right.identity()))
            .then_with(|| left.uid.cmp(&right.uid))
    });
    Ok(rows.into_iter().map(|(_, row)| row).collect())
}

pub fn demo(filter: &Filter, namespace: Option<&str>) -> Result<Vec<Resource>> {
    let now = OffsetDateTime::now_utc();
    let items = [
        ("default", "demo-scheduled", "Normal", "Scheduled", "web-0", 30),
        ("payments", "demo-backoff", "Warning", "BackOff", "checkout-0", 90),
        ("payments", "demo-pulled", "Normal", "Pulled", "checkout-0", 150),
    ]
    .into_iter()
    .filter(|(ns, ..)| namespace.is_none_or(|selected| selected == *ns))
    .map(|(ns, name, event_type, reason, resource_name, seconds)| {
        Ok(json!({
            "apiVersion": "v1", "kind": "Event",
            "metadata": {"name": name, "namespace": ns, "uid": format!("demo-event-{name}")},
            "type": event_type, "reason": reason,
            "involvedObject": {"kind": "Pod", "name": resource_name, "namespace": ns},
            "message": if event_type == "Warning" { "Container restart back-off" } else { "Pod lifecycle progressing" },
            "count": if event_type == "Warning" { 4 } else { 1 },
            "lastTimestamp": (now - time::Duration::seconds(seconds)).format(&Rfc3339)?
        }))
    })
    .collect::<Result<Vec<_>>>()?;
    list(json!({"kind": "List", "items": items}), filter, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> OffsetDateTime {
        OffsetDateTime::parse("2026-12-19T12:00:00Z", &Rfc3339).unwrap()
    }

    fn core() -> Value {
        json!({
            "apiVersion":"v1", "kind":"Event",
            "metadata":{"name":"scheduled", "namespace":"default", "uid":"core"},
            "type":"Normal", "reason":"Scheduled", "message":"Assigned node",
            "involvedObject":{"kind":"Pod", "name":"web"},
            "lastTimestamp":"2026-12-19T11:59:00Z", "count":2
        })
    }

    fn repeated() -> Value {
        json!({
            "apiVersion":"events.k8s.io/v1", "kind":"Event",
            "metadata":{"name":"backoff", "namespace":"payments", "uid":"repeated"},
            "type":"Warning", "reason":"BackOff", "note":"Retrying",
            "regarding":{"kind":"Pod", "name":"checkout"},
            "eventTime":"2026-12-19T10:00:00Z",
            "deprecatedLastTimestamp":"2026-12-19T11:58:00Z",
            "series":{"count":8, "lastObservedTime":"2026-12-19T06:59:30-05:00"}
        })
    }

    #[test]
    fn normalizes_versions_and_latest_repeated_observation() {
        let rows = list(
            json!({"items":[core(), repeated()]}),
            &Filter::default(),
            now(),
        )
        .unwrap();
        assert_eq!(rows[0].uid, "repeated");
        assert_eq!(rows[0].raw["eventBrowser"]["count"], 8);
        assert_eq!(rows[0].raw["eventBrowser"]["message"], "Retrying");
        assert_eq!(
            rows[0].raw["eventBrowser"]["latestTimestamp"],
            "2026-12-19T11:59:30Z"
        );
        assert_eq!(rows[1].status, "Normal");
        assert!(rows[1].summary.contains("Assigned node"));
        let mut event = repeated();
        event["deprecatedLastTimestamp"] = json!("2026-12-19T11:59:50Z");
        assert_eq!(
            latest_time(&event).unwrap(),
            Some(now() - time::Duration::seconds(10))
        );
        event["metadata"]["creationTimestamp"] = json!("2026-12-19T12:00:00Z");
        assert_eq!(
            latest_time(&event).unwrap(),
            Some(now() - time::Duration::seconds(10))
        );
        let mut legacy = core();
        legacy["count"] = Value::Null;
        legacy["deprecatedCount"] = json!(5);
        legacy["lastTimestamp"] = Value::Null;
        legacy["metadata"]["creationTimestamp"] = json!("2026-12-19T11:59:55Z");
        let rows = list(json!({"items":[legacy]}), &Filter::default(), now()).unwrap();
        assert_eq!(rows[0].raw["eventBrowser"]["count"], 5);
        assert_eq!(
            rows[0].raw["eventBrowser"]["latestTimestamp"],
            "2026-12-19T11:59:55Z"
        );
    }

    #[test]
    fn combines_all_filters_and_handles_unknown_time() {
        let mut unknown = core();
        unknown["metadata"]["name"] = json!("unknown");
        unknown.as_object_mut().unwrap().remove("lastTimestamp");
        let value = json!({"items":[unknown, core(), repeated()]});
        assert_eq!(
            list(value.clone(), &Filter::default(), now())
                .unwrap()
                .len(),
            3
        );
        let rows = list(value.clone(), &Filter::default(), now()).unwrap();
        assert_eq!(
            rows.last().unwrap().raw["eventBrowser"]["timestampKnown"],
            false
        );
        let filter = Filter {
            event_type: Some("Warning".into()),
            resource: Some("POD/CHECK".into()),
            reason: Some("back".into()),
            since_seconds: Some(30),
        };
        assert_eq!(list(value.clone(), &filter, now()).unwrap().len(), 1);
        assert_eq!(
            list(
                value.clone(),
                &Filter {
                    since_seconds: Some(29),
                    ..filter
                },
                now()
            )
            .unwrap()
            .len(),
            0
        );
        assert_eq!(
            list(
                value,
                &Filter {
                    since_seconds: Some(60),
                    ..Filter::default()
                },
                now()
            )
            .unwrap()
            .len(),
            2
        );
        let mut future = core();
        future["lastTimestamp"] = json!("2026-12-19T12:01:00Z");
        assert!(
            list(
                json!({"items":[future]}),
                &Filter {
                    since_seconds: Some(60),
                    ..Filter::default()
                },
                now()
            )
            .unwrap()
            .is_empty()
        );
        let mut current = core();
        current["lastTimestamp"] = json!("2026-12-19T12:00:00Z");
        assert_eq!(
            list(
                json!({"items":[current]}),
                &Filter {
                    since_seconds: Some(0),
                    ..Filter::default()
                },
                now()
            )
            .unwrap()
            .len(),
            1
        );
    }

    #[test]
    fn rejects_bad_filters_lists_and_timestamps() {
        assert!(
            Filter {
                event_type: Some("warning".into()),
                ..Filter::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Filter {
                reason: Some("bad\n".into()),
                ..Filter::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Filter {
                since_seconds: Some(u64::MAX),
                ..Filter::default()
            }
            .validate()
            .is_err()
        );
        assert!(serde_json::from_value::<Filter>(json!({"namespace":"default"})).is_err());
        assert!(list(json!({"items":{}}), &Filter::default(), now()).is_err());
        let mut invalid = core();
        invalid["lastTimestamp"] = json!("yesterday");
        assert!(list(json!({"items":[invalid]}), &Filter::default(), now()).is_err());
        assert!(list(json!({"items":[{}]}), &Filter::default(), now()).is_err());
    }

    #[test]
    fn demo_applies_namespace_and_current_relative_time() {
        let rows = demo(
            &Filter {
                since_seconds: Some(300),
                ..Filter::default()
            },
            Some("payments"),
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|row| row.namespace.as_deref() == Some("payments"))
        );
        assert!(rows.iter().any(|row| row.status == "Warning"));
    }
}
