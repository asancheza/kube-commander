use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    net::IpAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{backend::shell_quote, model::Resource};

#[derive(Default, Deserialize)]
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
        let default_path = Self::default_path();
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

    fn default_path() -> Option<PathBuf> {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|path| path.join("kube-commander/ssh.json"))
    }

    pub fn route(&self, context: &str) -> Result<Route> {
        self.contexts.get(context).cloned().with_context(|| {
            format!("No SSH route for context '{context}'. Add that exact context to ~/.config/kube-commander/ssh.json (or pass --ssh-config PATH).")
        })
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
    program: String,
    args: Vec<String>,
}

impl Plan {
    pub fn new(context: String, resource: &Resource, route: Route) -> Result<Self> {
        route.validate()?;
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
                ensure!(
                    !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback(),
                    "Node InternalIP cannot be unspecified, multicast, or loopback"
                );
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
        let destination = route
            .user
            .as_ref()
            .map_or_else(|| address.to_string(), |user| format!("{user}@{address}"));
        let options = |forward: bool| -> Vec<String> {
            vec![
                "-t".into(),
                "-o".into(),
                "ConnectTimeout=15".into(),
                "-o".into(),
                "StrictHostKeyChecking=ask".into(),
                "-o".into(),
                format!("ForwardAgent={}", if forward { "yes" } else { "no" }),
            ]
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
                    let remote = inner
                        .iter()
                        .map(|arg| shell_quote(arg))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let mut args = vec!["ssh".into(), "-t".into()];
                    if route.forward_agent {
                        args.push("-A".into());
                    }
                    args.extend([gateway, remote]);
                    ("tsh", args)
                }
                Transport::Ssh => {
                    let mut args = options(route.forward_agent);
                    args.extend(["-J".into(), gateway, "--".into(), destination]);
                    ("ssh", args)
                }
            }
        } else {
            let mut args = options(route.forward_agent);
            args.extend(["--".into(), destination]);
            ("ssh", args)
        };
        Ok(Self {
            context,
            node: resource.name.clone(),
            address,
            forward_agent: route.forward_agent,
            program: program.into(),
            args,
        })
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
        assert_eq!(app.terminals.len(), 1);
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
}
