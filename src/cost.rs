use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{io::Read, path::Path};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub source: String,
    pub as_of: Option<String>,
    #[serde(default)]
    pub rates: Vec<Rate>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rate {
    pub node: Option<String>,
    pub instance_type: Option<String>,
    pub spot: Option<bool>,
    pub hourly: f64,
}
impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let default = crate::config::default_path("costs.json");
        let Some(file) = path.or(default.as_deref()) else {
            return Ok(Self::default());
        };
        let source = match std::fs::File::open(file) {
            Ok(file) => file,
            Err(error) if path.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error).context("Cannot read node cost rates"),
        };
        let mut text = String::new();
        source.take(65537).read_to_string(&mut text)?;
        ensure!(text.len() <= 65536, "Cost rates exceed 64 KiB");
        let config: Self = serde_json::from_str(&text).context("Invalid node cost rates")?;
        ensure!(config.rates.len() <= 1000, "Too many cost rates");
        if !config.rates.is_empty() {
            ensure!(
                config.currency.len() == 3
                    && config.currency.bytes().all(|c| c.is_ascii_uppercase()),
                "Cost currency must be an uppercase ISO currency code"
            );
            ensure!(
                !config.source.trim().is_empty()
                    && config.source.len() <= 253
                    && !config.source.chars().any(char::is_control),
                "Cost rates require a source"
            );
            time::OffsetDateTime::parse(
                config
                    .as_of
                    .as_deref()
                    .context("Cost rates require as_of")?,
                &time::format_description::well_known::Rfc3339,
            )
            .context("as_of must be RFC3339")?;
        }
        let mut keys = std::collections::BTreeSet::new();
        for rate in &config.rates {
            ensure!(
                rate.hourly.is_finite() && rate.hourly >= 0. && (rate.hourly * 730.).is_finite(),
                "Hourly cost must be finite and nonnegative"
            );
            ensure!(
                rate.node.as_ref().is_some_and(|s| !s.is_empty())
                    || rate.instance_type.as_ref().is_some_and(|s| !s.is_empty()),
                "Rate needs node or instance_type"
            );
            ensure!(
                keys.insert((&rate.node, &rate.instance_type, rate.spot)),
                "Duplicate cost rate"
            );
        }
        Ok(config)
    }
    pub fn apply(&self, rows: &mut [crate::model::Resource]) {
        for row in rows {
            let instance = row
                .raw
                .pointer("/metadata/labels/node.kubernetes.io~1instance-type")
                .and_then(serde_json::Value::as_str);
            let capacity = row
                .raw
                .pointer("/metadata/labels/karpenter.sh~1capacity-type")
                .and_then(serde_json::Value::as_str);
            let spot = capacity.map(|s| s == "spot");
            let rate = self
                .rates
                .iter()
                .filter(|rate| {
                    rate.node.as_ref().is_none_or(|name| *name == row.name)
                        && rate
                            .instance_type
                            .as_deref()
                            .is_none_or(|ty| Some(ty) == instance)
                        && rate.spot.is_none_or(|value| Some(value) == spot)
                })
                .max_by_key(|rate| {
                    (
                        rate.node.is_some(),
                        rate.instance_type.is_some(),
                        rate.spot.is_some(),
                    )
                });
            row.raw["kubeCommanderCost"] = json!({"hourly":rate.map(|r| r.hourly),
                "monthly":rate.map(|r| r.hourly * 730.),"currency":self.currency,"source":self.source,
                "as_of":self.as_of,"instance_type":instance,"capacity_type":capacity,
                "basis":"Compute estimate, 730 hours/month; excludes storage, traffic, discounts and actual billing"});
            row.summary.push_str(&rate.map_or_else(
                || " · cost N/A (no matching rate)".into(),
                |rate| {
                    format!(
                        " · {} {:.4}/h · {:.2}/mo estimated",
                        self.currency,
                        rate.hourly,
                        rate.hourly * 730.
                    )
                },
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_prices_are_null_and_node_rates_override_instance_prices() {
        let mut rows = crate::model::demo_resources(crate::model::Kind::Nodes, None);
        Config::default().apply(&mut rows);
        assert!(rows[0].raw["kubeCommanderCost"]["hourly"].is_null());
        let config = Config {
            currency: "USD".into(),
            source: "test".into(),
            as_of: Some("2026-12-19T00:00:00Z".into()),
            rates: vec![Rate {
                node: Some(rows[0].name.clone()),
                instance_type: None,
                spot: None,
                hourly: 0.5,
            }],
        };
        config.apply(&mut rows);
        assert_eq!(rows[0].raw["kubeCommanderCost"]["monthly"], 365.);
        assert!(rows[1].raw["kubeCommanderCost"]["monthly"].is_null());
    }
}
