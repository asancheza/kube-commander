use std::{collections::BTreeMap, fs::File, io::Read, net::IpAddr, path::Path};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{backend::shell_quote, model::Resource};

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    contexts: BTreeMap<String, Route>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    transport: Transport,
    user: Option<String>,
    bastion: Option<String>,
    bastion_user: Option<String>,
    #[serde(default)]
    forward_agent: bool,
    #[serde(default)]
    strict_host_key_checking: HostKeyChecking,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum HostKeyChecking {
    #[default]
    Ask,
    No,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Ssh,
    Teleport,
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let explicit = path.is_some();
        let default_path = crate::config::default_path("ssh.json");
        let Some(path) = path.or(default_path.as_deref()) else {
            return Ok(Self::default());
        };
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if !explicit && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error).context("Cannot open SSH route configuration"),
        };
        let mut text = String::new();
        file.take(65537)
            .read_to_string(&mut text)
            .context("Cannot read SSH route configuration")?;
        ensure!(text.len() <= 65536, "SSH configuration exceeds 64 KiB");
        let config: Self =
            serde_json::from_str(&text).context("Invalid SSH route configuration")?;
        for route in config.contexts.values() {
            route.validate()?;
        }
        Ok(config)
    }

    pub fn route(&self, context: &str) -> Result<Route> {
        if let Some(route) = self.contexts.get(context) {
            return Ok(route.clone());
        }
        let mut matches = self.contexts.iter().filter(|(pattern, _)| {
            pattern.contains('*') && crate::config::context_matches(pattern, context)
        });
        let (pattern, route) = matches.next().with_context(|| {
            format!("No SSH route for context '{context}'. Add that context or a matching * pattern to ~/.config/kube-commander/ssh.json (or pass --ssh-config PATH).")
        })?;
        if let Some((other, _)) = matches.next() {
            anyhow::bail!(
                "Ambiguous SSH route for context '{context}': patterns '{pattern}' and '{other}' match. Add an exact context route or use non-overlapping patterns."
            );
        }
        Ok(route.clone())
    }
}

impl Route {
    fn validate(&self) -> Result<()> {
        fn login(value: &str) -> bool {
            !value.is_empty()
                && !value.starts_with('-')
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        }
        if let Some(user) = &self.user {
            ensure!(login(user), "Invalid SSH node user");
        }
        if let Some(user) = &self.bastion_user {
            ensure!(login(user), "Invalid SSH bastion user");
            ensure!(self.bastion.is_some(), "bastion_user requires a bastion");
        }
        if let Some(host) = &self.bastion {
            ensure!(
                !host.is_empty()
                    && !host.starts_with('-')
                    && host
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c)),
                "Bastion must be a hostname or IPv4 address, not a command or user@host"
            );
        }
        ensure!(
            !matches!(self.transport, Transport::Teleport) || self.bastion.is_some(),
            "Teleport transport requires an explicit bastion"
        );
        Ok(())
    }
}

#[derive(Clone)]
pub struct Plan {
    pub context: String,
    pub node: String,
    pub address: IpAddr,
    pub forward_agent: bool,
    pub host_key_checking_disabled: bool,
    pub remote_command: Option<String>,
    pub manual_target: bool,
    program: String,
    args: Vec<String>,
}

impl Plan {
    pub fn new(context: String, resource: &Resource, route: Route) -> Result<Self> {
        Self::build(context, resource, route, None)
    }

    pub fn remote(
        context: String,
        resource: &Resource,
        route: Route,
        command: String,
    ) -> Result<Self> {
        Self::validate_command(&command)?;
        Self::build(context, resource, route, Some(command))
    }

    pub fn manual(context: String, target: &str, route: Route) -> Result<Self> {
        let address: IpAddr = target
            .parse()
            .context("Enter a valid IPv4 or IPv6 address, not a hostname or command")?;
        Self::check_address(address)?;
        Self::destination(context, "manual IP".into(), address, route, None, true)
    }

    fn check_address(address: IpAddr) -> Result<()> {
        ensure!(
            !address.is_unspecified() && !address.is_multicast() && !address.is_loopback(),
            "SSH address cannot be unspecified, multicast, or loopback"
        );
        Ok(())
    }

    fn build(
        context: String,
        resource: &Resource,
        route: Route,
        command: Option<String>,
    ) -> Result<Self> {
        let mut addresses = Vec::new();
        for value in resource.raw["status"]["addresses"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if value["type"] == "InternalIP" {
                let ip: IpAddr = value["address"]
                    .as_str()
                    .context("Node InternalIP is not a string")?
                    .parse()
                    .context("Node has an invalid InternalIP")?;
                Self::check_address(ip)?;
                if !addresses.contains(&ip) {
                    addresses.push(ip);
                }
            }
        }
        let address = addresses
            .iter()
            .find(|ip| ip.is_ipv4())
            .or(addresses.first())
            .copied()
            .context("Node has no InternalIP; SSH will not fall back to another address")?;
        Self::destination(
            context,
            resource.name.clone(),
            address,
            route,
            command,
            false,
        )
    }

    fn destination(
        context: String,
        node: String,
        address: IpAddr,
        route: Route,
        command: Option<String>,
        manual_target: bool,
    ) -> Result<Self> {
        route.validate()?;
        let destination = route
            .user
            .as_ref()
            .map_or_else(|| address.to_string(), |user| format!("{user}@{address}"));
        let options = |forward: bool| -> Vec<String> {
            let mut options = vec![
                "-o".into(),
                "ConnectTimeout=15".into(),
                "-o".into(),
                format!(
                    "StrictHostKeyChecking={}",
                    if route.strict_host_key_checking == HostKeyChecking::No {
                        "no"
                    } else {
                        "ask"
                    }
                ),
                "-o".into(),
                format!("ForwardAgent={}", if forward { "yes" } else { "no" }),
            ];
            options.insert(0, if command.is_some() { "-T" } else { "-t" }.into());
            options
        };
        let (program, args) = if let Some(bastion) = &route.bastion {
            let gateway = route
                .bastion_user
                .as_ref()
                .or(route.user.as_ref())
                .map_or_else(|| bastion.clone(), |user| format!("{user}@{bastion}"));
            match route.transport {
                Transport::Teleport => {
                    let mut inner = vec!["ssh".into()];
                    inner.extend(options(false));
                    inner.extend(["--".into(), destination]);
                    if let Some(command) = &command {
                        inner.push(command.clone());
                    }
                    let remote = inner
                        .iter()
                        .map(|arg| shell_quote(arg))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let mut args = vec!["ssh".into()];
                    if command.is_none() {
                        args.push("-t".into());
                    }
                    if route.forward_agent {
                        args.push("-A".into());
                    }
                    args.extend([gateway, remote]);
                    ("tsh", args)
                }
                Transport::Ssh => {
                    let mut args = options(route.forward_agent);
                    args.extend(["-J".into(), gateway, "--".into(), destination]);
                    if let Some(command) = &command {
                        args.push(command.clone());
                    }
                    ("ssh", args)
                }
            }
        } else {
            let mut args = options(route.forward_agent);
            args.extend(["--".into(), destination]);
            if let Some(command) = &command {
                args.push(command.clone());
            }
            ("ssh", args)
        };
        Ok(Self {
            context,
            node,
            address,
            forward_agent: route.forward_agent,
            host_key_checking_disabled: route.strict_host_key_checking == HostKeyChecking::No,
            remote_command: command,
            manual_target,
            program: program.into(),
            args,
        })
    }

    pub fn validate_command(command: &str) -> Result<()> {
        ensure!(
            !command.trim().is_empty()
                && command.len() <= 4096
                && !command.chars().any(char::is_control),
            "Enter a single-line command of at most 4096 bytes"
        );
        Ok(())
    }

    pub fn preview(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .map(shell_quote)
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn command(&self) -> portable_pty::CommandBuilder {
        let mut command = portable_pty::CommandBuilder::new(&self.program);
        command.args(&self.args);
        command.env("TERM", "xterm-256color");
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::context_matches;
    use serde_json::json;

    fn route(value: serde_json::Value) -> Route {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    #[cfg(unix)]
    fn terminal_focus_shortcuts_and_closing_a_tab_preserve_other_sessions() {
        use crate::app::App;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        fn press(app: &mut App, code: KeyCode) {
            app.key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        let mut app = App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        for context in ["tab-a", "tab-b"] {
            let plan = Plan {
                context: context.into(),
                node: "fixture-node".into(),
                address: "192.0.2.90".parse().unwrap(),
                forward_agent: false,
                host_key_checking_disabled: false,
                remote_command: None,
                manual_target: false,
                program: "/bin/cat".into(),
                args: vec![],
            };
            app.terminals
                .push(crate::ssh_terminal::Session::start(plan, 80, 20).unwrap());
        }
        app.terminal_selected = 1;
        app.terminal_focused = true;
        press(&mut app, KeyCode::Char('q'));
        app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(!app.should_quit);
        app.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::CONTROL));
        assert_eq!(app.terminal().unwrap().origin.context(), "tab-a");
        app.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL));
        assert_eq!(app.terminal().unwrap().origin.context(), "tab-b");
        press(&mut app, KeyCode::F(7));
        assert!(!app.terminal_focused);
        assert_eq!(app.terminals.len(), 2);
        press(&mut app, KeyCode::F(7));
        assert!(app.terminal_focused);
        app.key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::CONTROL));
        assert_eq!(
            app.terminals.len(),
            1,
            "Close error: {:?}",
            app.terminal().and_then(|session| session.error.as_deref())
        );
        assert_eq!(app.terminal().unwrap().origin.context(), "tab-a");
        assert!(app.terminal_focused);
        app.key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::CONTROL));
        assert!(app.terminals.is_empty());
        assert!(!app.terminal_focused);
    }

    #[cfg(unix)]
    #[test]
    fn embedded_pty_accepts_input_resizes_and_reports_success_and_failure() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::{
            thread,
            time::{Duration, Instant},
        };

        fn wait_for(
            session: &mut crate::ssh_terminal::Session,
            predicate: impl Fn(&crate::ssh_terminal::Session) -> bool,
        ) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                session.poll().unwrap();
                if predicate(session) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "PTY timed out: {}",
                    session.parser.screen().contents()
                );
                thread::sleep(Duration::from_millis(10));
            }
        }

        for exit in [0, 7] {
            let plan = Plan {
                context: "fixture".into(),
                node: "fixture-node".into(),
                address: "192.0.2.90".parse().unwrap(),
                forward_agent: false,
                host_key_checking_disabled: false,
                remote_command: None,
                manual_target: false,
                program: "/bin/sh".into(),
                args: vec![
                    "-c".into(),
                    format!(
                        "printf 'PTY READY\\n'; read -r line; printf 'received:%s\\n' \"$line\"; exit {exit}"
                    ),
                ],
            };
            let mut session = crate::ssh_terminal::Session::start(plan, 80, 20).unwrap();
            wait_for(&mut session, |s| {
                s.parser.screen().contents().contains("PTY READY")
            });
            session.resize(100, 30).unwrap();
            assert_eq!(session.parser.screen().size(), (30, 100));
            for ch in "hello".chars() {
                session
                    .key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))
                    .unwrap();
            }
            session
                .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                .unwrap();
            wait_for(&mut session, |s| {
                s.exit_code == Some(exit) && s.parser.screen().contents().contains("received:hello")
            });
            assert!(session.error.is_none());
            session.shutdown().unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn embedded_pty_can_disconnect_with_a_full_output_queue() {
        use std::{sync::mpsc, thread, time::Duration};
        let plan = Plan {
            context: "fixture".into(),
            node: "fixture-node".into(),
            address: "192.0.2.90".parse().unwrap(),
            forward_agent: false,
            host_key_checking_disabled: false,
            remote_command: None,
            manual_target: false,
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "while :; do printf '%4096s' x; done".into()],
        };
        let mut session = crate::ssh_terminal::Session::start(plan, 80, 20).unwrap();
        thread::sleep(Duration::from_millis(200));
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            sender.send(session.shutdown()).unwrap();
        });
        receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("SSH shutdown blocked on terminal output")
            .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn teleport_uses_an_explicit_bastion_and_quotes_remote_arguments() {
        let node = crate::model::demo_resources(crate::model::Kind::Nodes, None).remove(0);
        let plan = Plan::new(
            "prod".into(),
            &node,
            route(json!({
                "transport":"teleport","user":"alice","bastion_user":"gateway-user",
                "bastion":"jump.example.com","forward_agent":true
            })),
        )
        .unwrap();
        assert_eq!(plan.program, "tsh");
        assert_eq!(
            &plan.args[..4],
            ["ssh", "-t", "-A", "gateway-user@jump.example.com"]
        );
        assert!(plan.args[4].contains("'ForwardAgent=no'"));
        assert!(plan.args[4].contains("'StrictHostKeyChecking=ask'"));
        assert!(plan.args[4].contains("'alice@192.0.2.11'"));
        assert!(!plan.preview().contains("StrictHostKeyChecking=no"));
    }

    #[test]
    fn ssh_can_use_the_clients_default_user_without_forwarding_an_agent() {
        let node = crate::model::demo_resources(crate::model::Kind::Nodes, None).remove(0);
        let plan = Plan::new(
            "stage".into(),
            &node,
            route(json!({
                "transport":"ssh","bastion":"jump.example.com"
            })),
        )
        .unwrap();
        assert_eq!(
            &plan.args[plan.args.len() - 4..],
            ["-J", "jump.example.com", "--", "192.0.2.11"]
        );
        assert!(!plan.forward_agent);
    }

    #[test]
    fn ssh_bastion_uses_proxyjump_without_agent_forwarding() {
        let node = crate::model::demo_resources(crate::model::Kind::Nodes, None).remove(0);
        let plan = Plan::new("stage".into(), &node, route(json!({
            "transport":"ssh","user":"alice","bastion":"jump.example.com","bastion_user":"gateway-user"
        }))).unwrap();
        assert_eq!(plan.program, "ssh");
        assert_eq!(
            &plan.args[plan.args.len() - 4..],
            [
                "-J",
                "gateway-user@jump.example.com",
                "--",
                "alice@192.0.2.11"
            ]
        );
        assert!(plan.args.iter().any(|arg| arg == "ForwardAgent=no"));
        assert!(!plan.args.iter().any(|arg| arg == "-A"));
    }

    #[test]
    fn ssh_requests_cannot_be_deserialized_from_the_web_api() {
        assert!(
            serde_json::from_value::<crate::backend::Request>(json!({
                "op":"ssh_node","target":{"context":"prod","namespace":null},
                "resource":crate::model::demo_resources(crate::model::Kind::Nodes, None).remove(0)
            }))
            .is_err()
        );
    }

    #[test]
    fn direct_ssh_does_not_forward_agents_and_requires_a_real_internal_ip() {
        let route = route(json!({"transport":"ssh","user":"alice"}));
        let mut node = crate::model::demo_resources(crate::model::Kind::Nodes, None).remove(0);
        let plan = Plan::new("stage".into(), &node, route.clone()).unwrap();
        assert_eq!(plan.program, "ssh");
        assert!(plan.args.iter().any(|arg| arg == "ForwardAgent=no"));
        node.raw["status"]["addresses"] = json!([{"type":"ExternalIP","address":"192.0.2.1"}]);
        assert!(Plan::new("stage".into(), &node, route.clone()).is_err());
        node.raw["status"]["addresses"] =
            json!([{"type":"InternalIP","address":"1.2.3.4; touch /tmp/no"}]);
        assert!(Plan::new("stage".into(), &node, route).is_err());
    }

    #[test]
    fn host_key_checks_are_disabled_only_by_an_explicit_route_setting() {
        let node = crate::model::demo_resources(crate::model::Kind::Nodes, None).remove(0);
        for setting in [None, Some("ask"), Some("no")] {
            for transport in ["direct", "ssh", "teleport"] {
                let mut value =
                    json!({"transport":if transport == "direct" { "ssh" } else { transport }});
                if transport != "direct" {
                    value["bastion"] = json!("jump.example.com");
                }
                if let Some(setting) = setting {
                    value["strict_host_key_checking"] = json!(setting);
                }
                let plan = Plan::new("stage".into(), &node, route(value)).unwrap();
                let disabled = setting == Some("no");
                assert_eq!(plan.host_key_checking_disabled, disabled);
                assert!(plan.preview().contains(if disabled {
                    "StrictHostKeyChecking=no"
                } else {
                    "StrictHostKeyChecking=ask"
                }));
                assert!(!plan.preview().contains("UserKnownHostsFile=/dev/null"));
            }
        }
        assert!(
            serde_json::from_value::<Route>(json!({
                "transport":"ssh", "strict_host_key_checking":"anything"
            }))
            .is_err()
        );
    }

    #[test]
    fn remote_commands_preserve_shell_text_and_disable_remote_tty() {
        let node = crate::model::demo_resources(crate::model::Kind::Nodes, None).remove(0);
        for command in ["uptime", "ls /tmp", "printf '%s\\n' 'a b' | head -n 1"] {
            for transport in ["direct", "ssh", "teleport"] {
                let mut value =
                    json!({"transport":if transport == "direct" { "ssh" } else { transport }});
                if transport != "direct" {
                    value["bastion"] = json!("jump.example.com");
                }
                let plan =
                    Plan::remote("stage".into(), &node, route(value), command.into()).unwrap();
                assert_eq!(plan.remote_command.as_deref(), Some(command));
                assert!(!plan.args.iter().any(|arg| arg == "-t"));
                if transport == "teleport" {
                    let inner = shlex::split(plan.args.last().unwrap()).unwrap();
                    assert_eq!(inner[0], "ssh");
                    assert!(inner.iter().any(|arg| arg == "-T"));
                    assert_eq!(inner.last().unwrap(), command);
                } else {
                    assert!(plan.args.iter().any(|arg| arg == "-T"));
                    assert_eq!(plan.args.last().unwrap(), command);
                }
            }
        }
        for command in ["", " ", "uptime\nls /tmp", "echo\0x", &"x".repeat(4097)] {
            assert!(
                Plan::remote(
                    "stage".into(),
                    &node,
                    route(json!({"transport":"ssh"})),
                    command.into()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn manual_ip_uses_the_context_route_without_a_kubernetes_node() {
        for transport in ["ssh", "teleport"] {
            let route =
                route(json!({"transport":transport,"bastion":"jump.example.com","user":"alice"}));
            for address in ["192.0.2.50", "2001:db8::50"] {
                let plan = Plan::manual("stage".into(), address, route.clone()).unwrap();
                assert!(plan.manual_target);
                assert_eq!(plan.address.to_string(), address);
                assert_eq!(plan.context, "stage");
                assert!(plan.preview().contains(&format!("alice@{address}")));
                assert!(plan.remote_command.is_none());
            }
        }
        for address in [
            "",
            "node.example.org",
            "0.0.0.0",
            "127.0.0.1",
            "::1",
            "224.0.0.1",
            "192.0.2.50; uptime",
        ] {
            assert!(
                Plan::manual("stage".into(), address, route(json!({"transport":"ssh"}))).is_err()
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn completed_remote_command_keeps_output_and_nonzero_exit_status() {
        use std::{
            thread,
            time::{Duration, Instant},
        };
        let mut app = crate::app::App::new(None, true, None);
        let plan = Plan {
            context: "fixture".into(),
            node: "fixture-node".into(),
            address: "192.0.2.90".parse().unwrap(),
            forward_agent: false,
            host_key_checking_disabled: false,
            remote_command: Some("fixture-command".into()),
            manual_target: false,
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "printf 'command output\\n'; exit 7".into()],
        };
        app.terminals
            .push(crate::ssh_terminal::Session::start(plan, 80, 20).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.terminals[0].exit_code.is_none() && Instant::now() < deadline {
            app.poll();
            thread::sleep(Duration::from_millis(20));
        }
        for _ in 0..5 {
            app.poll();
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            app.terminals.len(),
            1,
            "Completed output must not disappear"
        );
        let session = &app.terminals[0];
        assert_eq!(session.exit_code, Some(7));
        assert!(session.error.is_none());
        assert!(
            session
                .parser
                .screen()
                .contents()
                .contains("command output")
        );
        assert_eq!(session.origin.label(), "SSH CMD");
        assert_eq!(session.state(), "EXIT 7");
    }

    #[test]
    #[cfg(unix)]
    fn terminal_focus_highlights_only_the_area_receiving_keyboard_input() {
        use crossterm::event::{KeyCode, KeyEvent};
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = crate::app::App::new(None, true, None);
        app.start(Some("demo-europe".into()));
        app.key(KeyEvent::from(KeyCode::Char('2')));
        let plan = Plan {
            context: "fixture".into(),
            node: "fixture-node".into(),
            address: "192.0.2.90".parse().unwrap(),
            forward_agent: false,
            host_key_checking_disabled: false,
            remote_command: None,
            manual_target: false,
            program: "/bin/cat".into(),
            args: vec![],
        };
        app.terminals
            .push(crate::ssh_terminal::Session::start(plan, 80, 20).unwrap());
        let mut terminal = Terminal::new(TestBackend::new(150, 50)).unwrap();
        let line = |buffer: &ratatui::buffer::Buffer, y| {
            (0..150)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let nodes_y = (0..50)
            .find(|y| line(buffer, *y).contains("NODES"))
            .unwrap();
        let terminal_y = (0..50)
            .find(|y| line(buffer, *y).contains("TERMINALS"))
            .unwrap();
        let active_color = buffer[(0, nodes_y)].fg;
        let inactive_color = buffer[(0, terminal_y)].fg;
        assert_ne!(active_color, inactive_color);
        app.key(KeyEvent::from(KeyCode::Right));
        app.key(KeyEvent::from(KeyCode::F(7)));
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, nodes_y)].fg, inactive_color);
        assert_eq!(buffer[(0, terminal_y)].fg, active_color);
        assert!(line(buffer, terminal_y).contains("ACTIVE"));
        assert!(!line(buffer, nodes_y).contains("ACTIVE"));
        app.key(KeyEvent::from(KeyCode::F(7)));
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, terminal_y)].fg, inactive_color);
        assert!(line(buffer, nodes_y).contains("ACTIVE"));
    }

    #[test]
    fn routes_reject_shell_syntax_and_never_guess_a_context() {
        assert!(
            route(json!({"transport":"ssh","user":"-oProxyCommand=bad"}))
                .validate()
                .is_err()
        );
        assert!(
            route(json!({"transport":"teleport","user":"alice","bastion":"jump;cmd"}))
                .validate()
                .is_err()
        );
        assert!(
            route(json!({"transport":"teleport","user":"alice"}))
                .validate()
                .is_err()
        );
        assert!(Config::default().route("prod").is_err());
        assert!(
            serde_json::from_value::<Route>(
                json!({"transport":"ssh","user":"alice","command":"anything"})
            )
            .is_err()
        );
    }

    #[test]
    fn wildcard_routes_are_anchored_and_exact_contexts_take_priority() {
        let config: Config = serde_json::from_value(json!({"contexts":{
            "ethos*-dev-*":{"transport":"ssh","bastion":"dev.example.com"},
            "ethos*-stage-*":{"transport":"ssh","bastion":"stage.example.com"},
            "ethos05-stage-va7":{"transport":"ssh","bastion":"specific.example.com"}
        }}))
        .unwrap();
        assert_eq!(
            config.route("ethos05-dev-va7").unwrap().bastion.as_deref(),
            Some("dev.example.com")
        );
        assert_eq!(
            config
                .route("ethos12-stage-nld2")
                .unwrap()
                .bastion
                .as_deref(),
            Some("stage.example.com")
        );
        assert_eq!(
            config
                .route("ethos05-stage-va7")
                .unwrap()
                .bastion
                .as_deref(),
            Some("specific.example.com")
        );
        assert!(config.route("ethos05-prod-va7").is_err());
        assert!(config.route("prefix-ethos05-dev-va7").is_err());
        assert!(context_matches("*", "any-context"));
        assert!(context_matches("ethos**-dev-*", "ethos05-dev-va7"));
        assert!(!context_matches("ethos*-va7", "ethos05-va7-suffix"));
        assert!(!context_matches("ab*bc", "abc"));
    }

    #[test]
    fn overlapping_wildcard_routes_require_an_exact_override() {
        let mut config: Config = serde_json::from_value(json!({"contexts":{
            "*":{"transport":"ssh"},
            "ethos*-stage-*":{"transport":"ssh"}
        }}))
        .unwrap();
        assert!(
            config
                .route("ethos05-stage-va7")
                .err()
                .unwrap()
                .to_string()
                .contains("Ambiguous")
        );
        config.contexts.insert(
            "ethos05-stage-va7".into(),
            route(json!({"transport":"ssh"})),
        );
        assert!(config.route("ethos05-stage-va7").is_ok());
    }
}
