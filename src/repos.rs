//! Local repository browsing and explicit, confirmed Git operations.

use crate::model::Resource;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct Browser {
    pub root: PathBuf,
    pub repo: Option<PathBuf>,
    pub directory: PathBuf,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    NewFile,
    Stage,
    Branch,
    Commit,
    Push,
    PullRequest,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::NewFile => "Create file",
            Self::Stage => "Stage selected file",
            Self::Branch => "Create and switch branch",
            Self::Commit => "Commit staged changes",
            Self::Push => "Push current branch",
            Self::PullRequest => "Create pull request",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Form {
    pub browser: Browser,
    pub action: Action,
    pub fields: Vec<(&'static str, String)>,
    pub selected: usize,
    pub error: String,
}

impl Form {
    pub fn new(browser: Browser, action: Action, file: Option<&Path>) -> Result<Self> {
        browser.repo.as_ref().context("Open a repository first")?;
        let mut fields = match action {
            Action::NewFile => vec![("Relative file path", String::new())],
            Action::Stage => vec![(
                "Relative file path",
                file.context("Select a file")?
                    .to_string_lossy()
                    .into_owned(),
            )],
            Action::Branch => vec![("New branch name", String::new())],
            Action::Commit => vec![("Commit message (staged files only)", String::new())],
            Action::Push => vec![("Remote name", String::new())],
            Action::PullRequest => vec![
                ("Base branch", String::new()),
                ("PR title", String::new()),
                ("PR body", String::new()),
                ("Draft (yes/no)", "no".into()),
            ],
        };
        fields.push(("Type RUN to confirm; Ctrl+S executes", String::new()));
        Ok(Self {
            browser,
            action,
            fields,
            selected: 0,
            error: String::new(),
        })
    }

    pub fn validate(&self) -> Result<()> {
        let required = if matches!(self.action, Action::PullRequest) {
            5
        } else {
            2
        };
        ensure!(
            self.fields.len() == required,
            "Invalid repository action form"
        );
        ensure!(
            self.fields.last().is_some_and(|(_, value)| value == "RUN"),
            "Type RUN in the confirmation field"
        );
        for (index, (_, value)) in self.fields.iter().enumerate() {
            let optional = index == 2 && matches!(self.action, Action::PullRequest);
            ensure!(
                (optional || !value.trim().is_empty()) && !value.chars().any(char::is_control),
                "Fill every required field with plain text"
            );
        }
        if matches!(self.action, Action::PullRequest) {
            ensure!(
                matches!(self.fields[3].1.as_str(), "yes" | "no"),
                "Draft must be yes or no"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub enum Op {
    Browse,
    Read(PathBuf),
    Edit(PathBuf),
    Diff,
    Apply(Form),
}

pub enum Output {
    Rows(Vec<Resource>, String),
    Text(String),
    Editor(PathBuf),
    Changed(String),
}

impl Browser {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            repo: None,
            directory: PathBuf::new(),
        }
    }

    pub fn repo_root(&self) -> Result<PathBuf> {
        let root = self
            .root
            .canonicalize()
            .context("Cannot access repository folder")?;
        let repo = self
            .repo
            .as_ref()
            .context("Open a repository first")?
            .canonicalize()?;
        ensure!(
            repo.starts_with(&root) && repo.join(".git").exists(),
            "Repository is outside the configured folder or has no .git"
        );
        Ok(repo)
    }

    pub fn path(&self, relative: &Path) -> Result<PathBuf> {
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
            "Only relative paths inside the repository are allowed"
        );
        let mut path = self.repo_root()?;
        for part in relative.components() {
            if let Component::Normal(name) = part {
                ensure!(
                    name != ".git",
                    "The .git directory cannot be browsed or edited"
                );
                path.push(name);
                let metadata =
                    fs::symlink_metadata(&path).context("Cannot access selected path")?;
                ensure!(
                    !metadata.file_type().is_symlink(),
                    "Symlinks are not followed"
                );
            }
        }
        Ok(path)
    }

    pub fn browse(&self) -> Result<Vec<Resource>> {
        let root = self
            .root
            .canonicalize()
            .context("Cannot access repository folder")?;
        let directory = if self.repo.is_some() {
            self.path(&self.directory)?
        } else {
            root.clone()
        };
        let mut rows = Vec::new();
        if let Some(parent) = directory.parent() {
            rows.push(Resource {
                name: "..".into(),
                namespace: None,
                uid: format!("{}/..", directory.display()),
                status: "Parent directory".into(),
                summary: parent.display().to_string(),
                raw: json!({"relative":"..","directory":true,"parent":true}),
            });
        }
        if self.repo.is_none() && root.join(".git").exists() {
            rows.push(entry(&root, Path::new("."), true, true)?);
        }
        for item in fs::read_dir(&directory).context("Cannot list directory")? {
            let item = item?;
            let name = item.file_name();
            if name == ".git" {
                continue;
            }
            ensure!(rows.len() < 10_000, "Directory exceeds 10,000 entries");
            let metadata = item.file_type()?;
            if self.repo.is_none() {
                if metadata.is_dir() && !metadata.is_symlink() && item.path().join(".git").exists()
                {
                    rows.push(entry(&item.path(), Path::new(&name), true, true)?);
                }
            } else {
                rows.push(entry(
                    &item.path(),
                    &self.directory.join(&name),
                    metadata.is_dir(),
                    false,
                )?);
            }
        }
        rows.sort_by_key(|row| {
            (
                !row.raw["directory"].as_bool().unwrap_or(false),
                row.name.clone(),
            )
        });
        Ok(rows)
    }

    pub fn open(&mut self, row: &Resource) -> Result<()> {
        if row.raw["parent"] == true {
            return self.up();
        }
        let relative = PathBuf::from(row.raw["relative"].as_str().context("Missing file path")?);
        if self.repo.is_none() {
            let mut candidate = self.clone();
            candidate.repo = Some(self.root.join(relative));
            candidate.repo_root()?;
            self.repo = candidate.repo;
            self.directory.clear();
        } else {
            ensure!(self.path(&relative)?.is_dir(), "Select a directory");
            self.directory = relative;
        }
        Ok(())
    }

    pub fn up(&mut self) -> Result<()> {
        if self.repo.is_some() && self.directory.pop() {
            return Ok(());
        }
        let root = self.root.canonicalize()?;
        if self.repo.is_none() || self.repo_root()? == root {
            self.root = root
                .parent()
                .context("Already at the filesystem root")?
                .to_path_buf();
        }
        self.repo = None;
        Ok(())
    }

    pub fn read(&self, relative: &Path) -> Result<(PathBuf, String)> {
        let path = self.path(relative)?;
        let file = fs::File::open(&path)?;
        ensure!(file.metadata()?.is_file(), "Select a regular file");
        ensure!(
            file.metadata()?.len() <= 1024 * 1024,
            "File exceeds the 1 MiB preview/editor limit"
        );
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 1024 * 1024 && !bytes.contains(&0),
            "File is oversized or binary"
        );
        Ok((
            path,
            String::from_utf8(bytes).context("File is not UTF-8 text")?,
        ))
    }
}

fn entry(path: &Path, relative: &Path, directory: bool, repo: bool) -> Result<Resource> {
    let name = if repo {
        path.file_name().unwrap_or(path.as_os_str())
    } else {
        relative.file_name().context("Missing filename")?
    };
    let name = name
        .to_str()
        .context("Non-UTF-8 filename is not supported")?
        .to_owned();
    let relative = relative
        .to_str()
        .context("Non-UTF-8 path is not supported")?;
    let metadata = fs::symlink_metadata(path)?;
    Ok(Resource {
        name,
        namespace: None,
        uid: path.to_string_lossy().into_owned(),
        status: if repo {
            "Repository"
        } else if metadata.file_type().is_symlink() {
            "Symlink (blocked)"
        } else if directory {
            "Directory"
        } else {
            "File"
        }
        .into(),
        summary: if directory {
            path.display().to_string()
        } else {
            format!("{} bytes", metadata.len())
        },
        raw: json!({"relative":relative,"directory":directory,"repo":repo}),
    })
}

pub fn execute(
    browser: &Browser,
    op: Op,
    mut run: impl FnMut(&str, &[String], &Path) -> Result<String>,
) -> Result<Output> {
    match op {
        Op::Browse => {
            let rows = browser.browse()?;
            let details = if browser.repo.is_some() {
                let repo = browser.repo_root()?;
                run("git", &words(&["status", "--short", "--branch"]), &repo)?
            } else {
                "Select a local Git repository. Discovery scans this folder and its immediate children only.".into()
            };
            Ok(Output::Rows(rows, details))
        }
        Op::Read(path) => Ok(Output::Text(browser.read(&path)?.1)),
        Op::Edit(path) => Ok(Output::Editor(browser.read(&path)?.0)),
        Op::Diff => {
            let repo = browser.repo_root()?;
            let unstaged = run(
                "git",
                &words(&["--no-pager", "diff", "--no-ext-diff", "--no-textconv"]),
                &repo,
            )?;
            let staged = run(
                "git",
                &words(&[
                    "--no-pager",
                    "diff",
                    "--cached",
                    "--no-ext-diff",
                    "--no-textconv",
                ]),
                &repo,
            )?;
            Ok(Output::Text(format!(
                "UNSTAGED\n{unstaged}\nSTAGED (next commit)\n{staged}"
            )))
        }
        Op::Apply(form) => {
            form.validate()?;
            ensure!(
                form.browser.repo_root()? == browser.repo_root()?,
                "Repository changed; reopen the form"
            );
            let repo = browser.repo_root()?;
            let values = form
                .fields
                .iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>();
            let result = match form.action {
                Action::NewFile => {
                    let relative = Path::new(values[0]);
                    ensure!(
                        relative.file_name().is_some_and(|name| name != ".git"),
                        "Invalid file name"
                    );
                    let parent = browser.path(relative.parent().unwrap_or(Path::new("")))?;
                    ensure!(parent.is_dir(), "Parent must be an existing directory");
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(parent.join(relative.file_name().context("Missing filename")?))?;
                    "Empty file created; select it and press e to edit.".into()
                }
                Action::Stage => {
                    let path = browser.path(Path::new(values[0]))?;
                    ensure!(
                        path.is_file(),
                        "Select a regular file; directories are not staged recursively"
                    );
                    run(
                        "git",
                        &words(&["add", "--", &format!(":(literal){}", values[0])]),
                        &repo,
                    )?
                }
                Action::Branch => {
                    ensure!(!values[0].starts_with('-'), "Invalid branch name");
                    run(
                        "git",
                        &words(&["check-ref-format", "--branch", values[0]]),
                        &repo,
                    )?;
                    run("git", &words(&["switch", "-c", values[0]]), &repo)?
                }
                Action::Commit => {
                    let staged = run(
                        "git",
                        &words(&["diff", "--cached", "--name-only", "--no-ext-diff"]),
                        &repo,
                    )?;
                    ensure!(
                        !staged.trim().is_empty(),
                        "Nothing staged. Stage specific files first; no files are staged automatically."
                    );
                    run("git", &words(&["commit", "-m", values[0]]), &repo)?
                }
                Action::Push => {
                    let branch = run("git", &words(&["symbolic-ref", "--short", "HEAD"]), &repo)?;
                    let remotes = run("git", &words(&["remote"]), &repo)?;
                    ensure!(
                        remotes.lines().any(|remote| remote == values[0])
                            && !values[0].starts_with('-'),
                        "Choose an existing remote name"
                    );
                    run(
                        "git",
                        &words(&[
                            "push",
                            "--set-upstream",
                            "--",
                            values[0],
                            &format!("HEAD:refs/heads/{}", branch.trim()),
                        ]),
                        &repo,
                    )
                    .context(
                        "Push failed or its response was lost; inspect the remote before retrying",
                    )?
                }
                Action::PullRequest => {
                    let branch = run("git", &words(&["symbolic-ref", "--short", "HEAD"]), &repo)?;
                    run(
                        "git",
                        &words(&["check-ref-format", "--branch", values[0]]),
                        &repo,
                    )?;
                    ensure!(
                        !values[0].starts_with('-') && branch.trim() != values[0],
                        "Base must be a different valid branch"
                    );
                    let mut args = words(&[
                        "pr",
                        "create",
                        "--base",
                        values[0],
                        "--head",
                        branch.trim(),
                        "--title",
                        values[1],
                        "--body",
                        values[2],
                    ]);
                    if values[3] == "yes" {
                        args.push("--draft".into());
                    }
                    run("gh", &args, &repo)
                        .context("PR creation failed or its response was lost; inspect existing PRs before retrying. No push was attempted.")?
                }
            };
            Ok(Output::Changed(format!(
                "{} completed in {}.\n{result}\nNo additional stage, commit, push, or merge was requested.",
                form.action.label(),
                repo.display()
            )))
        }
    }
}

fn words(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).into()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository(root: &Path) -> Browser {
        fs::create_dir_all(root.join(".git")).unwrap();
        let mut browser = Browser::new(root.to_path_buf());
        let row = browser
            .browse()
            .unwrap()
            .into_iter()
            .find(|row| row.raw["repo"] == true)
            .unwrap();
        browser.open(&row).unwrap();
        browser
    }

    fn confirmed(browser: &Browser, action: Action, value: &str) -> Form {
        let mut form = Form::new(browser.clone(), action, Some(Path::new(value))).unwrap();
        form.fields[0].1 = value.into();
        form.fields.last_mut().unwrap().1 = "RUN".into();
        form
    }

    #[test]
    fn parent_entry_and_backspace_ascend_repo_and_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("catalog");
        fs::create_dir_all(&root).unwrap();
        let child = root.join("repo");
        let mut browser = repository(&child);
        fs::create_dir(child.join("src")).unwrap();
        let row = browser
            .browse()
            .unwrap()
            .into_iter()
            .find(|row| row.name == "src")
            .unwrap();
        browser.open(&row).unwrap();
        let parent = browser
            .browse()
            .unwrap()
            .into_iter()
            .find(|row| row.name == "..")
            .unwrap();
        browser.open(&parent).unwrap();
        assert!(browser.directory.as_os_str().is_empty());
        assert_eq!(browser.repo.as_deref(), Some(child.as_path()));
        browser.up().unwrap();
        assert!(browser.repo.is_none());
        assert_eq!(browser.root, root.canonicalize().unwrap());
        browser.up().unwrap();
        assert_eq!(browser.root, dir.path().canonicalize().unwrap());
        assert!(Browser::new(PathBuf::from("/")).up().is_err());
    }

    #[test]
    fn catalog_discovers_immediate_repositories_and_returns_from_them() {
        let dir = tempfile::tempdir().unwrap();
        repository(&dir.path().join("repo"));
        repository(&dir.path().join("nested").join("hidden"));
        let mut browser = Browser::new(dir.path().to_path_buf());
        let rows = browser.browse().unwrap();
        assert_eq!(rows.iter().filter(|row| row.raw["repo"] == true).count(), 1);
        browser
            .open(rows.iter().find(|row| row.name == "repo").unwrap())
            .unwrap();
        browser.up().unwrap();
        assert!(browser.repo.is_none());
        assert_eq!(browser.root, dir.path());
    }

    #[test]
    fn paths_reject_git_parent_absolute_and_symlink_targets() {
        let dir = tempfile::tempdir().unwrap();
        let browser = repository(dir.path());
        for path in [".git/config", "../outside", "/tmp/outside"] {
            assert!(browser.path(Path::new(path)).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path(), dir.path().join("link")).unwrap();
            assert!(browser.path(Path::new("link")).is_err());
            assert!(browser.path(Path::new("link/file")).is_err());
        }
    }

    #[test]
    fn unconfirmed_actions_do_not_execute_and_new_files_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let browser = repository(dir.path());
        let form = Form::new(browser.clone(), Action::NewFile, None).unwrap();
        assert!(
            execute(&browser, Op::Apply(form), |_, _, _| panic!(
                "No command should run"
            ))
            .is_err()
        );
        let form = confirmed(&browser, Action::NewFile, "new.txt");
        assert!(
            execute(&browser, Op::Apply(form.clone()), |_, _, _| panic!(
                "No Git command"
            ))
            .is_ok()
        );
        fs::write(dir.path().join("new.txt"), "preserve").unwrap();
        assert!(
            execute(&browser, Op::Apply(form), |_, _, _| panic!(
                "No Git command"
            ))
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("new.txt")).unwrap(),
            "preserve"
        );
    }

    #[test]
    fn staging_is_literal_and_commit_never_stages_implicitly() {
        let dir = tempfile::tempdir().unwrap();
        let browser = repository(dir.path());
        fs::write(dir.path().join("[selected].txt"), "").unwrap();
        let form = confirmed(&browser, Action::Stage, "[selected].txt");
        execute(&browser, Op::Apply(form), |program, args, _| {
            assert_eq!(program, "git");
            assert_eq!(args, words(&["add", "--", ":(literal)[selected].txt"]));
            Ok(String::new())
        })
        .unwrap();
        let form = confirmed(&browser, Action::Commit, "message");
        assert!(
            execute(&browser, Op::Apply(form), |_, args, _| {
                assert_eq!(
                    args,
                    words(&["diff", "--cached", "--name-only", "--no-ext-diff"])
                );
                Ok(String::new())
            })
            .is_err()
        );
    }

    #[test]
    fn pr_creation_uses_explicit_head_base_and_does_not_push() {
        let dir = tempfile::tempdir().unwrap();
        let browser = repository(dir.path());
        let mut form = confirmed(&browser, Action::PullRequest, "main");
        form.fields[1].1 = "Title".into();
        form.fields[3].1 = "yes".into();
        let mut calls = Vec::new();
        execute(&browser, Op::Apply(form), |program, args, _| {
            calls.push((program.to_string(), args.to_vec()));
            Ok(if args == words(&["symbolic-ref", "--short", "HEAD"]) {
                "feature\n".into()
            } else {
                String::new()
            })
        })
        .unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[2],
            (
                "gh".into(),
                words(&[
                    "pr", "create", "--base", "main", "--head", "feature", "--title", "Title",
                    "--body", "", "--draft"
                ])
            )
        );
    }
}
