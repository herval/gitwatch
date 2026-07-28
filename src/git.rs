use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiffStat {
    pub insertions: u64,
    pub deletions: u64,
    pub binary: bool,
}

impl DiffStat {
    fn add(&mut self, other: &Self) {
        self.insertions += other.insertions;
        self.deletions += other.deletions;
        self.binary |= other.binary;
    }
}

/// Where a [`FileChange`] came from: the index/worktree pair reported by
/// `git status`, or a single `git diff` record against the branch base.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChangeSource {
    #[default]
    Worktree,
    Branch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileChange {
    pub path: PathBuf,
    pub original_path: Option<PathBuf>,
    pub index_status: char,
    pub worktree_status: char,
    pub stat: Option<DiffStat>,
    pub source: ChangeSource,
}

impl FileChange {
    pub fn is_branch(&self) -> bool {
        self.source == ChangeSource::Branch
    }

    pub fn is_untracked(&self) -> bool {
        self.index_status == '?' && self.worktree_status == '?'
    }

    pub fn is_staged(&self) -> bool {
        !self.is_branch() && !matches!(self.index_status, ' ' | '?' | '!')
    }

    pub fn has_unstaged(&self) -> bool {
        if self.is_branch() {
            return false;
        }
        self.is_untracked() || !matches!(self.worktree_status, ' ' | '?' | '!')
    }

    pub fn is_conflicted(&self) -> bool {
        matches!(
            (self.index_status, self.worktree_status),
            ('D', 'D')
                | ('A', 'U')
                | ('U', 'D')
                | ('U', 'A')
                | ('D', 'U')
                | ('A', 'A')
                | ('U', 'U')
        )
    }

    pub fn display_path(&self) -> String {
        let path = printable_path(&self.path);
        match &self.original_path {
            Some(original) if original != &self.path => {
                format!("{} → {path}", printable_path(original))
            }
            _ => path,
        }
    }

    pub fn status_code(&self) -> String {
        if self.is_untracked() {
            return "??".into();
        }
        if self.is_branch() {
            return format!("{} ", self.index_status);
        }
        format!(
            "{}{}",
            visible_status(self.index_status),
            visible_status(self.worktree_status)
        )
    }

    pub fn state_label(&self) -> &'static str {
        if self.is_untracked() {
            return "untracked";
        }
        if self.is_branch() {
            return match self.index_status {
                'A' => "added",
                'D' => "deleted",
                'R' => "renamed",
                'C' => "copied",
                'T' => "type changed",
                _ => "modified",
            };
        }
        if self.is_conflicted() {
            "conflict"
        } else if self.is_staged() && self.has_unstaged() {
            "staged + modified"
        } else if self.is_staged() {
            "staged"
        } else {
            "modified"
        }
    }

    fn pathspecs(&self) -> Vec<&OsStr> {
        let mut paths = vec![self.path.as_os_str()];
        if let Some(original) = &self.original_path
            && original != &self.path
        {
            paths.push(original.as_os_str());
        }
        paths
    }
}

/// The fork point a branch is compared against in "all changes" mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BranchBase {
    /// The ref the base was detected from, shown in the interface.
    pub label: String,
    /// The merge-base commit that diffs actually run against.
    pub commit: String,
    /// An abbreviated `commit`, shown in the interface.
    pub short: String,
}

/// Refs tried in order when no base is configured and `origin/HEAD` is unset.
const BASE_CANDIDATES: [&str; 7] = [
    "origin/main",
    "origin/master",
    "upstream/main",
    "upstream/master",
    "main",
    "master",
    "develop",
];

#[derive(Clone, Debug)]
pub struct Repo {
    root: PathBuf,
}

impl Repo {
    pub fn discover() -> Result<Self> {
        let cwd = std::env::current_dir().context("could not read the current directory")?;
        Self::discover_from(&cwd)
    }

    pub fn discover_from(path: &Path) -> Result<Self> {
        let output = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(path)
            .output()
            .context("could not run git; make sure it is installed and on PATH")?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!(if error.is_empty() {
                "the current directory is not inside a Git repository".into()
            } else {
                error
            });
        }
        let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok(Self {
            root: PathBuf::from(root),
        })
    }

    #[cfg(test)]
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn branch(&self) -> String {
        self.read_label(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .or_else(|| self.read_label(&["rev-parse", "--short", "HEAD"]))
            .unwrap_or_else(|| "unknown".into())
    }

    pub fn changes(&self) -> Result<Vec<FileChange>> {
        let output = self.git_read(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
        let mut changes = parse_status(&output.stdout)?;

        let staged = self.diff_stats(true)?;
        let unstaged = self.diff_stats(false)?;
        for change in &mut changes {
            let key = path_bytes(&change.path);
            let mut combined = DiffStat::default();
            let mut found = false;
            if let Some(stat) = staged.get(&key) {
                combined.add(stat);
                found = true;
            }
            if let Some(stat) = unstaged.get(&key) {
                combined.add(stat);
                found = true;
            }
            if found {
                change.stat = Some(combined);
            }
        }

        changes.sort_by_key(|change| change.display_path().to_lowercase());
        Ok(changes)
    }

    /// Works out which commit this branch forked from.
    ///
    /// `configured` short-circuits the detection chain, so `--base` always wins.
    pub fn resolve_base(&self, configured: Option<&str>) -> Result<BranchBase> {
        let label = match configured {
            Some(reference) => {
                if !self.resolves(reference) {
                    bail!("{reference} is not a ref in this repository");
                }
                reference.to_owned()
            }
            None => self.detect_base()?,
        };
        let commit = self
            .read_label(&["merge-base", &label, "HEAD"])
            .filter(|value| !value.is_empty())
            .with_context(|| {
                format!("{label} and HEAD do not share history, so there is no fork point")
            })?;
        let short = self
            .read_label(&["rev-parse", "--short", &commit])
            .unwrap_or_else(|| commit.chars().take(7).collect());
        Ok(BranchBase {
            label,
            commit,
            short,
        })
    }

    /// Every path that differs between the fork point and the working tree,
    /// including untracked files, which no diff would report.
    pub fn branch_changes(&self, base: &BranchBase) -> Result<Vec<FileChange>> {
        let output =
            self.git_read(&["diff", "--name-status", "-z", "--no-ext-diff", &base.commit])?;
        let mut changes = parse_name_status(&output.stdout)?;

        let output = self.git_read(&["diff", "--numstat", "-z", "--no-ext-diff", &base.commit])?;
        let stats = parse_numstat(&output.stdout)?;
        for change in &mut changes {
            if let Some(stat) = stats.get(&path_bytes(&change.path)) {
                change.stat = Some(stat.clone());
            }
        }

        let output = self.git_read(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
        changes.extend(
            parse_status(&output.stdout)?
                .into_iter()
                .filter_map(|mut change| {
                    change.source = ChangeSource::Branch;
                    change.is_untracked().then_some(change)
                }),
        );

        changes.sort_by_key(|change| change.display_path().to_lowercase());
        Ok(changes)
    }

    /// The patch for one path across the whole branch, fork point to worktree.
    pub fn branch_diff(&self, base: &BranchBase, change: &FileChange) -> Result<String> {
        if change.is_untracked() {
            return Ok(format!(
                "── UNTRACKED ──\n{}",
                self.untracked_patch(change)?
            ));
        }
        let mut args = vec![
            OsString::from("diff"),
            OsString::from("--no-color"),
            OsString::from("--no-ext-diff"),
            OsString::from(&base.commit),
            OsString::from("--"),
        ];
        args.extend(change.pathspecs().into_iter().map(OsString::from));
        let output = self.git_read_os(&args)?;
        let patch = String::from_utf8_lossy(&output.stdout);
        if patch.is_empty() {
            Ok("No textual diff is available for this change.".into())
        } else {
            Ok(format!("── vs {} ──\n{patch}", base.label))
        }
    }

    fn detect_base(&self) -> Result<String> {
        let branch = self.branch();
        let detected = self
            .read_label(&[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "origin/HEAD",
            ])
            // Git echoes the argument back instead of failing when origin/HEAD is unset.
            .filter(|value| value != "origin/HEAD" && !value.is_empty())
            .or_else(|| {
                BASE_CANDIDATES
                    .iter()
                    .find(|candidate| self.resolves(candidate))
                    .map(|candidate| (*candidate).to_owned())
            })
            .context(
                "could not work out which branch this one forked from; pass --base <ref> to choose",
            )?;

        // Standing on the base branch itself, its upstream is the useful comparison.
        if short_ref(&detected) == branch
            && let Some(upstream) = self
                .read_label(&[
                    "rev-parse",
                    "--abbrev-ref",
                    "--symbolic-full-name",
                    "@{upstream}",
                ])
                .filter(|value| !value.is_empty())
        {
            return Ok(upstream);
        }
        Ok(detected)
    }

    fn resolves(&self, reference: &str) -> bool {
        self.command()
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{reference}^{{commit}}"),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Untracked files have nothing to diff against, so compare them to nothing.
    fn untracked_patch(&self, change: &FileChange) -> Result<String> {
        let mut command = self.command();
        command.args(["diff", "--no-index", "--no-color", "--no-ext-diff", "--"]);
        command.arg(null_device()).arg(&change.path);
        let output = command
            .output()
            .context("could not generate untracked diff")?;
        // git diff --no-index returns 1 when it successfully finds differences.
        if !output.status.success() && output.status.code() != Some(1) {
            return command_error("git diff", &output);
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn diff(&self, change: &FileChange) -> Result<String> {
        let mut sections = Vec::new();
        if change.is_staged() {
            let args = self.diff_args(true, change);
            let output = self.git_read_os(&args)?;
            let patch = String::from_utf8_lossy(&output.stdout);
            if !patch.is_empty() {
                sections.push(format!("── STAGED ──\n{patch}"));
            }
        }
        if change.has_unstaged() && !change.is_untracked() {
            let args = self.diff_args(false, change);
            let output = self.git_read_os(&args)?;
            let patch = String::from_utf8_lossy(&output.stdout);
            if !patch.is_empty() {
                sections.push(format!("── UNSTAGED ──\n{patch}"));
            }
        }
        if change.is_untracked() {
            sections.push(format!(
                "── UNTRACKED ──\n{}",
                self.untracked_patch(change)?
            ));
        }

        if sections.is_empty() {
            Ok("No textual diff is available for this change.".into())
        } else {
            Ok(sections.join("\n"))
        }
    }

    pub fn stage(&self, change: &FileChange) -> Result<String> {
        let mut args = vec![
            OsString::from("add"),
            OsString::from("-A"),
            OsString::from("--"),
        ];
        args.extend(change.pathspecs().into_iter().map(OsString::from));
        self.git_write_os(&args)?;
        Ok(format!("staged {}", change.display_path()))
    }

    pub fn unstage(&self, change: &FileChange) -> Result<String> {
        if !change.is_staged() {
            bail!("{} has no staged changes", change.display_path());
        }
        let pathspecs = change.pathspecs();
        if self.has_head() {
            let mut args = vec![
                OsString::from("restore"),
                OsString::from("--staged"),
                OsString::from("--"),
            ];
            args.extend(pathspecs.into_iter().map(OsString::from));
            self.git_write_os(&args)?;
        } else {
            let mut args = vec![
                OsString::from("rm"),
                OsString::from("--cached"),
                OsString::from("-r"),
                OsString::from("--ignore-unmatch"),
                OsString::from("--"),
            ];
            args.extend(pathspecs.into_iter().map(OsString::from));
            self.git_write_os(&args)?;
        }
        Ok(format!("unstaged {}", change.display_path()))
    }

    pub fn discard(&self, change: &FileChange) -> Result<String> {
        if !change.has_unstaged() {
            bail!(
                "{} has no unstaged changes to discard",
                change.display_path()
            );
        }
        if change.is_untracked() {
            let args = [
                OsString::from("clean"),
                OsString::from("-f"),
                OsString::from("--"),
                change.path.as_os_str().to_owned(),
            ];
            self.git_write_os(&args)?;
            Ok(format!("deleted untracked {}", change.display_path()))
        } else {
            let args = [
                OsString::from("restore"),
                OsString::from("--worktree"),
                OsString::from("--"),
                change.path.as_os_str().to_owned(),
            ];
            self.git_write_os(&args)?;
            Ok(format!(
                "discarded unstaged changes in {}",
                change.display_path()
            ))
        }
    }

    pub fn stage_all(&self) -> Result<String> {
        self.git_write(&["add", "-A", "--", ":/"])?;
        Ok("staged all changes".into())
    }

    pub fn unstage_all(&self) -> Result<String> {
        if self.has_head() {
            self.git_write(&["restore", "--staged", "--", ":/"])?;
        } else {
            self.git_write(&["rm", "--cached", "-r", "--ignore-unmatch", "--", "."])?;
        }
        Ok("unstaged all changes".into())
    }

    pub fn commit(&self, message: &str) -> Result<String> {
        if message.trim().is_empty() {
            bail!("commit message cannot be empty");
        }
        let mut command = self.command();
        command
            .args(["commit", "--file", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().context("could not start git commit")?;
        child
            .stdin
            .take()
            .context("could not open git commit input")?
            .write_all(message.as_bytes())
            .context("could not send the commit message to git")?;
        let output = child
            .wait_with_output()
            .context("git commit did not finish")?;
        if !output.status.success() {
            return command_error("git commit", &output);
        }
        let summary = String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or("commit created")
            .trim()
            .to_owned();
        Ok(if summary.is_empty() {
            "commit created".into()
        } else {
            summary
        })
    }

    fn diff_args(&self, staged: bool, change: &FileChange) -> Vec<OsString> {
        let mut args = vec![OsString::from("diff")];
        if staged {
            args.push(OsString::from("--cached"));
        }
        args.extend([
            OsString::from("--no-color"),
            OsString::from("--no-ext-diff"),
            OsString::from("--"),
        ]);
        args.extend(change.pathspecs().into_iter().map(OsString::from));
        args
    }

    fn diff_stats(&self, staged: bool) -> Result<HashMap<Vec<u8>, DiffStat>> {
        let mut args = vec!["diff", "--numstat", "-z", "--no-ext-diff"];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        let output = self.git_read(&args)?;
        parse_numstat(&output.stdout)
    }

    fn has_head(&self) -> bool {
        self.command()
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn read_label(&self, args: &[&str]) -> Option<String> {
        let output = self.command().args(args).output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn git_read(&self, args: &[&str]) -> Result<Output> {
        let mut command = self.command();
        command.env("GIT_OPTIONAL_LOCKS", "0").args(args);
        let output = command.output().context("could not run git")?;
        if output.status.success() {
            Ok(output)
        } else {
            command_error("git", &output)
        }
    }

    fn git_read_os(&self, args: &[OsString]) -> Result<Output> {
        let mut command = self.command();
        command.env("GIT_OPTIONAL_LOCKS", "0").args(args);
        let output = command.output().context("could not run git")?;
        if output.status.success() {
            Ok(output)
        } else {
            command_error("git", &output)
        }
    }

    fn git_write(&self, args: &[&str]) -> Result<Output> {
        let output = self
            .command()
            .args(args)
            .output()
            .context("could not run git")?;
        if output.status.success() {
            Ok(output)
        } else {
            command_error("git", &output)
        }
    }

    fn git_write_os(&self, args: &[OsString]) -> Result<Output> {
        let output = self
            .command()
            .args(args)
            .output()
            .context("could not run git")?;
        if output.status.success() {
            Ok(output)
        } else {
            command_error("git", &output)
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command.current_dir(&self.root);
        command
    }
}

fn command_error<T>(operation: &str, output: &Output) -> Result<T> {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    bail!(if detail.is_empty() {
        format!("{operation} failed with {}", output.status)
    } else {
        detail
    })
}

fn parse_status(bytes: &[u8]) -> Result<Vec<FileChange>> {
    let fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    let mut changes = Vec::new();
    let mut index = 0;
    while index < fields.len() {
        let field = fields[index];
        if field.is_empty() {
            index += 1;
            continue;
        }
        if field.len() < 3 || field[2] != b' ' {
            bail!("git returned an invalid porcelain status record");
        }
        let index_status = field[0] as char;
        let worktree_status = field[1] as char;
        let path = bytes_path(&field[3..]);
        let has_original =
            matches!(index_status, 'R' | 'C') || matches!(worktree_status, 'R' | 'C');
        let original_path = if has_original {
            index += 1;
            let original = fields
                .get(index)
                .filter(|value| !value.is_empty())
                .context("git returned a rename without its original path")?;
            Some(bytes_path(original))
        } else {
            None
        };
        changes.push(FileChange {
            path,
            original_path,
            index_status,
            worktree_status,
            stat: None,
            source: ChangeSource::Worktree,
        });
        index += 1;
    }
    Ok(changes)
}

/// Parses `git diff --name-status -z`, whose records are unlike porcelain
/// status: the status has no trailing space, and rename or copy records carry a
/// similarity score followed by both paths.
fn parse_name_status(bytes: &[u8]) -> Result<Vec<FileChange>> {
    let fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    let mut changes = Vec::new();
    let mut index = 0;
    while index < fields.len() {
        let field = fields[index];
        if field.is_empty() {
            index += 1;
            continue;
        }
        let status = field[0] as char;
        let next_path = |index: &mut usize| -> Result<PathBuf> {
            *index += 1;
            fields
                .get(*index)
                .filter(|value| !value.is_empty())
                .map(|value| bytes_path(value))
                .context("git returned an incomplete name-status record")
        };
        let (path, original_path) = if matches!(status, 'R' | 'C') {
            let original = next_path(&mut index)?;
            (next_path(&mut index)?, Some(original))
        } else {
            (next_path(&mut index)?, None)
        };
        changes.push(FileChange {
            path,
            original_path,
            index_status: status,
            worktree_status: ' ',
            stat: None,
            source: ChangeSource::Branch,
        });
        index += 1;
    }
    Ok(changes)
}

/// `origin/main` and `refs/heads/main` both name the branch `main`.
fn short_ref(reference: &str) -> &str {
    reference.rsplit('/').next().unwrap_or(reference)
}

fn parse_numstat(bytes: &[u8]) -> Result<HashMap<Vec<u8>, DiffStat>> {
    let fields: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
    let mut stats: HashMap<Vec<u8>, DiffStat> = HashMap::new();
    let mut index = 0;
    while index < fields.len() {
        let field = fields[index];
        if field.is_empty() {
            index += 1;
            continue;
        }
        let first_tab = field.iter().position(|byte| *byte == b'\t');
        let second_tab = first_tab.and_then(|first| {
            field[first + 1..]
                .iter()
                .position(|byte| *byte == b'\t')
                .map(|second| first + 1 + second)
        });
        let (first_tab, second_tab) = match (first_tab, second_tab) {
            (Some(first), Some(second)) => (first, second),
            _ => bail!("git returned an invalid numstat record"),
        };
        let added = &field[..first_tab];
        let deleted = &field[first_tab + 1..second_tab];
        let mut path = &field[second_tab + 1..];
        if path.is_empty() {
            // With -z, rename records store old and new paths in the next fields.
            index += 2;
            path = fields
                .get(index)
                .filter(|value| !value.is_empty())
                .context("git returned an incomplete rename numstat record")?;
        }
        let binary = added == b"-" || deleted == b"-";
        let stat = DiffStat {
            insertions: if binary { 0 } else { parse_count(added)? },
            deletions: if binary { 0 } else { parse_count(deleted)? },
            binary,
        };
        stats.entry(path.to_vec()).or_default().add(&stat);
        index += 1;
    }
    Ok(stats)
}

fn parse_count(value: &[u8]) -> Result<u64> {
    std::str::from_utf8(value)
        .context("git returned a non-UTF-8 line count")?
        .parse()
        .context("git returned an invalid line count")
}

fn visible_status(status: char) -> char {
    if status == ' ' { '·' } else { status }
}

fn printable_path(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .flat_map(|character| character.escape_default())
        .collect()
}

#[cfg(unix)]
fn bytes_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

#[cfg(not(unix))]
fn bytes_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_status_with_spaces_and_rename() {
        let parsed =
            parse_status(b" M file with spaces.txt\0R  new.txt\0old.txt\0?? new file\0").unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].path, PathBuf::from("file with spaces.txt"));
        assert_eq!(parsed[1].path, PathBuf::from("new.txt"));
        assert_eq!(parsed[1].original_path, Some(PathBuf::from("old.txt")));
        assert!(parsed[2].is_untracked());
    }

    #[test]
    fn parses_regular_binary_and_rename_numstats() {
        let parsed =
            parse_numstat(b"12\t3\tfile.txt\0-\t-\timage.png\x005\t1\t\0old.rs\0new.rs\0").unwrap();
        assert_eq!(parsed[b"file.txt".as_slice()].insertions, 12);
        assert!(parsed[b"image.png".as_slice()].binary);
        assert_eq!(parsed[b"new.rs".as_slice()].deletions, 1);
    }

    #[test]
    fn detects_mixed_and_conflicted_states() {
        let mixed = FileChange {
            path: "file".into(),
            original_path: None,
            index_status: 'M',
            worktree_status: 'M',
            stat: None,
            source: ChangeSource::Worktree,
        };
        assert!(mixed.is_staged());
        assert!(mixed.has_unstaged());
        assert_eq!(mixed.state_label(), "staged + modified");

        let conflict = FileChange {
            index_status: 'U',
            worktree_status: 'U',
            ..mixed
        };
        assert!(conflict.is_conflicted());
    }

    #[test]
    fn repository_actions_preserve_worktree_content() {
        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        git(directory.path(), &["config", "user.name", "Gitwatch Tests"]);
        git(
            directory.path(),
            &["config", "user.email", "gitwatch@example.com"],
        );
        fs::write(directory.path().join("file.txt"), "one\n").unwrap();

        let repo = Repo::at(directory.path().to_owned());
        let untracked = repo.changes().unwrap().remove(0);
        assert!(untracked.is_untracked());
        repo.stage(&untracked).unwrap();
        let staged = repo.changes().unwrap().remove(0);
        assert!(staged.is_staged());
        repo.unstage(&staged).unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join("file.txt")).unwrap(),
            "one\n"
        );
        assert!(repo.changes().unwrap().remove(0).is_untracked());
    }

    #[test]
    fn shows_both_patches_and_can_commit() {
        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        git(directory.path(), &["config", "user.name", "Gitwatch Tests"]);
        git(
            directory.path(),
            &["config", "user.email", "gitwatch@example.com"],
        );
        fs::write(directory.path().join("file.txt"), "one\n").unwrap();
        git(directory.path(), &["add", "file.txt"]);
        git(directory.path(), &["commit", "-qm", "initial"]);
        fs::write(directory.path().join("file.txt"), "one\ntwo\n").unwrap();
        git(directory.path(), &["add", "file.txt"]);
        fs::write(directory.path().join("file.txt"), "one\ntwo\nthree\n").unwrap();

        let repo = Repo::at(directory.path().to_owned());
        let mixed = repo.changes().unwrap().remove(0);
        let diff = repo.diff(&mixed).unwrap();
        assert!(diff.contains("STAGED"));
        assert!(diff.contains("UNSTAGED"));
        repo.commit("add two").unwrap();
        assert_eq!(repo.changes().unwrap().len(), 1);
        assert!(!repo.changes().unwrap()[0].is_staged());
    }

    #[test]
    fn stage_all_and_unstage_all_work_without_head() {
        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        fs::write(directory.path().join("one.txt"), "one\n").unwrap();
        fs::write(directory.path().join("two.txt"), "two\n").unwrap();
        let repo = Repo::at(directory.path().to_owned());

        repo.stage_all().unwrap();
        assert!(repo.changes().unwrap().iter().all(FileChange::is_staged));
        repo.unstage_all().unwrap();
        let changes = repo.changes().unwrap();
        assert_eq!(changes.len(), 2);
        assert!(changes.iter().all(FileChange::is_untracked));
    }

    #[test]
    fn untracked_diff_is_a_unified_patch() {
        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        fs::write(directory.path().join("new.txt"), "first\nsecond\n").unwrap();
        let repo = Repo::at(directory.path().to_owned());

        let change = repo.changes().unwrap().remove(0);
        let diff = repo.diff(&change).unwrap();
        assert!(diff.contains("UNTRACKED"));
        assert!(diff.contains("+first"));
        assert!(diff.contains("+second"));
    }

    #[test]
    fn a_failing_commit_hook_returns_its_message() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        git(directory.path(), &["config", "user.name", "Gitwatch Tests"]);
        git(
            directory.path(),
            &["config", "user.email", "gitwatch@example.com"],
        );
        fs::write(directory.path().join("file.txt"), "one\n").unwrap();
        git(directory.path(), &["add", "file.txt"]);
        let hook = directory.path().join(".git/hooks/pre-commit");
        fs::write(&hook, "#!/bin/sh\necho blocked-by-test >&2\nexit 1\n").unwrap();
        let mut permissions = fs::metadata(&hook).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&hook, permissions).unwrap();

        let repo = Repo::at(directory.path().to_owned());
        let error = repo.commit("should fail").unwrap_err().to_string();
        assert!(error.contains("blocked-by-test"));
        assert!(repo.changes().unwrap()[0].is_staged());
    }

    #[test]
    fn unstaging_a_rename_preserves_both_pathspecs() {
        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        git(directory.path(), &["config", "user.name", "Gitwatch Tests"]);
        git(
            directory.path(),
            &["config", "user.email", "gitwatch@example.com"],
        );
        fs::write(directory.path().join("old.txt"), "content\n").unwrap();
        git(directory.path(), &["add", "old.txt"]);
        git(directory.path(), &["commit", "-qm", "initial"]);
        fs::rename(
            directory.path().join("old.txt"),
            directory.path().join("new.txt"),
        )
        .unwrap();

        let repo = Repo::at(directory.path().to_owned());
        repo.stage_all().unwrap();
        let rename = repo.changes().unwrap().remove(0);
        assert_eq!(rename.index_status, 'R');
        assert_eq!(rename.original_path, Some(PathBuf::from("old.txt")));
        repo.unstage(&rename).unwrap();

        let changes = repo.changes().unwrap();
        assert_eq!(changes.len(), 2);
        assert!(directory.path().join("new.txt").exists());
        assert!(!directory.path().join("old.txt").exists());
    }

    #[test]
    fn discard_restores_index_content_and_deletes_untracked_files() {
        let directory = tempfile::tempdir().unwrap();
        git(directory.path(), &["init", "-q"]);
        git(directory.path(), &["config", "user.name", "Gitwatch Tests"]);
        git(
            directory.path(),
            &["config", "user.email", "gitwatch@example.com"],
        );
        let tracked_path = directory.path().join("tracked.txt");
        fs::write(&tracked_path, "committed\n").unwrap();
        git(directory.path(), &["add", "tracked.txt"]);
        git(directory.path(), &["commit", "-qm", "initial"]);
        fs::write(&tracked_path, "staged\n").unwrap();
        git(directory.path(), &["add", "tracked.txt"]);
        fs::write(&tracked_path, "unstaged\n").unwrap();
        let untracked_path = directory.path().join("untracked.txt");
        fs::write(&untracked_path, "temporary\n").unwrap();

        let repo = Repo::at(directory.path().to_owned());
        let changes = repo.changes().unwrap();
        let tracked = changes
            .iter()
            .find(|change| change.path == Path::new("tracked.txt"))
            .unwrap();
        repo.discard(tracked).unwrap();
        assert_eq!(fs::read_to_string(&tracked_path).unwrap(), "staged\n");
        assert!(repo.changes().unwrap().iter().any(|change| {
            change.path == Path::new("tracked.txt") && change.is_staged() && !change.has_unstaged()
        }));

        let untracked = repo
            .changes()
            .unwrap()
            .into_iter()
            .find(|change| change.path == Path::new("untracked.txt"))
            .unwrap();
        repo.discard(&untracked).unwrap();
        assert!(!untracked_path.exists());
    }

    #[test]
    fn parses_name_status_records_including_renames() {
        let parsed =
            parse_name_status(b"M\0a.txt\0R100\0old.rs\0new.rs\0A\0new.txt\0D\0gone.txt\0")
                .unwrap();
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0].path, PathBuf::from("a.txt"));
        assert_eq!(parsed[0].state_label(), "modified");
        assert_eq!(parsed[1].path, PathBuf::from("new.rs"));
        assert_eq!(parsed[1].original_path, Some(PathBuf::from("old.rs")));
        assert_eq!(parsed[1].state_label(), "renamed");
        assert_eq!(parsed[2].state_label(), "added");
        assert_eq!(parsed[3].state_label(), "deleted");
        // Branch changes are never stageable, whatever letter they carry.
        assert!(parsed.iter().all(|change| !change.is_staged()));
        assert!(parsed.iter().all(|change| !change.has_unstaged()));
    }

    #[test]
    fn branch_changes_span_commits_staging_and_untracked_files() {
        let directory = tempfile::tempdir().unwrap();
        let repo = init_repo(directory.path());
        fs::write(directory.path().join("base.txt"), "base\n").unwrap();
        git(directory.path(), &["add", "base.txt"]);
        git(directory.path(), &["commit", "-qm", "initial"]);
        git(directory.path(), &["checkout", "-qb", "feature"]);

        fs::write(directory.path().join("committed.txt"), "committed\n").unwrap();
        git(directory.path(), &["add", "committed.txt"]);
        git(directory.path(), &["commit", "-qm", "on the branch"]);
        fs::write(directory.path().join("staged.txt"), "staged\n").unwrap();
        git(directory.path(), &["add", "staged.txt"]);
        fs::write(directory.path().join("base.txt"), "base edited\n").unwrap();
        fs::write(directory.path().join("loose.txt"), "loose\n").unwrap();

        let base = repo.resolve_base(None).unwrap();
        assert_eq!(base.label, "main");
        let changes = repo.branch_changes(&base).unwrap();
        let labelled: Vec<(String, &str)> = changes
            .iter()
            .map(|change| (change.display_path(), change.state_label()))
            .collect();
        assert_eq!(
            labelled,
            vec![
                ("base.txt".into(), "modified"),
                ("committed.txt".into(), "added"),
                ("loose.txt".into(), "untracked"),
                ("staged.txt".into(), "added"),
            ]
        );

        // The committed file is invisible to the working-tree view but present here.
        assert!(
            !repo
                .changes()
                .unwrap()
                .iter()
                .any(|change| change.path == Path::new("committed.txt"))
        );
        let committed = changes
            .iter()
            .find(|change| change.path == Path::new("committed.txt"))
            .unwrap();
        let patch = repo.branch_diff(&base, committed).unwrap();
        assert!(patch.contains("── vs main ──"));
        assert!(patch.contains("+committed"));

        let loose = changes
            .iter()
            .find(|change| change.path == Path::new("loose.txt"))
            .unwrap();
        assert!(repo.branch_diff(&base, loose).unwrap().contains("+loose"));
    }

    #[test]
    fn base_detection_falls_back_and_reports_unknown_refs() {
        let directory = tempfile::tempdir().unwrap();
        let repo = init_repo(directory.path());
        fs::write(directory.path().join("file.txt"), "one\n").unwrap();
        git(directory.path(), &["add", "file.txt"]);
        git(directory.path(), &["commit", "-qm", "initial"]);
        git(directory.path(), &["checkout", "-qb", "feature"]);

        // No remote and no origin/HEAD, so the candidate list has to carry it.
        assert_eq!(repo.resolve_base(None).unwrap().label, "main");
        assert_eq!(repo.resolve_base(Some("main")).unwrap().label, "main");
        let error = repo
            .resolve_base(Some("origin/nope"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("origin/nope"), "{error}");
    }

    #[test]
    fn standing_on_the_base_branch_has_no_branch_changes() {
        let directory = tempfile::tempdir().unwrap();
        let repo = init_repo(directory.path());
        fs::write(directory.path().join("file.txt"), "one\n").unwrap();
        git(directory.path(), &["add", "file.txt"]);
        git(directory.path(), &["commit", "-qm", "initial"]);

        let base = repo.resolve_base(None).unwrap();
        assert_eq!(base.label, "main");
        assert!(repo.branch_changes(&base).unwrap().is_empty());
    }

    fn init_repo(path: &Path) -> Repo {
        git(path, &["init", "-q", "--initial-branch=main"]);
        git(path, &["config", "user.name", "Gitwatch Tests"]);
        git(path, &["config", "user.email", "gitwatch@example.com"]);
        Repo::at(path.to_owned())
    }

    fn git(path: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
