//! Live, bounded container log streams shared by the TUI, the local web
//! interface and the CLI.
//!
//! A stream runs `kubectl logs --follow` as its own child process, outside the
//! request worker, so other reads continue while logs arrive. Output goes into
//! a ring buffer bounded by line count and bytes, and each line is cut at a
//! fixed size. Filters, search and pause are views over that buffer: they never
//! restart kubectl, and pausing does not stop reading, so a paused view never
//! makes the cluster connection back up.

use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;

use crate::{
    backend::Target,
    model::{Resource, clean},
};

/// Most lines a stream keeps; older lines are dropped first.
pub const MAX_LINES: usize = 5_000;
/// Most bytes of log text a stream keeps, counted with a small per-line cost.
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// Longer lines are cut at this many bytes and marked as cut.
pub const MAX_LINE_BYTES: usize = 4 * 1024;
/// Lines of history kubectl sends before it follows new output.
pub const DEFAULT_TAIL: u32 = 200;
pub const MAX_TAIL: u32 = MAX_LINES as u32;
/// Most lines one web poll returns; the browser polls again for the rest.
pub const POLL_LIMIT: usize = 2_000;
const LINE_OVERHEAD: usize = 32;
const STDERR_LIMIT: usize = 4 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Container {
    pub name: String,
    /// `init`, `app` or `ephemeral`.
    pub kind: &'static str,
}

/// The containers of a pod, in start order: init, app, then ephemeral.
pub fn containers(pod: &Value) -> Vec<Container> {
    [
        ("initContainers", "init"),
        ("containers", "app"),
        ("ephemeralContainers", "ephemeral"),
    ]
    .into_iter()
    .flat_map(|(field, kind)| {
        pod["spec"][field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(move |container| {
                container["name"].as_str().map(|name| Container {
                    name: name.to_owned(),
                    kind,
                })
            })
    })
    .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Spec {
    pub context: String,
    pub namespace: String,
    pub pod: String,
    /// `None` streams every container, each line prefixed with its container.
    pub container: Option<String>,
    pub tail: u32,
    /// `false` reads the bounded history once and ends, as a snapshot does.
    pub follow: bool,
}

impl Spec {
    pub fn for_pod(
        target: &Target,
        pod: &Resource,
        container: Option<String>,
        tail: u32,
    ) -> Result<Self> {
        ensure!(
            pod.raw["kind"].as_str().is_none_or(|kind| kind == "Pod"),
            "Live logs need a Pod"
        );
        let known = containers(&pod.raw);
        if let Some(name) = &container {
            ensure!(
                known.is_empty() || known.iter().any(|known| &known.name == name),
                "Container {name} is not in pod {}",
                pod.name
            );
        }
        // With one container, name it: kubectl then adds no prefix to each line.
        let container = match (container, known.as_slice()) {
            (None, [only]) => Some(only.name.clone()),
            (container, _) => container,
        };
        let spec = Self {
            context: target.context.clone(),
            namespace: pod.namespace.clone().context("Pod has no namespace")?,
            pod: pod.name.clone(),
            container,
            tail,
            follow: true,
        };
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.context.is_empty() && !self.context.starts_with('-'),
            "Select a Kubernetes context"
        );
        ensure!(dns_label(&self.namespace), "Invalid Kubernetes namespace");
        ensure!(
            !self.pod.is_empty()
                && self.pod.len() <= 253
                && !self.pod.starts_with(['-', '.'])
                && self
                    .pod
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b)),
            "Invalid pod name"
        );
        if let Some(container) = &self.container {
            ensure!(dns_label(container), "Invalid container name");
        }
        ensure!(self.tail <= MAX_TAIL, "Tail is limited to {MAX_TAIL} lines");
        Ok(())
    }

    /// kubectl arguments, with the command first so plugins still dispatch.
    /// There is no `--request-timeout`: kubectl applies it to the whole
    /// request, which would end a followed stream after that time.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![
            "logs".into(),
            self.pod.clone(),
            format!("--follow={}", self.follow),
            format!("--tail={}", self.tail),
            "--timestamps=true".into(),
        ];
        match &self.container {
            Some(container) => args.push(format!("--container={container}")),
            None => args.extend([
                "--all-containers=true".into(),
                "--prefix=true".into(),
                "--max-log-requests=10".into(),
            ]),
        }
        args.extend([
            format!("--context={}", self.context),
            format!("--namespace={}", self.namespace),
        ]);
        args
    }

    pub fn label(&self) -> String {
        format!(
            "{}/{} · {}",
            self.namespace,
            self.pod,
            self.container.as_deref().unwrap_or("all containers")
        )
    }
}

fn dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Line {
    pub seq: u64,
    pub container: Option<String>,
    pub text: String,
    /// The line was longer than [`MAX_LINE_BYTES`] and lost its end.
    pub cut: bool,
}

impl Line {
    /// The text without the leading RFC 3339 timestamp kubectl adds.
    pub fn message(&self) -> &str {
        match self.text.split_once(' ') {
            Some((stamp, rest)) if looks_like_timestamp(stamp) => rest,
            _ => &self.text,
        }
    }
}

fn looks_like_timestamp(word: &str) -> bool {
    word.len() >= 20
        && word.as_bytes()[4] == b'-'
        && word.as_bytes()[10] == b'T'
        && word.ends_with('Z')
}

/// Ring buffer of received lines, bounded by [`MAX_LINES`] and [`MAX_BYTES`].
#[derive(Debug)]
pub struct Buffer {
    lines: VecDeque<Line>,
    bytes: usize,
    next: u64,
    /// Lines evicted because the buffer was full.
    pub dropped: u64,
    /// Lines that were cut at [`MAX_LINE_BYTES`].
    pub cut: u64,
    max_lines: usize,
    max_bytes: usize,
}

impl Default for Buffer {
    fn default() -> Self {
        Self::with_limits(MAX_LINES, MAX_BYTES)
    }
}

impl Buffer {
    pub fn with_limits(max_lines: usize, max_bytes: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            bytes: 0,
            next: 1,
            dropped: 0,
            cut: 0,
            max_lines: max_lines.max(1),
            max_bytes,
        }
    }

    /// Adds one raw kubectl output line. With `--prefix`, kubectl writes
    /// `[pod/<pod>/<container>] ` before the text; that names the container.
    pub fn push(&mut self, raw: &str, cut: bool) {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let (container, text) = split_prefix(raw);
        let line = Line {
            seq: self.next,
            container,
            text: clean(text),
            cut,
        };
        self.next += 1;
        self.cut += u64::from(cut);
        self.bytes += cost(&line);
        self.lines.push_back(line);
        while self.lines.len() > self.max_lines
            || (self.bytes > self.max_bytes && self.lines.len() > 1)
        {
            if let Some(old) = self.lines.pop_front() {
                self.bytes -= cost(&old);
                self.dropped += 1;
            }
        }
    }

    pub fn lines(&self) -> &VecDeque<Line> {
        &self.lines
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Sequence number of the newest line, or 0 before the first line.
    pub fn last_seq(&self) -> u64 {
        self.next - 1
    }

    /// Up to `limit` lines newer than `after`, oldest first, and whether more
    /// remain. A caller that fell behind the ring loses the evicted lines.
    pub fn since(&self, after: u64, limit: usize) -> (Vec<Line>, bool) {
        let start = self.lines.partition_point(|line| line.seq <= after);
        let lines = self
            .lines
            .iter()
            .skip(start)
            .take(limit)
            .cloned()
            .collect::<Vec<_>>();
        let more = self.lines.len() - start > lines.len();
        (lines, more)
    }
}

fn cost(line: &Line) -> usize {
    line.text.len() + line.container.as_ref().map_or(0, String::len) + LINE_OVERHEAD
}

fn split_prefix(raw: &str) -> (Option<String>, &str) {
    if let Some(rest) = raw.strip_prefix("[pod/")
        && let Some(end) = rest.find("] ")
        && let Some((_, container)) = rest[..end].rsplit_once('/')
    {
        return (Some(container.to_owned()), &rest[end + 2..]);
    }
    (None, raw)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum Status {
    Connecting,
    Live,
    /// kubectl exited normally: the container stopped, or history was read.
    Ended,
    Failed(String),
    Stopped,
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Self::Connecting => "CONNECTING".into(),
            Self::Live => "LIVE".into(),
            Self::Ended => "ENDED".into(),
            Self::Failed(error) => format!("FAILED · {error}"),
            Self::Stopped => "STOPPED".into(),
        }
    }

    pub fn running(&self) -> bool {
        matches!(self, Self::Connecting | Self::Live)
    }
}

pub struct State {
    pub buffer: Buffer,
    pub status: Status,
    /// The end of kubectl's error output, for a failed stream.
    pub stderr: String,
}

/// A running or finished log stream. Dropping it stops kubectl.
pub struct Stream {
    pub spec: Spec,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    /// The kubectl process, shared with the watcher so that dropping the
    /// stream can stop kubectl at once. `None` for a demo stream.
    child: Option<Arc<Mutex<Child>>>,
    watcher: Option<JoinHandle<()>>,
}

/// Stops kubectl if it is still running. `try_wait` first, so an exited and
/// reaped process id, which the system may reuse, is never signalled.
fn stop_running(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        crate::backend::stop_child(child);
    }
}

impl Stream {
    /// Starts `kubectl logs` for the spec. `executable` is `kubectl` outside
    /// tests. The command log records the run until the stream ends.
    pub fn start(
        spec: Spec,
        executable: &OsStr,
        kubeconfig: Option<&Path>,
        log: &crate::command_log::Log,
    ) -> Result<Self> {
        Self::start_with(spec, executable, kubeconfig, log, Buffer::default())
    }

    fn start_with(
        spec: Spec,
        executable: &OsStr,
        kubeconfig: Option<&Path>,
        log: &crate::command_log::Log,
        buffer: Buffer,
    ) -> Result<Self> {
        spec.validate()?;
        let mut command = Command::new(executable);
        command.args(spec.args());
        if let Some(path) = kubeconfig {
            command.arg("--kubeconfig").arg(path);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Credential plugins can inherit the pipes; stop the whole group.
            command.process_group(0);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let span = log.start(&command);
        let mut child = command
            .spawn()
            .context("Cannot start kubectl. Install it and ensure it is in PATH.")?;
        let stdout = child.stdout.take().context("No kubectl stdout")?;
        let stderr = child.stderr.take().context("No kubectl stderr")?;
        let child = Arc::new(Mutex::new(child));
        let state = Arc::new(Mutex::new(State {
            buffer,
            status: Status::Connecting,
            stderr: String::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let state = state.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                let _ = pump(stdout, |line, cut| {
                    let mut state = lock(&state);
                    if state.status == Status::Connecting {
                        state.status = Status::Live;
                    }
                    state.buffer.push(&String::from_utf8_lossy(line), cut);
                    !stop.load(Ordering::Relaxed)
                });
            })
        };
        let errors = {
            let state = state.clone();
            thread::spawn(move || {
                // Keep draining so kubectl never blocks on a full pipe; keep
                // only the end, where kubectl writes the reason it stopped.
                let mut text = Vec::new();
                let mut stderr = stderr;
                let mut chunk = [0u8; 4096];
                while let Ok(count) = stderr.read(&mut chunk) {
                    if count == 0 {
                        break;
                    }
                    text.extend_from_slice(&chunk[..count]);
                    if text.len() > STDERR_LIMIT {
                        text.drain(..text.len() - STDERR_LIMIT);
                    }
                }
                lock(&state).stderr = clean(String::from_utf8_lossy(&text).trim());
            })
        };
        let watcher = {
            let state = state.clone();
            let stop = stop.clone();
            let child = child.clone();
            let started = Instant::now();
            thread::spawn(move || {
                let status = loop {
                    let mut process = child
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if stop.load(Ordering::Relaxed) {
                        stop_running(&mut process);
                        let _ = process.wait();
                        break None;
                    }
                    match process.try_wait() {
                        Ok(Some(status)) => break Some(status.success()),
                        Ok(None) => {
                            drop(process);
                            // A quiet container has no line to show, but
                            // kubectl still running after a second is following.
                            if started.elapsed() >= Duration::from_secs(1) {
                                let mut state = lock(&state);
                                if state.status == Status::Connecting {
                                    state.status = Status::Live;
                                }
                            }
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => {
                            stop_running(&mut process);
                            let _ = process.wait();
                            break Some(false);
                        }
                    }
                };
                // Let the last lines and the error text land before the
                // final status, so a reader never sees ENDED with lines missing.
                let _ = reader.join();
                let _ = errors.join();
                let mut state = lock(&state);
                state.status = match status {
                    None => Status::Stopped,
                    Some(true) => Status::Ended,
                    Some(false) => Status::Failed(if state.stderr.is_empty() {
                        "kubectl exited with an error".into()
                    } else {
                        state.stderr.lines().last().unwrap_or_default().to_owned()
                    }),
                };
                drop(state);
                span.complete(match status {
                    None => "STOPPED",
                    Some(true) => "OK",
                    Some(false) => "ERROR",
                });
            })
        };
        Ok(Self {
            spec,
            state,
            stop,
            child: Some(child),
            watcher: Some(watcher),
        })
    }

    /// Synthetic output for demo mode. No cluster is contacted.
    /// A stream that already ended with `status`, over a prepared buffer.
    #[cfg(test)]
    pub(crate) fn finished(spec: Spec, buffer: Buffer, status: Status) -> Self {
        Self {
            spec,
            state: Arc::new(Mutex::new(State {
                buffer,
                status,
                stderr: String::new(),
            })),
            stop: Arc::new(AtomicBool::new(true)),
            child: None,
            watcher: None,
        }
    }

    pub fn demo(spec: Spec, containers: Vec<String>) -> Self {
        Self::demo_with(spec, containers, Duration::from_millis(400))
    }

    fn demo_with(spec: Spec, containers: Vec<String>, every: Duration) -> Self {
        let state = Arc::new(Mutex::new(State {
            buffer: Buffer::default(),
            status: Status::Live,
            stderr: String::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let names = match &spec.container {
            Some(container) => vec![container.clone()],
            None if containers.is_empty() => vec!["app".into()],
            None => containers,
        };
        let prefix = spec.container.is_none().then(|| spec.pod.clone());
        let history = spec.tail.min(12) as usize;
        let follow = spec.follow;
        let watcher = {
            let state = state.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                let mut n = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    if n >= history {
                        if !follow {
                            // A snapshot ends after its history, as kubectl does.
                            lock(&state).status = Status::Ended;
                            return;
                        }
                        thread::sleep(every);
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                    let container = &names[n % names.len()];
                    let line = demo_line(n, container);
                    let raw = match &prefix {
                        Some(pod) => format!("[pod/{pod}/{container}] {line}"),
                        None => line,
                    };
                    lock(&state).buffer.push(&raw, false);
                    n += 1;
                }
                lock(&state).status = Status::Stopped;
            })
        };
        Self {
            spec,
            state,
            stop,
            child: None,
            watcher: Some(watcher),
        }
    }

    /// Locks the shared state. Keep the lock short: the reader waits on it.
    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Stops the stream and waits until kubectl has exited.
    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop();
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Stop kubectl now, without waiting for it to exit: dropping happens
        // on the UI thread, and also when the program quits, where a flag
        // alone could be missed and leave kubectl following.
        self.stop();
        if let Some(child) = &self.child {
            stop_running(
                &mut child
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
        }
        if let Some(watcher) = self.watcher.take() {
            thread::spawn(move || {
                let _ = watcher.join();
            });
        }
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Splits a byte stream into lines. A line longer than [`MAX_LINE_BYTES`]
/// keeps its start and is marked cut, so one huge line cannot grow memory.
/// `emit` returns `false` to stop reading.
fn pump(mut reader: impl Read, mut emit: impl FnMut(&[u8], bool) -> bool) -> std::io::Result<()> {
    let mut chunk = [0u8; 8192];
    let mut line = Vec::with_capacity(256);
    let mut cut = false;
    loop {
        let count = reader.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        for &byte in &chunk[..count] {
            if byte == b'\n' {
                if !emit(&line, cut) {
                    return Ok(());
                }
                line.clear();
                cut = false;
            } else if line.len() < MAX_LINE_BYTES {
                line.push(byte);
            } else {
                cut = true;
            }
        }
    }
    if !line.is_empty() {
        emit(&line, cut);
    }
    Ok(())
}

fn demo_line(n: usize, container: &str) -> String {
    const MESSAGES: [(&str, &str); 8] = [
        ("INFO", "GET /health 200 1ms"),
        ("INFO", "GET /api/orders 200 18ms"),
        ("DEBUG", "cache hit ratio=0.94 keys=1832"),
        ("INFO", "POST /api/payments 201 42ms"),
        ("WARN", "upstream ledger-db slow response 812ms"),
        ("INFO", "GET /ready 200 1ms"),
        ("ERROR", "payment 7f3a declined: card_expired"),
        ("INFO", "flushed 64 metrics to collector"),
    ];
    let (level, message) = MESSAGES[n % MESSAGES.len()];
    let seconds = 36_000 + n;
    format!(
        "2026-12-14T{:02}:{:02}:{:02}.{:03}Z [DEMO] {level:<5} {container}: {message}",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        (n * 137) % 1000
    )
}

/// What a viewer shows: a text filter that keeps or hides lines, and a search
/// that marks matches without hiding lines. Both ignore ASCII case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// `error` keeps matching lines; `!health` hides them. Terms separated by
    /// spaces must all hold.
    pub filter: String,
    pub search: String,
}

impl Query {
    pub fn keeps(&self, line: &Line) -> bool {
        self.filter.split_whitespace().all(|term| {
            let (exclude, needle) = match term.strip_prefix('!') {
                Some(needle) => (true, needle),
                None => (false, term),
            };
            needle.is_empty()
                || (contains(&line.text, needle)
                    || line
                        .container
                        .as_deref()
                        .is_some_and(|container| contains(container, needle)))
                    != exclude
        })
    }

    pub fn hits(&self, text: &str) -> Vec<(usize, usize)> {
        find_all(text, &self.search)
    }
}

fn contains(haystack: &str, needle: &str) -> bool {
    !find_all(haystack, needle).is_empty()
}

/// Byte ranges of each non-overlapping, ASCII case-insensitive match.
pub fn find_all(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return vec![];
    }
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    let mut hits = Vec::new();
    let mut at = 0;
    while at + needle.len() <= hay.len() {
        if hay[at..at + needle.len()].eq_ignore_ascii_case(needle)
            && haystack.is_char_boundary(at)
            && haystack.is_char_boundary(at + needle.len())
        {
            hits.push((at, at + needle.len()));
            at += needle.len();
        } else {
            at += 1;
        }
    }
    hits
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Filter,
    Search,
}

/// TUI state of one live log viewer: the stream plus the view over it.
pub struct Viewer {
    pub stream: Stream,
    pub target: Target,
    pub pod: Resource,
    pub containers: Vec<Container>,
    /// 0 is every container; `n` is `containers[n - 1]`.
    pub choice: usize,
    pub query: Query,
    pub editing: Option<Field>,
    /// The newest sequence number shown while paused. New lines still arrive.
    pub paused: Option<u64>,
    /// Shown lines below the bottom of the view; 0 shows the newest line.
    pub scroll: usize,
    /// Index into the matching lines of the current search.
    pub hit: Option<usize>,
    pub wrap: bool,
    pub timestamps: bool,
    pub demo: bool,
    kubeconfig: Option<PathBuf>,
    executable: OsString,
    log: crate::command_log::Log,
}

pub struct Visible {
    pub lines: Vec<Line>,
    pub status: Status,
    /// Lines that arrived after the pause point.
    pub waiting: u64,
    pub dropped: u64,
    pub cut: u64,
    pub total: usize,
}

impl Viewer {
    pub fn open(
        target: &Target,
        pod: Resource,
        demo: bool,
        kubeconfig: Option<PathBuf>,
        log: crate::command_log::Log,
    ) -> Result<Self> {
        let containers = containers(&pod.raw);
        // One container needs no prefix; several start on "all".
        let choice = usize::from(containers.len() == 1);
        Ok(Self {
            stream: Self::launch(
                target,
                &pod,
                (choice == 1).then(|| containers[0].name.clone()),
                demo,
                kubeconfig.as_deref(),
                OsStr::new("kubectl"),
                &log,
                &containers,
            )?,
            target: target.clone(),
            pod,
            containers,
            choice,
            query: Query::default(),
            editing: None,
            paused: None,
            scroll: 0,
            hit: None,
            wrap: false,
            timestamps: true,
            demo,
            kubeconfig,
            executable: "kubectl".into(),
            log,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn launch(
        target: &Target,
        pod: &Resource,
        container: Option<String>,
        demo: bool,
        kubeconfig: Option<&Path>,
        executable: &OsStr,
        log: &crate::command_log::Log,
        containers: &[Container],
    ) -> Result<Stream> {
        let spec = Spec::for_pod(target, pod, container, DEFAULT_TAIL)?;
        Ok(if demo {
            Stream::demo(spec, containers.iter().map(|c| c.name.clone()).collect())
        } else {
            Stream::start(spec, executable, kubeconfig, log)?
        })
    }

    #[cfg(test)]
    pub fn container(&self) -> Option<&str> {
        self.choice
            .checked_sub(1)
            .and_then(|index| self.containers.get(index))
            .map(|container| container.name.as_str())
    }

    /// Switches to the next container choice and restarts the stream.
    pub fn cycle_container(&mut self, back: bool) -> Result<()> {
        let choices = self.containers.len() + 1;
        if choices < 2 {
            return Ok(());
        }
        let next = if back {
            (self.choice + choices - 1) % choices
        } else {
            (self.choice + 1) % choices
        };
        self.restart(next)
    }

    /// Starts a new stream for the same choice, for example after it ended.
    pub fn reconnect(&mut self) -> Result<()> {
        self.restart(self.choice)
    }

    fn restart(&mut self, choice: usize) -> Result<()> {
        let container = choice
            .checked_sub(1)
            .and_then(|index| self.containers.get(index))
            .map(|c| c.name.clone());
        let stream = Self::launch(
            &self.target,
            &self.pod,
            container,
            self.demo,
            self.kubeconfig.as_deref(),
            &self.executable,
            &self.log,
            &self.containers,
        )?;
        self.stream = stream;
        self.choice = choice;
        self.paused = None;
        self.scroll = 0;
        self.hit = None;
        Ok(())
    }

    pub fn visible(&self) -> Visible {
        let state = self.stream.state();
        let limit = self.paused.unwrap_or(u64::MAX);
        let lines = state
            .buffer
            .lines()
            .iter()
            .take_while(|line| line.seq <= limit)
            .filter(|line| self.query.keeps(line))
            .cloned()
            .collect();
        Visible {
            lines,
            status: state.status.clone(),
            waiting: self
                .paused
                .map_or(0, |seq| state.buffer.last_seq().saturating_sub(seq)),
            dropped: state.buffer.dropped,
            cut: state.buffer.cut,
            total: state.buffer.lines().len(),
        }
    }

    pub fn toggle_pause(&mut self) {
        if self.paused.is_some() {
            self.resume();
        } else {
            self.pause();
        }
    }

    pub fn pause(&mut self) {
        if self.paused.is_none() {
            self.paused = Some(self.stream.state().buffer.last_seq());
        }
    }

    /// Follows new lines again from the newest one.
    pub fn resume(&mut self) {
        self.paused = None;
        self.scroll = 0;
        self.hit = None;
    }

    /// Scrolls older. Scrolling away from the newest line pauses the view so
    /// the text under the reader does not move.
    pub fn scroll_up(&mut self, lines: usize) {
        self.pause();
        let shown = self.visible().lines.len();
        self.scroll = self
            .scroll
            .saturating_add(lines)
            .min(shown.saturating_sub(1));
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_sub(lines);
    }

    /// Moves to the next (`older == false`) or previous search match among
    /// the shown lines, and pauses so the match stays in place. Returns the
    /// index into `lines` of the selected match.
    pub fn jump(&mut self, lines: &[Line], older: bool) -> Option<usize> {
        let matches = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| !self.query.hits(self.shown(line)).is_empty())
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if matches.is_empty() {
            self.hit = None;
            return None;
        }
        self.pause();
        // The first jump selects the newest match; later jumps move from it.
        let last = matches.len() - 1;
        let next = match self.hit.map(|hit| hit.min(last)) {
            None => last,
            Some(hit) if older => hit.checked_sub(1).unwrap_or(last),
            Some(hit) => (hit + 1) % matches.len(),
        };
        self.hit = Some(next);
        Some(matches[next])
    }

    /// The text a row shows, with or without the timestamp.
    pub fn shown<'a>(&self, line: &'a Line) -> &'a str {
        if self.timestamps {
            &line.text
        } else {
            line.message()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod() -> Resource {
        Resource {
            name: "api-7d9f".into(),
            namespace: Some("payments".into()),
            uid: "u1".into(),
            status: "Running".into(),
            summary: String::new(),
            raw: json!({"kind":"Pod","metadata":{"name":"api-7d9f","namespace":"payments"},
                "spec":{"initContainers":[{"name":"migrate"}],
                    "containers":[{"name":"api"},{"name":"proxy"}],
                    "ephemeralContainers":[{"name":"debugger"}]}}),
        }
    }

    fn target() -> Target {
        Target {
            context: "staging".into(),
            namespace: None,
        }
    }

    #[test]
    fn containers_are_listed_in_start_order_with_their_kind() {
        let names = containers(&pod().raw)
            .into_iter()
            .map(|c| format!("{}:{}", c.kind, c.name))
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            ["init:migrate", "app:api", "app:proxy", "ephemeral:debugger"]
        );
    }

    #[test]
    fn spec_follows_one_container_or_prefixes_all_without_a_request_timeout() {
        let one = Spec::for_pod(&target(), &pod(), Some("api".into()), 50).unwrap();
        assert_eq!(
            one.args(),
            [
                "logs",
                "api-7d9f",
                "--follow=true",
                "--tail=50",
                "--timestamps=true",
                "--container=api",
                "--context=staging",
                "--namespace=payments",
            ]
        );
        let all = Spec::for_pod(&target(), &pod(), None, 0).unwrap();
        assert!(all.args().contains(&"--all-containers=true".into()));
        assert!(all.args().contains(&"--prefix=true".into()));
        assert!(
            !all.args()
                .iter()
                .any(|arg| arg.starts_with("--request-timeout"))
        );
        assert_eq!(all.label(), "payments/api-7d9f · all containers");
        let mut single = pod();
        single.raw["spec"] = json!({"containers":[{"name":"api"}]});
        let spec = Spec::for_pod(&target(), &single, None, 5).unwrap();
        assert_eq!(
            spec.container.as_deref(),
            Some("api"),
            "one container needs no prefix"
        );
    }

    #[test]
    fn spec_rejects_unknown_containers_flags_and_unbounded_tails() {
        assert!(Spec::for_pod(&target(), &pod(), Some("worker".into()), 10).is_err());
        let mut spec = Spec::for_pod(&target(), &pod(), None, 10).unwrap();
        spec.container = Some("--all".into());
        assert!(spec.validate().is_err());
        spec.container = None;
        spec.pod = "-x".into();
        assert!(spec.validate().is_err());
        spec.pod = "api".into();
        spec.tail = MAX_TAIL + 1;
        assert!(spec.validate().is_err());
        spec.tail = MAX_TAIL;
        spec.namespace = "Payments".into();
        assert!(spec.validate().is_err());
    }

    #[test]
    fn buffer_keeps_the_newest_lines_within_line_and_byte_limits() {
        let mut buffer = Buffer::with_limits(3, usize::MAX);
        for n in 1..=5 {
            buffer.push(&format!("line {n}"), false);
        }
        let texts = buffer
            .lines()
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(texts, ["line 3", "line 4", "line 5"]);
        assert_eq!((buffer.dropped, buffer.last_seq()), (2, 5));

        let mut bytes = Buffer::with_limits(100, 3 * (LINE_OVERHEAD + 10));
        for n in 0..10 {
            bytes.push(&format!("0123456789-{n}"), false);
        }
        assert!(bytes.bytes() <= 3 * (LINE_OVERHEAD + 10));
        assert_eq!(bytes.lines().back().unwrap().text, "0123456789-9");
        assert_eq!(bytes.dropped as usize + bytes.lines().len(), 10);
    }

    #[test]
    fn buffer_reads_container_prefixes_and_strips_control_characters() {
        let mut buffer = Buffer::default();
        buffer.push("[pod/api-7d9f/proxy] 2026-12-14T10:00:00Z ready\r", false);
        buffer.push("plain \u{1b}[31mred\u{1b}[0m", true);
        let lines = buffer.lines();
        assert_eq!(lines[0].container.as_deref(), Some("proxy"));
        assert_eq!(lines[0].text, "2026-12-14T10:00:00Z ready");
        assert_eq!(lines[0].message(), "ready");
        assert_eq!(lines[1].container, None);
        assert_eq!(lines[1].text, "plain [31mred[0m");
        assert_eq!(buffer.cut, 1);
    }

    #[test]
    fn since_pages_new_lines_in_order() {
        let mut buffer = Buffer::default();
        for n in 1..=5 {
            buffer.push(&n.to_string(), false);
        }
        let (lines, more) = buffer.since(2, 2);
        assert_eq!(lines.iter().map(|l| l.seq).collect::<Vec<_>>(), [3, 4]);
        assert!(more);
        let (lines, more) = buffer.since(4, 10);
        assert_eq!((lines.len(), more), (1, false));
        assert!(buffer.since(5, 10).0.is_empty());
    }

    #[test]
    fn pump_cuts_long_lines_and_keeps_a_final_line_without_newline() {
        let mut input = vec![b'a'; MAX_LINE_BYTES + 10];
        input.extend_from_slice(b"\nshort\ntail");
        let mut seen = Vec::new();
        pump(&input[..], |line, cut| {
            seen.push((line.len(), cut));
            true
        })
        .unwrap();
        assert_eq!(seen, [(MAX_LINE_BYTES, true), (5, false), (4, false)]);
    }

    #[test]
    fn filters_keep_or_hide_terms_and_search_finds_every_match() {
        let line = |text: &str, container: Option<&str>| Line {
            seq: 1,
            container: container.map(str::to_owned),
            text: text.into(),
            cut: false,
        };
        let query = |filter: &str| Query {
            filter: filter.into(),
            search: String::new(),
        };
        let error = line("ERROR payment declined", Some("api"));
        let health = line("GET /health 200", Some("proxy"));
        assert!(query("error").keeps(&error));
        assert!(!query("error").keeps(&health));
        assert!(query("!health").keeps(&error));
        assert!(!query("!health").keeps(&health));
        assert!(query("proxy").keeps(&health));
        assert!(!query("error !payment").keeps(&error));
        assert!(query("").keeps(&health));
        assert_eq!(
            find_all("Error error ERR", "err"),
            [(0, 3), (6, 9), (12, 15)]
        );
        assert!(find_all("ñerror", "ERROR").len() == 1);
        assert!(find_all("abc", "").is_empty());
    }

    #[test]
    fn demo_stream_follows_and_stops_without_a_cluster() {
        let spec = Spec::for_pod(&target(), &pod(), None, 3).unwrap();
        let stream = Stream::demo_with(
            spec,
            vec!["api".into(), "proxy".into()],
            Duration::from_millis(5),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while stream.state().buffer.lines().len() < 8 {
            assert!(
                std::time::Instant::now() < deadline,
                "demo stream produced no lines"
            );
            thread::sleep(Duration::from_millis(5));
        }
        {
            let state = stream.state();
            assert_eq!(state.status, Status::Live);
            let first = &state.buffer.lines()[0];
            assert_eq!(first.container.as_deref(), Some("api"));
            assert!(first.text.contains("[DEMO]"));
            assert!(
                state
                    .buffer
                    .lines()
                    .iter()
                    .any(|l| l.container.as_deref() == Some("proxy"))
            );
        }
        let state = stream.state.clone();
        stream.close();
        assert_eq!(lock(&state).status, Status::Stopped);

        let mut snapshot = Spec::for_pod(&target(), &pod(), Some("api".into()), 5).unwrap();
        snapshot.follow = false;
        let stream = Stream::demo_with(snapshot, vec![], Duration::from_millis(5));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while stream.state().status.running() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let state = stream.state();
        assert_eq!(
            (state.status.clone(), state.buffer.lines().len()),
            (Status::Ended, 5)
        );
        assert!(state.buffer.lines().iter().all(|l| l.container.is_none()));
    }

    #[test]
    fn viewer_pauses_scrolls_filters_and_switches_containers() {
        let mut viewer = Viewer::open(
            &target(),
            pod(),
            true,
            None,
            crate::command_log::Log::default(),
        )
        .unwrap();
        assert_eq!(viewer.container(), None);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while viewer.visible().lines.len() < 5 {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        viewer.scroll_up(2);
        let frozen = viewer.paused.expect("scrolling up pauses");
        assert_eq!(viewer.scroll, 2);
        thread::sleep(Duration::from_millis(900));
        let shown = viewer.visible();
        assert!(shown.lines.iter().all(|line| line.seq <= frozen));
        assert!(shown.waiting > 0, "lines keep arriving while paused");
        viewer.resume();
        assert_eq!((viewer.paused, viewer.scroll), (None, 0));

        viewer.query.filter = "!health".into();
        assert!(
            viewer
                .visible()
                .lines
                .iter()
                .all(|l| !l.text.contains("/health"))
        );
        viewer.query.search = "error".into();
        let lines = viewer.visible().lines;
        if lines
            .iter()
            .any(|l| l.text.to_ascii_lowercase().contains("error"))
        {
            let index = viewer.jump(&lines, false).unwrap();
            assert!(lines[index].text.contains("ERROR"));
            assert!(
                viewer.paused.is_some(),
                "a search jump holds the view still"
            );
        }

        viewer.cycle_container(false).unwrap();
        assert_eq!(viewer.container(), Some("migrate"));
        assert_eq!(viewer.stream.spec.container.as_deref(), Some("migrate"));
        assert_eq!(viewer.paused, None);
        viewer.cycle_container(true).unwrap();
        assert_eq!(viewer.container(), None);
        viewer.timestamps = false;
        let line = Line {
            seq: 1,
            container: None,
            text: "2026-12-14T10:00:00.000Z hello".into(),
            cut: false,
        };
        assert_eq!(viewer.shown(&line), "hello");
    }

    #[cfg(unix)]
    #[test]
    fn kubectl_stream_reads_lines_reports_end_and_failure_and_stops_on_request() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let args_file = dir.path().join("args");
        let ends = script(
            "ends",
            &format!(
                "printf '%s\\n' \"$@\" > {}\nprintf 'one\\ntwo\\n'",
                args_file.display()
            ),
        );
        let fails = script(
            "fails",
            "echo 'Error from server (NotFound): pods \"api\" not found' >&2\nexit 1",
        );
        let follows = script("follows", "echo started\nexec sleep 30");
        let spec = Spec::for_pod(&target(), &pod(), Some("api".into()), 5).unwrap();
        let log = crate::command_log::Log::default();
        let wait = |stream: &Stream| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while stream.state().status.running() && stream.state().buffer.lines().is_empty() {
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
        };

        let kubeconfig = dir.path().join("config");
        let stream =
            Stream::start(spec.clone(), ends.as_os_str(), Some(&kubeconfig), &log).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while stream.state().status.running() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        {
            let state = stream.state();
            assert_eq!(state.status, Status::Ended);
            let texts = state
                .buffer
                .lines()
                .iter()
                .map(|l| l.text.clone())
                .collect::<Vec<_>>();
            assert_eq!(texts, ["one", "two"]);
        }
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.starts_with("logs\napi-7d9f\n--follow=true\n"));
        assert!(args.contains(&format!("--kubeconfig\n{}", kubeconfig.display())));
        assert_eq!(log.records().back().unwrap().outcome, "OK");

        let stream = Stream::start(spec.clone(), fails.as_os_str(), None, &log).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while stream.state().status.running() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(&stream.state().status, Status::Failed(error) if error.contains("NotFound"))
        );

        let stream = Stream::start(spec, follows.as_os_str(), None, &log).unwrap();
        wait(&stream);
        assert_eq!(stream.state().status, Status::Live);
        let state = stream.state.clone();
        let started = std::time::Instant::now();
        stream.close();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "stop does not wait for kubectl to end"
        );
        assert_eq!(lock(&state).status, Status::Stopped);
        assert_eq!(log.records().back().unwrap().outcome, "STOPPED");

        // A quiet container: kubectl follows but prints nothing.
        let quiet = script("quiet", "exec sleep 30");
        let spec = Spec::for_pod(&target(), &pod(), Some("api".into()), 5).unwrap();
        let stream = Stream::start(spec, quiet.as_os_str(), None, &log).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while stream.state().status == Status::Connecting {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            stream.state().status,
            Status::Live,
            "running kubectl is following"
        );
        let pid = lock_child(&stream).id();
        // Dropping, as quitting does, stops kubectl without close().
        drop(stream);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while process_alive(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "kubectl {pid} still runs"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    fn lock_child(stream: &Stream) -> MutexGuard<'_, Child> {
        stream.child.as_ref().unwrap().lock().unwrap()
    }

    /// A process that exited but is not reaped yet (a zombie) counts as gone.
    /// Without `/proc` (macOS) this cannot tell, and reports gone.
    #[cfg(unix)]
    fn process_alive(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            !stat
                .rsplit(')')
                .next()
                .unwrap_or("")
                .trim_start()
                .starts_with('Z')
        })
    }
}
