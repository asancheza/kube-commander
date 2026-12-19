use std::{
    io::{Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use portable_pty::{Child, MasterPty, PtySize};

use crate::ssh::Plan;

pub enum Origin {
    Editor(std::path::PathBuf),
    Ssh(Plan),
    Local(crate::backend::Target),
    Kubernetes(crate::sessions::Plan),
}

impl Origin {
    pub fn context(&self) -> &str {
        match self {
            Self::Editor(_) => "local repository",
            Self::Ssh(plan) => &plan.context,
            Self::Local(target) => &target.context,
            Self::Kubernetes(plan) => &plan.target.context,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Editor(path) => format!("EDITOR {}", path.display()),
            Self::Ssh(plan) => format!(
                "{} {} · {} · {}{}",
                self.label(),
                self.context(),
                plan.node,
                plan.address,
                plan.remote_command
                    .as_ref()
                    .map(|command| format!(" · {command}"))
                    .unwrap_or_default()
            ),
            Self::Local(target) => format!(
                "LOCAL {} · ns {}",
                target.context,
                target.namespace.as_deref().unwrap_or("default")
            ),
            Self::Kubernetes(plan) => plan.title(),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Editor(_) => "EDITOR",
            Self::Ssh(plan) if plan.remote_command.is_some() => "SSH CMD",
            Self::Ssh(plan) if plan.manual_target => "SSH IP",
            Self::Ssh(_) => "SSH",
            Self::Local(_) => "LOCAL",
            Self::Kubernetes(plan) => plan.label(),
        }
    }
}

enum Output {
    Data(Vec<u8>),
    Error(String),
    End,
}

pub struct Session {
    pub command_span: Option<crate::command_log::Span>,
    pub origin: Origin,
    pub parser: vt100::Parser,
    pub exit_code: Option<u32>,
    pub error: Option<String>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    input: Option<SyncSender<Vec<u8>>>,
    output: Option<Receiver<Output>>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    output_closed: bool,
    stopped: Arc<AtomicBool>,
    _kubeconfig: Option<tempfile::NamedTempFile>,
    forward_output: Vec<u8>,
    forward_ready: bool,
}

impl Session {
    pub fn editor(
        path: std::path::PathBuf,
        directory: &std::path::Path,
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        let words = crate::editor_words(std::env::var("EDITOR"))?;
        let (program, args) = words.split_first().context("EDITOR is empty")?;
        let mut command = portable_pty::CommandBuilder::new(program);
        command.args(args);
        command.arg("--");
        command.arg(&path);
        command.cwd(directory);
        command.env("TERM", "xterm-256color");
        Self::spawn(Origin::Editor(path), command, None, cols, rows)
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Result<Self> {
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.args([
            "-c",
            "printf '\\033[31mfixture ready\\033[0m\\n'; read value; printf '%s\\n' \"$value\"",
        ]);
        Self::spawn(
            Origin::Local(crate::backend::Target {
                context: "fixture".into(),
                namespace: Some("default".into()),
            }),
            command,
            None,
            80,
            24,
        )
    }

    pub fn kubernetes(
        plan: crate::sessions::Plan,
        kubeconfig: Option<&std::path::Path>,
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        let mut command = portable_pty::CommandBuilder::new("kubectl");
        if let Some(path) = kubeconfig {
            command.arg(format!(
                "--kubeconfig={}",
                std::path::absolute(path)?.display()
            ));
        }
        command.args(plan.args()?);
        command.env("TERM", "xterm-256color");
        Self::spawn(Origin::Kubernetes(plan), command, None, cols, rows)
    }

    pub fn state(&self) -> String {
        if self.error.is_some() {
            "ERROR".into()
        } else if let Some(code) = self.exit_code {
            format!("EXIT {code}")
        } else if matches!(&self.origin, Origin::Kubernetes(plan) if matches!(plan.operation, crate::sessions::Operation::Forward { .. }))
        {
            if self.forward_ready {
                "LISTENING"
            } else {
                "STARTING"
            }
            .into()
        } else {
            "RUNNING".into()
        }
    }

    pub fn start(plan: Plan, cols: u16, rows: u16) -> Result<Self> {
        let command = plan.command();
        Self::spawn(Origin::Ssh(plan), command, None, cols, rows)
    }

    pub fn local(
        mut target: crate::backend::Target,
        context: serde_json::Value,
        kubeconfig: Option<&std::path::Path>,
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        anyhow::ensure!(
            context["cluster"]
                .as_str()
                .is_some_and(|cluster| !cluster.is_empty()),
            "Selected context has no cluster reference"
        );
        let namespace = target.namespace.clone().unwrap_or_else(|| "default".into());
        let mut selected = serde_json::json!({"cluster":context["cluster"],"namespace":namespace});
        if let Some(user) = context.get("user") {
            selected["user"] = user.clone();
        }
        target.namespace = Some(namespace.clone());
        let mut file = tempfile::Builder::new()
            .prefix("kube-commander-context-")
            .tempfile()?;
        serde_json::to_writer(
            file.as_file_mut(),
            &serde_json::json!({
                "apiVersion":"v1","kind":"Config","current-context":target.context,
                "contexts":[{"name":target.context,"context":selected}]
            }),
        )?;
        file.as_file_mut().flush()?;
        let mut paths = vec![file.path().to_path_buf()];
        let original: Vec<_> = if let Some(path) = kubeconfig {
            vec![path.to_path_buf()]
        } else {
            std::env::var_os("KUBECONFIG")
                .map(|value| {
                    std::env::split_paths(&value)
                        .filter(|path| !path.as_os_str().is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };
        let original = if original.is_empty() {
            vec![
                std::path::PathBuf::from(
                    std::env::var_os("HOME").context("HOME is unset; pass --kubeconfig")?,
                )
                .join(".kube/config"),
            ]
        } else {
            original
        };
        for path in original {
            paths.push(std::path::absolute(path)?);
        }
        let shell = std::env::var_os("SHELL")
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        let mut command = portable_pty::CommandBuilder::new(shell);
        command.arg("-i");
        command.env("TERM", "xterm-256color");
        command.env("KUBECONFIG", std::env::join_paths(paths)?);
        command.env("KUBE_COMMANDER_CONTEXT", &target.context);
        command.env("KUBE_COMMANDER_NAMESPACE", namespace);
        Self::spawn(Origin::Local(target), command, Some(file), cols, rows)
    }

    fn spawn(
        origin: Origin,
        command: portable_pty::CommandBuilder,
        kubeconfig: Option<tempfile::NamedTempFile>,
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        let pair = portable_pty::native_pty_system()
            .openpty(size(cols, rows))
            .context("Cannot create the embedded terminal")?;
        #[cfg(unix)]
        if let Some(fd) = pair.master.as_raw_fd() {
            use nix::fcntl::{FcntlArg, OFlag, fcntl};
            // This descriptor is borrowed only while its owning PTY is alive.
            let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
            let flags = OFlag::from_bits_truncate(fcntl(fd, FcntlArg::F_GETFL)?);
            fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        }
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let child = pair
            .slave
            .spawn_command(command)
            .context("Cannot start terminal process; check the client/shell and PATH")?;
        drop(pair.slave);
        let (output_tx, output_rx) = mpsc::sync_channel(64);
        let (input_tx, input_rx) = mpsc::sync_channel::<Vec<u8>>(64);
        let stopped = Arc::new(AtomicBool::new(false));
        let input_stopped = stopped.clone();
        let output_stopped = stopped.clone();
        let mut session = Self {
            command_span: None,
            origin,
            parser: vt100::Parser::new(rows.max(1), cols.max(1), 500),
            exit_code: None,
            error: None,
            master: pair.master,
            child,
            input: Some(input_tx),
            output: Some(output_rx),
            reader: None,
            writer: None,
            output_closed: false,
            stopped,
            _kubeconfig: kubeconfig,
            forward_output: vec![],
            forward_ready: false,
        };
        let writer_tx = output_tx.clone();
        session.writer = Some(thread::Builder::new().name("terminal-input".into()).spawn(
            move || {
                while let Ok(bytes) = input_rx.recv() {
                    let mut remaining = bytes.as_slice();
                    while !remaining.is_empty() && !input_stopped.load(Ordering::Relaxed) {
                        match writer.write(remaining) {
                            Ok(0) => {
                                let _ =
                                    writer_tx.send(Output::Error("Terminal input closed".into()));
                                return;
                            }
                            Ok(count) => remaining = &remaining[count..],
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                                continue;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(20))
                            }
                            Err(error) => {
                                let _ = writer_tx
                                    .send(Output::Error(format!("Terminal input failed: {error}")));
                                return;
                            }
                        }
                    }
                    if input_stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Err(error) = writer.flush() {
                        let _ = writer_tx
                            .send(Output::Error(format!("Terminal input failed: {error}")));
                        break;
                    }
                }
            },
        )?);
        session.reader = Some(
            thread::Builder::new()
                .name("terminal-output".into())
                .spawn(move || {
                    let mut buffer = [0; 8192];
                    let mut forwarding = true;
                    while !output_stopped.load(Ordering::Relaxed) {
                        match reader.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(count) => {
                                if forwarding
                                    && output_tx
                                        .send(Output::Data(buffer[..count].to_vec()))
                                        .is_err()
                                {
                                    // Keep draining during shutdown so a full channel cannot block PTY close.
                                    forwarding = false;
                                }
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                                continue;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(20))
                            }
                            // Unix PTYs can report EIO instead of EOF when the slave closes.
                            Err(error) if cfg!(unix) && error.raw_os_error() == Some(5) => break,
                            Err(error) => {
                                let _ = output_tx.send(Output::Error(format!(
                                    "Terminal output failed: {error}"
                                )));
                                break;
                            }
                        }
                    }
                    let _ = output_tx.send(Output::End);
                })?,
        );
        Ok(session)
    }

    pub fn poll(&mut self) -> Result<bool> {
        if let Some(output) = &self.output {
            for _ in 0..64 {
                match output.try_recv() {
                    Ok(Output::Data(bytes)) => {
                        if let Origin::Kubernetes(crate::sessions::Plan {
                            operation: crate::sessions::Operation::Forward { local, .. },
                            ..
                        }) = &self.origin
                            && !self.forward_ready
                        {
                            self.forward_output.extend_from_slice(&bytes);
                            let expected = format!("Forwarding from 127.0.0.1:{local} ->");
                            self.forward_ready = self
                                .forward_output
                                .windows(expected.len())
                                .any(|window| window == expected.as_bytes());
                            let discard = self.forward_output.len().saturating_sub(256);
                            self.forward_output.drain(..discard);
                        }
                        self.parser.process(&bytes);
                    }
                    Ok(Output::Error(error)) => self.error = Some(error),
                    Ok(Output::End) => self.output_closed = true,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if !self.output_closed {
                            self.error =
                                Some("Terminal output worker disconnected unexpectedly".into());
                        }
                        break;
                    }
                }
            }
        }
        if self.exit_code.is_none()
            && let Some(status) = self
                .child
                .try_wait()
                .context("Cannot read terminal exit status")?
        {
            self.exit_code = Some(if status.success() {
                0
            } else {
                status.exit_code().max(1)
            });
        }
        if self.output_closed
            && let Some(code) = self.exit_code
            && let Some(span) = self.command_span.take()
        {
            span.finish(code == 0 && self.error.is_none());
        }
        Ok(self.exit_code == Some(0) && self.output_closed && self.error.is_none())
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<()> {
        if self.parser.screen().size() != (rows.max(1), cols.max(1)) {
            self.master
                .resize(size(cols, rows))
                .context("Cannot resize terminal")?;
            self.parser.screen_mut().set_size(rows.max(1), cols.max(1));
        }
        Ok(())
    }

    pub fn key(&self, key: KeyEvent) -> Result<()> {
        if self.exit_code.is_some() {
            return Ok(());
        }
        let bytes = encode_key(key, self.parser.screen().application_cursor());
        if bytes.is_empty() {
            return Ok(());
        }
        self.input
            .as_ref()
            .context("Terminal input is closed")?
            .try_send(bytes)
            .context("Terminal input is busy or closed; wait before typing again")
    }

    pub fn write_input(&self, bytes: Vec<u8>) -> Result<()> {
        anyhow::ensure!(self.exit_code.is_none(), "Terminal process has exited");
        anyhow::ensure!(
            !bytes.is_empty() && bytes.len() <= 16 * 1024,
            "Terminal input must contain 1 to 16384 bytes"
        );
        self.input
            .as_ref()
            .context("Terminal input is closed")?
            .try_send(bytes)
            .context("Terminal input is busy or closed; wait before sending again")
    }

    pub fn shutdown(&mut self) -> Result<()> {
        self.input.take();
        self.output.take();
        if self.child.try_wait()?.is_none() {
            #[cfg(unix)]
            for group in [
                self.master.process_group_leader(),
                self.child
                    .process_id()
                    .and_then(|pid| i32::try_from(pid).ok()),
            ]
            .into_iter()
            .flatten()
            .filter(|group| {
                *group > 0 && nix::unistd::Pid::from_raw(*group) != nix::unistd::getpgrp()
            })
            .collect::<std::collections::BTreeSet<_>>()
            {
                match nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(group),
                    nix::sys::signal::Signal::SIGKILL,
                ) {
                    Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
                    Err(error) => return Err(error).context("Cannot stop terminal process group"),
                }
            }
            if self.child.try_wait()?.is_none() {
                self.child.kill().context("Cannot stop terminal process")?;
            }
            self.child.wait().context("Cannot reap terminal process")?;
        }
        self.stopped.store(true, Ordering::Relaxed);
        for handle in [&mut self.reader, &mut self.writer] {
            if let Some(handle) = handle.take() {
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("Terminal I/O worker panicked"))?;
            }
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            eprintln!("Terminal cleanup failed: {error:#}");
        }
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.max(1),
        cols: cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

pub fn disconnect(key: KeyEvent) -> bool {
    // Crossterm decodes the legacy Ctrl+] byte (0x1d) as Ctrl+5.
    matches!(key.code, KeyCode::Char(']' | '5'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
}

fn encode_key(key: KeyEvent, application_cursor: bool) -> Vec<u8> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let mut result = match key.code {
        KeyCode::Char(ch) if control && ch.is_ascii() => {
            vec![if ch == '?' {
                127
            } else {
                match ch {
                    '2' => 0,
                    '3' => 27,
                    '4'..='7' => ch as u8 - b'4' + 28,
                    '8' => 127,
                    _ => ch.to_ascii_uppercase() as u8 & 0x1f,
                }
            }]
        }
        KeyCode::Char(ch) => ch.to_string().into_bytes(),
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![127],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![27],
        KeyCode::Up
        | KeyCode::Down
        | KeyCode::Right
        | KeyCode::Left
        | KeyCode::Home
        | KeyCode::End => {
            let suffix = match key.code {
                KeyCode::Up => 'A',
                KeyCode::Down => 'B',
                KeyCode::Right => 'C',
                KeyCode::Left => 'D',
                KeyCode::Home => 'H',
                _ => 'F',
            };
            if control || alt || shift {
                format!(
                    "\x1b[1;{}{suffix}",
                    1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control)
                )
                .into_bytes()
            } else {
                format!("\x1b{}{suffix}", if application_cursor { 'O' } else { '[' }).into_bytes()
            }
        }
        KeyCode::Insert | KeyCode::Delete | KeyCode::PageUp | KeyCode::PageDown => {
            let code = match key.code {
                KeyCode::Insert => 2,
                KeyCode::Delete => 3,
                KeyCode::PageUp => 5,
                _ => 6,
            };
            format!("\x1b[{code}~").into_bytes()
        }
        KeyCode::F(number @ 1..=4) => vec![27, b'O', b'P' + number - 1],
        KeyCode::F(number @ 5..=12) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(number - 5)];
            format!("\x1b[{code}~").into_bytes()
        }
        _ => Vec::new(),
    };
    if alt
        && matches!(
            key.code,
            KeyCode::Char(_) | KeyCode::Enter | KeyCode::Backspace
        )
    {
        result.insert(0, 27);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn managed_forward_reports_readiness_and_f9_stops_only_the_selected_session() {
        let plan = crate::sessions::Plan {
            target: crate::backend::Target {
                context: "chosen".into(),
                namespace: Some("apps".into()),
            },
            resource_type: "service".into(),
            name: "api".into(),
            uid: None,
            operation: crate::sessions::Operation::Forward {
                local: 18080,
                remote: 80,
            },
        };
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.args(["-c", "printf 'Forwarding from 127.'; sleep 0.05; printf '0.0.1:18080 -> 80\\n'; exec sleep 30"]);
        let mut session = Session::spawn(Origin::Kubernetes(plan), command, None, 100, 15).unwrap();
        assert_eq!(session.state(), "STARTING");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while session.state() != "LISTENING" {
            session.poll().unwrap();
            assert!(
                std::time::Instant::now() < deadline,
                "Forward did not report readiness"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let pid = session.child.process_id().unwrap();
        let mut app = crate::app::App::new(None, false, None);
        app.terminals.push(session);
        app.terminal_focused = true;
        app.key(KeyEvent::from(KeyCode::F(9)));
        assert!(matches!(
            app.modal,
            Some(crate::app::Modal::Sessions { .. })
        ));
        app.key(KeyEvent::from(KeyCode::Delete));
        assert!(app.terminals.is_empty());
        assert_eq!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None),
            Err(nix::errno::Errno::ESRCH)
        );
    }

    #[test]
    #[cfg(unix)]
    fn successful_kubernetes_sessions_remain_visible_until_explicitly_closed() {
        let plan = crate::sessions::Plan {
            target: crate::backend::Target {
                context: "chosen".into(),
                namespace: Some("apps".into()),
            },
            resource_type: "pod".into(),
            name: "api".into(),
            uid: Some("uid".into()),
            operation: crate::sessions::Operation::Exec {
                container: "app".into(),
                shell: "/bin/sh".into(),
            },
        };
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.args(["-c", "printf 'completed\\n'"]);
        let session = Session::spawn(Origin::Kubernetes(plan), command, None, 80, 10).unwrap();
        let mut app = crate::app::App::new(None, false, None);
        app.terminals.push(session);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while app.terminals[0].exit_code.is_none() {
            app.poll();
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        app.poll();
        assert_eq!(app.terminals.len(), 1);
        assert_eq!(app.terminals[0].state(), "EXIT 0");
    }

    #[test]
    #[cfg(unix)]
    fn closing_a_local_terminal_stops_its_shell_and_foreground_job() {
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.arg("-i");
        command.env("ENV", "/dev/null");
        command.env("PS1", "FIXTURE READY> ");
        let mut session = Session::spawn(
            Origin::Local(crate::backend::Target {
                context: "fixture".into(),
                namespace: None,
            }),
            command,
            None,
            80,
            20,
        )
        .unwrap();
        let owner = session.child.process_id().unwrap() as i32;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !session.parser.screen().contents().contains("FIXTURE READY") {
            session.poll().unwrap();
            assert!(
                std::time::Instant::now() < deadline,
                "Fixture shell did not start"
            );
            thread::sleep(Duration::from_millis(10));
        }
        for ch in "/bin/sleep 60".chars() {
            session
                .key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))
                .unwrap();
        }
        session
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        let foreground = loop {
            session.poll().unwrap();
            if let Some(group) = session.master.process_group_leader()
                && group != owner
                && group > 0
            {
                break group;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Fixture did not enable job control"
            );
            thread::sleep(Duration::from_millis(10));
        };
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            let result = session.shutdown();
            sender.send(result).unwrap();
        });
        let result = receiver.recv_timeout(Duration::from_secs(5));
        if result.is_err() {
            for group in [foreground, owner] {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(group),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
        }
        result
            .expect("Closing terminal hung on the shell's separate foreground job")
            .unwrap();
        handle.join().unwrap();
        for pid in [owner, foreground] {
            let status = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&status.stdout);
            assert!(
                state.trim().is_empty() || state.trim().starts_with('Z'),
                "Terminal process {pid} survived: {state}"
            );
        }
    }

    #[test]
    fn terminal_keys_forward_interrupts_escape_unicode_and_application_arrows() {
        assert_eq!(
            encode_key(
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                false
            ),
            vec![3]
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), false),
            vec![27]
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE), false),
            "é".as_bytes()
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), true),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL), false),
            b"\x1b[1;5C"
        );
        assert!(disconnect(KeyEvent::new(
            KeyCode::Char(']'),
            KeyModifiers::CONTROL
        )));
        assert!(disconnect(KeyEvent::new(
            KeyCode::Char('5'),
            KeyModifiers::CONTROL
        )));
        assert_eq!(
            encode_key(
                KeyEvent::new(KeyCode::Char('4'), KeyModifiers::CONTROL),
                false
            ),
            vec![28]
        );
        assert!(!disconnect(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
    }
}
