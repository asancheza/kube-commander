#![cfg(unix)]

use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

struct Installer {
    root: tempfile::TempDir,
    home: PathBuf,
    bin: PathBuf,
}

impl Installer {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home with spaces");
        let bin = root.path().join("tools");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir(&bin).unwrap();
        Self::script(
            &bin.join("uname"),
            "#!/bin/sh\ncase \"$1\" in -s) printf '%s' \"$TEST_OS\";; -m) printf '%s' \"$TEST_ARCH\";; *) exit 2;; esac\n",
        );
        Self::script(
            &bin.join("curl"),
            r#"#!/bin/sh
printf '%s\n' "$@" > "$TEST_CURL_ARGS"
output=
while [ "$#" -gt 0 ]; do
    if [ "$1" = --output ]; then output=$2; shift; fi
    shift
done
[ -n "$output" ] || exit 2
case "$TEST_CURL_MODE" in
    failure) printf 'partial download' > "$output"; printf 'HTTP 404\n' >&2; exit 22 ;;
    empty) : > "$output" ;;
    *) printf '#!/bin/sh\nprintf installed-binary\n' > "$output" ;;
esac
"#,
        );
        Self { root, home, bin }
    }

    fn script(path: &Path, content: &str) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, os: &str, arch: &str, mode: &str) -> Command {
        let mut command = Command::new("sh");
        command
            .env("HOME", &self.home)
            .env(
                "PATH",
                format!("{}:{}", self.bin.display(), std::env::var("PATH").unwrap()),
            )
            .env("TEST_OS", os)
            .env("TEST_ARCH", arch)
            .env("TEST_CURL_MODE", mode)
            .env("TEST_CURL_ARGS", self.root.path().join("curl-args"))
            .env_remove("KUBE_COMMANDER_VERSION")
            .env_remove("KUBE_COMMANDER_INSTALL_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, command: &mut Command) -> Output {
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(include_bytes!("../install.sh"))
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn args(&self) -> String {
        fs::read_to_string(self.root.path().join("curl-args")).unwrap()
    }
}

#[test]
fn piped_installer_selects_the_platform_and_installs_an_executable() {
    for (os, arch, asset) in [
        ("Darwin", "arm64", "Darwin-arm64"),
        ("Darwin", "x86_64", "Darwin-x86_64"),
        ("Linux", "aarch64", "Linux-aarch64"),
        ("Linux", "x86_64", "Linux-x86_64"),
    ] {
        let fixture = Installer::new();
        let output = fixture.run(&mut fixture.command(os, arch, "success"));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let installed = fixture.home.join(".local/bin/kube-commander");
        assert_eq!(
            fs::read_to_string(&installed).unwrap(),
            "#!/bin/sh\nprintf installed-binary\n"
        );
        assert_eq!(
            fs::metadata(installed).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(
            fixture
                .args()
                .contains(&format!("/releases/latest/download/kube-commander-{asset}"))
        );
        assert_eq!(
            fs::read_dir(fixture.home.join(".local/bin"))
                .unwrap()
                .count(),
            1
        );
    }
}

#[test]
fn failed_or_empty_downloads_preserve_existing_installations_and_remove_temporary_files() {
    for mode in ["failure", "empty"] {
        let fixture = Installer::new();
        let directory = fixture.home.join(".local/bin");
        fs::create_dir_all(&directory).unwrap();
        let installed = directory.join("kube-commander");
        fs::write(&installed, b"existing binary").unwrap();
        let output = fixture.run(&mut fixture.command("Darwin", "arm64", mode));
        assert!(!output.status.success());
        assert_eq!(fs::read(installed).unwrap(), b"existing binary");
        assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Installed kube-commander"));
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn pinned_releases_support_custom_install_directories_without_home() {
    let fixture = Installer::new();
    let directory = fixture.root.path().join("custom bin");
    let output = fixture.run(
        fixture
            .command("Darwin", "arm64", "success")
            .env_remove("HOME")
            .env("KUBE_COMMANDER_VERSION", "v0.1.0")
            .env("KUBE_COMMANDER_INSTALL_DIR", &directory),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(directory.join("kube-commander").is_file());
    assert!(
        fixture
            .args()
            .contains("/releases/download/v0.1.0/kube-commander-Darwin-arm64")
    );
}

#[test]
fn unsupported_platforms_and_invalid_options_fail_before_downloading() {
    for (os, arch, version) in [
        ("FreeBSD", "x86_64", "latest"),
        ("Linux", "armv7l", "latest"),
        ("Darwin", "arm64", "../invalid"),
        ("Darwin", "arm64", ""),
    ] {
        let fixture = Installer::new();
        let output = fixture.run(
            fixture
                .command(os, arch, "success")
                .env("KUBE_COMMANDER_VERSION", version),
        );
        assert!(!output.status.success());
        assert!(!fixture.root.path().join("curl-args").exists());
        assert!(!fixture.home.join(".local/bin").exists());
    }
}

#[test]
fn invalid_destinations_fail_without_downloading() {
    let fixture = Installer::new();
    let output = fixture.run(
        fixture
            .command("Darwin", "arm64", "success")
            .env("KUBE_COMMANDER_INSTALL_DIR", ""),
    );
    assert!(!output.status.success());
    let destination = fixture.home.join(".local/bin/kube-commander");
    fs::create_dir_all(&destination).unwrap();
    let output = fixture.run(&mut fixture.command("Darwin", "arm64", "success"));
    assert!(!output.status.success());
    assert!(destination.is_dir());
    assert!(!fixture.root.path().join("curl-args").exists());
}
