use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub theme: Option<crate::theme::Theme>,
    pub views: crate::views::Config,
    pub sorts: BTreeMap<String, crate::views::Sort>,
    pub show_command_log: bool,
    pub inspector_raw: bool,
    pub inspector_percent: Option<u16>,
    pub split: bool,
}

impl Preferences {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.inspector_percent
                .is_none_or(|width| (20..=80).contains(&width)),
            "Inspector width must be between 20 and 80 percent"
        );
        crate::views::Config::parse(&serde_yaml_ng::to_string(&self.views)?)?;
        ensure!(
            self.sorts.len() <= 128
                && self.sorts.iter().all(|(name, sort)| name.len() <= 253
                    && sort.column.len() <= 64
                    && !name
                        .chars()
                        .chain(sort.column.chars())
                        .any(char::is_control)),
            "Invalid saved sorting preferences"
        );
        Ok(())
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot read preferences {}", path.display()));
            }
        };
        let mut source = String::new();
        file.take(65537).read_to_string(&mut source)?;
        ensure!(source.len() <= 65536, "Preferences exceed 64 KiB");
        let value: Self = serde_json::from_str(&source).context("Invalid UI preferences")?;
        value.validate()?;
        Ok(value)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let source = serde_json::to_vec_pretty(self)?;
        ensure!(source.len() <= 65536, "Preferences exceed 64 KiB");
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Cannot create {}", parent.display()))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&source)?;
        file.as_file().sync_all()?;
        file.persist(path)
            .with_context(|| format!("Cannot save preferences {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preferences_round_trip_and_invalid_changes_preserve_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        let prefs = Preferences {
            theme: Some(crate::theme::Theme::LinearLight),
            inspector_percent: Some(55),
            split: true,
            ..Default::default()
        };
        prefs.save(&path).unwrap();
        let restored = Preferences::load(Some(&path)).unwrap();
        assert_eq!(restored.theme, prefs.theme);
        assert_eq!(restored.inspector_percent, Some(55));
        assert!(restored.split);
        let before = std::fs::read(&path).unwrap();
        let bad = Preferences {
            inspector_percent: Some(99),
            ..prefs
        };
        assert!(bad.save(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}
