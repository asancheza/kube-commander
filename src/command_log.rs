use std::{
    collections::VecDeque,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
pub struct Record {
    pub id: u64,
    pub time: u64,
    pub command: String,
    pub outcome: &'static str,
    pub duration: Duration,
    started: Instant,
}

impl Record {
    pub fn elapsed(&self) -> Duration {
        if self.outcome == "RUN" {
            self.started.elapsed()
        } else {
            self.duration
        }
    }
}

#[derive(Clone)]
pub struct Log {
    records: tokio::sync::watch::Sender<VecDeque<Record>>,
    sequence: Arc<AtomicU64>,
}

impl Default for Log {
    fn default() -> Self {
        let (records, _) = tokio::sync::watch::channel(VecDeque::new());
        Self {
            records,
            sequence: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl Log {
    pub fn records(&self) -> tokio::sync::watch::Ref<'_, VecDeque<Record>> {
        self.records.borrow()
    }

    pub fn start(&self, command: &Command) -> Span {
        self.start_description(preview(command))
    }

    pub fn start_description(&self, command: String) -> Span {
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        self.records.send_modify(|records| {
            if records.len() == 100 {
                records.pop_front();
            }
            records.push_back(Record {
                id,
                time: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                command,
                outcome: "RUN",
                duration: Duration::ZERO,
                started: Instant::now(),
            });
        });
        Span {
            log: self.clone(),
            id,
            started: Instant::now(),
            finished: false,
        }
    }
}

pub struct Span {
    log: Log,
    id: u64,
    started: Instant,
    finished: bool,
}

impl Span {
    pub fn finish(self, success: bool) {
        self.complete(if success { "OK" } else { "ERROR" });
    }

    pub fn complete(mut self, outcome: &'static str) {
        self.update(outcome);
        self.finished = true;
    }

    fn update(&self, outcome: &'static str) {
        self.log.records.send_modify(|records| {
            if let Some(record) = records.iter_mut().find(|record| record.id == self.id) {
                record.outcome = outcome;
                record.duration = self.started.elapsed();
            }
        });
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if !self.finished {
            self.update("STOPPED");
        }
    }
}

fn preview(command: &Command) -> String {
    let mut redacted_value = false;
    let mut args = vec![command.get_program().to_string_lossy().into_owned()];
    for arg in command.get_args() {
        let arg = arg.to_string_lossy();
        if redacted_value {
            args.push("[redacted]".into());
            redacted_value = false;
            continue;
        }
        let key = arg.split('=').next().unwrap_or(&arg);
        if matches!(
            key,
            "--token"
                | "--password"
                | "--client-key"
                | "--client-certificate"
                | "--overrides"
                | "--patch"
                | "-p"
                | "--body"
                | "-b"
                | "--message"
                | "-m"
                | "--title"
                | "-t"
                | "-c"
        ) {
            args.push(if arg.contains('=') {
                format!("{key}=[redacted]")
            } else {
                key.into()
            });
            redacted_value = !arg.contains('=');
        } else if arg.starts_with("--raw=") {
            args.push(
                arg.split('?').next().unwrap_or(&arg).to_string()
                    + if arg.contains('?') {
                        "?[query redacted]"
                    } else {
                        ""
                    },
            );
        } else if arg.contains("://") {
            args.push("[URL redacted]".into());
        } else {
            args.push(arg.into_owned());
        }
    }
    let preview = args
        .iter()
        .map(|arg| crate::backend::shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    crate::model::clean(&preview).chars().take(2048).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_recorded_before_completion_and_sensitive_values_are_redacted() {
        let log = Log::default();
        let mut command = Command::new("kubectl");
        command.args([
            "--context=dev",
            "--token=secret",
            "--password",
            "password",
            "get",
            "--raw=/api/v1/pods?continue=opaque",
            "--overrides={secret}",
            "https://user:pass@example.org",
        ]);
        let span = log.start(&command);
        assert_eq!(log.records()[0].outcome, "RUN");
        let text = log.records()[0].command.clone();
        assert!(text.contains("--context=dev") && text.contains("/api/v1/pods"));
        for secret in ["=secret", "'password'", "opaque", "{secret}", "user:pass"] {
            assert!(!text.contains(secret), "Leaked {secret}: {text}");
        }
        span.finish(false);
        assert_eq!(log.records()[0].outcome, "ERROR");
    }

    #[test]
    fn history_is_bounded_and_shared_and_drop_finishes_unclosed_records() {
        let log = Log::default();
        let shared = log.clone();
        for i in 0..105 {
            shared
                .start_description(format!("command {i}"))
                .finish(true);
        }
        assert_eq!(log.records().len(), 100);
        assert_eq!(log.records()[0].command, "command 5");
        assert_eq!(log.records()[99].outcome, "OK");
        drop(log.start_description("interrupted".into()));
        assert_eq!(shared.records().back().unwrap().outcome, "STOPPED");
    }
}
