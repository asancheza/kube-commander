use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::model::Resource;

pub type Limits = BTreeMap<String, String>;

pub fn limits(resource: &Resource) -> Result<Limits> {
    match resource.raw.pointer("/spec/hard") {
        None | Some(serde_json::Value::Null) => Ok(BTreeMap::new()),
        Some(value) => {
            serde_json::from_value(value.clone()).context("Quota limits must be quantity strings")
        }
    }
}

pub fn validate(hard: &Limits) -> Result<()> {
    ensure!(
        !hard.is_empty(),
        "Keep at least one limit; deleting a quota is not part of this editor"
    );
    ensure!(hard.len() <= 128, "At most 128 quota limits can be edited");
    for (key, value) in hard {
        ensure!(
            !key.is_empty()
                && key.len() <= 253
                && !key.starts_with('-')
                && key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"./_-".contains(&c)),
            "Invalid resource key: {key}"
        );
        ensure!(
            value.len() <= 64 && crate::metrics::quantity(value)? >= 0.0,
            "Invalid nonnegative quantity for {key}"
        );
    }
    Ok(())
}

pub fn review(resource: &Resource, hard: &Limits) -> Result<String> {
    let old = limits(resource)?;
    let keys: BTreeSet<_> = old.keys().chain(hard.keys()).collect();
    let mut result = String::from(
        "Only spec.hard changes. Usage, scopes and scope selectors are not edited.\nGitOps/controller-managed quotas may be reverted; prefer changing their source in Git.\nLowering a limit does not evict existing pods; it can block new admissions.\n\n",
    );
    for key in keys {
        let before = old.get(key).map(String::as_str).unwrap_or("(none)");
        let after = hard.get(key).map(String::as_str).unwrap_or("(removed)");
        result.push_str(&format!("{key}: {before} -> {after}\n"));
    }
    Ok(result)
}

#[derive(Clone, Copy)]
pub enum Field {
    Key,
    Value,
}

pub struct Editor {
    pub entries: Vec<(String, String)>,
    pub selected: usize,
    pub editing: Option<Field>,
    pub input: String,
    pub cursor: usize,
    pub error: String,
}

impl Editor {
    pub fn new(resource: &Resource) -> Result<Self> {
        Ok(Self {
            entries: limits(resource)?.into_iter().collect(),
            selected: 0,
            editing: None,
            input: String::new(),
            cursor: 0,
            error: String::new(),
        })
    }

    fn begin(&mut self, field: Field) {
        if let Some((key, value)) = self.entries.get(self.selected) {
            self.input = match field {
                Field::Key => key,
                Field::Value => value,
            }
            .clone();
            self.cursor = self.input.len();
            self.editing = Some(field);
        }
    }

    fn commit(&mut self) {
        if let Some(field) = self.editing.take()
            && let Some((key, value)) = self.entries.get_mut(self.selected)
        {
            match field {
                Field::Key => {
                    *key = self.input.clone();
                    self.begin(Field::Value);
                }
                Field::Value => *value = self.input.clone(),
            }
        }
    }

    pub fn hard(&mut self) -> Result<Limits> {
        self.commit();
        let mut hard = BTreeMap::new();
        for (key, value) in &self.entries {
            ensure!(
                hard.insert(key.clone(), value.clone()).is_none(),
                "Duplicate quota key: {key}"
            );
        }
        validate(&hard)?;
        Ok(hard)
    }

    pub fn key(&mut self, key: KeyEvent) -> Result<()> {
        self.error.clear();
        if self.editing.is_some() {
            match key.code {
                KeyCode::Enter => self.commit(),
                KeyCode::Left => {
                    self.cursor = self.input[..self.cursor]
                        .char_indices()
                        .last()
                        .map_or(0, |(i, _)| i)
                }
                KeyCode::Right => {
                    self.cursor += self.input[self.cursor..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8)
                }
                KeyCode::Home => self.cursor = 0,
                KeyCode::End => self.cursor = self.input.len(),
                KeyCode::Backspace if self.cursor > 0 => {
                    let previous = self.input[..self.cursor]
                        .char_indices()
                        .last()
                        .map_or(0, |(i, _)| i);
                    self.input.drain(previous..self.cursor);
                    self.cursor = previous;
                }
                KeyCode::Delete if self.cursor < self.input.len() => {
                    self.input.remove(self.cursor);
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.input.clear();
                    self.cursor = 0;
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    ensure!(
                        ch.is_ascii(),
                        "Quota keys and quantities must use ASCII characters"
                    );
                    ensure!(
                        self.input.len() + ch.len_utf8() <= 256,
                        "Field exceeds 256 bytes"
                    );
                    self.input.insert(self.cursor, ch);
                    self.cursor += ch.len_utf8();
                }
                _ => {}
            }
        } else {
            match key.code {
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1))
                }
                KeyCode::Enter => self.begin(Field::Value),
                KeyCode::Char('k') => self.begin(Field::Key),
                KeyCode::Char('a') => {
                    ensure!(self.entries.len() < 128, "At most 128 limits");
                    self.entries.push((String::new(), String::new()));
                    self.selected = self.entries.len() - 1;
                    self.begin(Field::Key);
                }
                KeyCode::Delete => {
                    if self.selected < self.entries.len() {
                        self.entries.remove(self.selected);
                    }
                    self.selected = self.selected.min(self.entries.len().saturating_sub(1));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_quantities_and_rejects_empty_negative_and_duplicate_limits() {
        let quota =
            crate::model::demo_resources(crate::model::Kind::ResourceQuotas, None).remove(0);
        let mut editor = Editor::new(&quota).unwrap();
        editor
            .entries
            .push(("requests.memory".into(), "8Gi".into()));
        assert!(editor.hard().is_err());
        assert!(validate(&BTreeMap::from([("pods".into(), "-1".into())])).is_err());
        assert!(validate(&BTreeMap::from([("pods".into(), "NaN".into())])).is_err());
        assert!(validate(&BTreeMap::new()).is_err());
        assert!(validate(&BTreeMap::from([("requests.cpu".into(), "1500m".into())])).is_ok());
        editor.entries = vec![("requests.cpu".into(), "2".into())];
        editor
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        editor
            .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
            .unwrap();
        editor
            .key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(editor.hard().unwrap()["requests.cpu"], "4");
    }
}
