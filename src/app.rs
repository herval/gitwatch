use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::diff::{
    DisplayLine, find_source_line, layout_diff, logical_index_at_visual, parse_unified_diff,
    visual_index_for_logical,
};
use crate::git::{BranchBase, FileChange, Repo};

const MESSAGE_LIFETIME: Duration = Duration::from_secs(4);

#[derive(Debug)]
pub struct Notice {
    pub text: String,
    pub error: bool,
    created_at: Instant,
}

#[derive(Debug)]
pub struct DiffView {
    pub path: std::path::PathBuf,
    pub title: String,
    pub text: String,
    pub vertical: u16,
    pub horizontal: u16,
    pub viewport_height: u16,
    pub goto_line: Option<String>,
    pub search_input: Option<String>,
    pub search_query: Option<String>,
    pub wrap: bool,
    pub content_width: u16,
}

impl DiffView {
    pub fn line_count(&self) -> usize {
        self.display_lines().len().max(1)
    }

    fn max_vertical(&self) -> u16 {
        self.line_count()
            .saturating_sub(self.viewport_height as usize)
            .min(u16::MAX as usize) as u16
    }

    fn clamp_scroll(&mut self) {
        self.vertical = self.vertical.min(self.max_vertical());
    }

    fn display_lines(&self) -> Vec<DisplayLine> {
        layout_diff(
            &parse_unified_diff(&self.text),
            self.content_width.max(1) as usize,
            self.wrap,
        )
    }

    fn logical_at_scroll(&self) -> usize {
        logical_index_at_visual(&self.display_lines(), self.vertical as usize)
    }

    fn scroll_to_logical(&mut self, logical: usize) {
        self.vertical = visual_index_for_logical(&self.display_lines(), logical)
            .min(self.max_vertical() as usize) as u16;
    }

    pub fn set_content_width(&mut self, width: u16) {
        let width = width.max(1);
        if self.content_width != width {
            let logical = self.logical_at_scroll();
            self.content_width = width;
            self.scroll_to_logical(logical);
        }
    }

    fn toggle_wrap(&mut self) {
        let logical = self.logical_at_scroll();
        self.wrap = !self.wrap;
        if self.wrap {
            self.horizontal = 0;
        }
        self.scroll_to_logical(logical);
    }
}

#[derive(Debug)]
pub enum Screen {
    List,
    Diff(DiffView),
    Help,
    Commit(String),
    ConfirmDiscard(FileChange),
}

/// Which set of changes the list is showing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewMode {
    /// Uncommitted index and worktree state — the default.
    Worktree,
    /// Everything on this branch since it forked from its base.
    Branch,
}

pub struct App {
    pub repo: Repo,
    pub branch: String,
    pub changes: Vec<FileChange>,
    pub selected: usize,
    pub screen: Screen,
    pub notice: Option<Notice>,
    pub should_quit: bool,
    pub mode: ViewMode,
    pub base: Option<BranchBase>,
    pub base_error: Option<String>,
    base_override: Option<String>,
}

impl App {
    pub fn new(repo: Repo, base_override: Option<String>, branch_mode: bool) -> Self {
        let branch = repo.branch();
        let mut app = Self {
            repo,
            branch,
            changes: Vec::new(),
            selected: 0,
            screen: Screen::List,
            notice: None,
            should_quit: false,
            mode: if branch_mode {
                ViewMode::Branch
            } else {
                ViewMode::Worktree
            },
            base: None,
            base_error: None,
            base_override,
        };
        app.refresh();
        app
    }

    #[cfg(test)]
    pub fn test(repo: Repo, changes: Vec<FileChange>) -> Self {
        Self {
            repo,
            branch: "main".into(),
            changes,
            selected: 0,
            screen: Screen::List,
            notice: None,
            should_quit: false,
            mode: ViewMode::Worktree,
            base: None,
            base_error: None,
            base_override: None,
        }
    }

    pub fn is_branch_mode(&self) -> bool {
        self.mode == ViewMode::Branch
    }

    pub fn selected_change(&self) -> Option<&FileChange> {
        self.changes.get(self.selected)
    }

    pub fn refresh(&mut self) {
        let selected_path = match &self.screen {
            Screen::Diff(diff) => Some(diff.path.clone()),
            _ => self.selected_change().map(|change| change.path.clone()),
        };
        match self.collect_changes() {
            Ok(changes) => {
                self.changes = changes;
                self.branch = self.repo.branch();
                self.selected = selected_path
                    .as_ref()
                    .and_then(|path| self.changes.iter().position(|change| &change.path == path))
                    .unwrap_or_else(|| self.selected.min(self.changes.len().saturating_sub(1)));
                self.refresh_open_diff();
            }
            Err(error) => self.set_notice(error.to_string(), true),
        }
    }

    /// Re-resolves the fork point every refresh so commits landing on the base
    /// branch show up. A base that will not resolve is reported in the list
    /// body rather than the notice line, which refreshes once a second.
    fn collect_changes(&mut self) -> anyhow::Result<Vec<FileChange>> {
        if !self.is_branch_mode() {
            self.base = None;
            self.base_error = None;
            return self.repo.changes();
        }
        match self.repo.resolve_base(self.base_override.as_deref()) {
            Ok(base) => {
                let changes = self.repo.branch_changes(&base)?;
                self.base = Some(base);
                self.base_error = None;
                Ok(changes)
            }
            Err(error) => {
                self.base = None;
                self.base_error = Some(error.to_string());
                Ok(Vec::new())
            }
        }
    }

    fn toggle_mode(&mut self) {
        self.mode = if self.is_branch_mode() {
            ViewMode::Worktree
        } else {
            ViewMode::Branch
        };
        self.selected = 0;
        self.refresh();
        let message = match (self.mode, &self.base) {
            (ViewMode::Branch, Some(base)) => format!("showing all changes vs {}", base.label),
            (ViewMode::Branch, None) => "showing all changes".into(),
            (ViewMode::Worktree, _) => "showing the working tree".into(),
        };
        self.set_notice(message, false);
    }

    /// Staging, discarding, and committing all act on the index, which the
    /// branch view does not describe.
    fn reject_in_branch_mode(&mut self, action: &str) -> bool {
        if self.is_branch_mode() {
            self.set_notice(
                format!("cannot {action} while showing all changes — press a to go back"),
                true,
            );
            return true;
        }
        false
    }

    fn diff_for(&self, change: &FileChange) -> anyhow::Result<String> {
        match &self.base {
            Some(base) if self.is_branch_mode() => self.repo.branch_diff(base, change),
            _ => self.repo.diff(change),
        }
    }

    pub fn expire_notice(&mut self) {
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.created_at.elapsed() >= MESSAGE_LIFETIME)
        {
            self.notice = None;
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if matches!(key.kind, KeyEventKind::Release) {
            return;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.should_quit = true;
            return;
        }
        match self.screen {
            Screen::List => self.handle_list_key(key),
            Screen::Diff(_) => self.handle_diff_key(key),
            Screen::Help => self.handle_help_key(key),
            Screen::Commit(_) => self.handle_commit_key(key),
            Screen::ConfirmDiscard(_) => self.handle_discard_key(key),
        }
    }

    fn handle_list_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.changes.is_empty() {
                    self.selected = (self.selected + 1).min(self.changes.len() - 1);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Home | KeyCode::Char('g') => self.selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                self.selected = self.changes.len().saturating_sub(1);
            }
            KeyCode::Enter => self.open_diff(),
            KeyCode::Char('a') => self.toggle_mode(),
            KeyCode::Char('s') => {
                if self.reject_in_branch_mode("stage") {
                    return;
                }
                let result = self
                    .selected_change()
                    .cloned()
                    .map(|change| self.repo.stage(&change))
                    .unwrap_or_else(|| Err(anyhow::anyhow!("there are no changes to stage")));
                self.finish_action(result);
            }
            KeyCode::Char('u') => {
                if self.reject_in_branch_mode("unstage") {
                    return;
                }
                let result = self
                    .selected_change()
                    .cloned()
                    .map(|change| self.repo.unstage(&change))
                    .unwrap_or_else(|| Err(anyhow::anyhow!("there are no changes to unstage")));
                self.finish_action(result);
            }
            KeyCode::Char('S') => {
                if self.reject_in_branch_mode("stage") {
                    return;
                }
                let result = if self.changes.is_empty() {
                    Err(anyhow::anyhow!("there are no changes to stage"))
                } else {
                    self.repo.stage_all()
                };
                self.finish_action(result);
            }
            KeyCode::Char('U') => {
                if self.reject_in_branch_mode("unstage") {
                    return;
                }
                let result = if self.changes.iter().any(FileChange::is_staged) {
                    self.repo.unstage_all()
                } else {
                    Err(anyhow::anyhow!("there are no staged changes"))
                };
                self.finish_action(result);
            }
            KeyCode::Char('d') => {
                if self.reject_in_branch_mode("discard") {
                    return;
                }
                let Some(change) = self.selected_change().cloned() else {
                    self.set_notice("there are no changes to discard".into(), true);
                    return;
                };
                if change.has_unstaged() {
                    self.screen = Screen::ConfirmDiscard(change);
                } else {
                    self.set_notice(
                        format!(
                            "{} has no unstaged changes to discard",
                            change.display_path()
                        ),
                        true,
                    );
                }
            }
            KeyCode::Char('c') => {
                if self.reject_in_branch_mode("commit") {
                    return;
                }
                if self.changes.iter().any(FileChange::is_staged) {
                    self.screen = Screen::Commit(String::new());
                } else {
                    self.set_notice("there are no staged changes to commit".into(), true);
                }
            }
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Char('?') => self.screen = Screen::Help,
            _ => {}
        }
    }

    fn handle_diff_key(&mut self, key: KeyEvent) {
        if matches!(&self.screen, Screen::Diff(diff) if diff.search_input.is_some()) {
            self.handle_search_key(key);
            return;
        }
        if matches!(&self.screen, Screen::Diff(diff) if diff.goto_line.is_some()) {
            self.handle_goto_line_key(key);
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.screen = Screen::List;
                return;
            }
            KeyCode::Char('n') => {
                self.open_adjacent_diff(true);
                return;
            }
            KeyCode::Char('p') => {
                self.open_adjacent_diff(false);
                return;
            }
            KeyCode::Char(':') => {
                if let Screen::Diff(diff) = &mut self.screen {
                    diff.goto_line = Some(String::new());
                }
                return;
            }
            KeyCode::Char('/') => {
                if let Screen::Diff(diff) = &mut self.screen {
                    diff.search_input = Some(diff.search_query.clone().unwrap_or_default());
                }
                return;
            }
            KeyCode::Char('w') => {
                if let Screen::Diff(diff) = &mut self.screen {
                    diff.toggle_wrap();
                }
                return;
            }
            KeyCode::Char('r') => {
                self.refresh();
                return;
            }
            _ => {}
        }

        let Screen::Diff(diff) = &mut self.screen else {
            return;
        };
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                diff.vertical = diff.vertical.saturating_add(1);
                diff.clamp_scroll();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                diff.vertical = diff.vertical.saturating_sub(1);
            }
            KeyCode::PageDown => {
                diff.vertical = diff
                    .vertical
                    .saturating_add(diff.viewport_height.saturating_sub(1));
                diff.clamp_scroll();
            }
            KeyCode::PageUp => {
                diff.vertical = diff
                    .vertical
                    .saturating_sub(diff.viewport_height.saturating_sub(1));
            }
            KeyCode::Home | KeyCode::Char('g') => diff.vertical = 0,
            KeyCode::End | KeyCode::Char('G') => diff.vertical = diff.max_vertical(),
            KeyCode::Right | KeyCode::Char('l') if !diff.wrap => {
                diff.horizontal = diff.horizontal.saturating_add(4);
            }
            KeyCode::Left | KeyCode::Char('h') if !diff.wrap => {
                diff.horizontal = diff.horizontal.saturating_sub(4);
            }
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        let Screen::Diff(diff) = &mut self.screen else {
            return;
        };
        match key.code {
            KeyCode::Esc => diff.search_input = None,
            KeyCode::Enter => {
                let query = diff.search_input.take().unwrap_or_default();
                if query.is_empty() {
                    return;
                }
                let lines: Vec<&str> = diff.text.lines().collect();
                let start = (diff.logical_at_scroll() + 1).min(lines.len());
                let found = (start..lines.len())
                    .chain(0..start)
                    .find(|index| lines[*index].contains(&query));
                if let Some(line) = found {
                    diff.scroll_to_logical(line);
                    diff.search_query = Some(query);
                } else {
                    self.set_notice(format!("no matches for /{query}"), true);
                }
            }
            KeyCode::Backspace => {
                if let Some(input) = &mut diff.search_input {
                    input.pop();
                }
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(input) = &mut diff.search_input
                    && input.chars().count() < 200
                {
                    input.push(character);
                }
            }
            _ => {}
        }
    }

    fn handle_goto_line_key(&mut self, key: KeyEvent) {
        let Screen::Diff(diff) = &mut self.screen else {
            return;
        };
        match key.code {
            KeyCode::Esc => diff.goto_line = None,
            KeyCode::Enter => {
                let input = diff.goto_line.take().unwrap_or_default();
                let Some(requested) = input.parse::<usize>().ok().filter(|line| *line > 0) else {
                    return;
                };
                let lines = parse_unified_diff(&diff.text);
                let start = diff.logical_at_scroll();
                let found = find_source_line(&lines, requested, start);
                if let Some(line) = found {
                    diff.scroll_to_logical(line);
                } else {
                    self.set_notice(
                        format!("source line {requested} is not present in this diff"),
                        true,
                    );
                }
            }
            KeyCode::Backspace => {
                if let Some(input) = &mut diff.goto_line {
                    input.pop();
                }
            }
            KeyCode::Char(character) if character.is_ascii_digit() => {
                if let Some(input) = &mut diff.goto_line
                    && input.len() < 6
                {
                    input.push(character);
                }
            }
            _ => {}
        }
    }

    fn handle_help_key(&mut self, key: KeyEvent) {
        if matches!(
            key.code,
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')
        ) {
            self.screen = Screen::List;
        }
    }

    fn handle_commit_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.screen = Screen::List,
            KeyCode::Enter => {
                let message = match &self.screen {
                    Screen::Commit(message) => message.trim().to_owned(),
                    _ => return,
                };
                if message.is_empty() {
                    self.set_notice("commit message cannot be empty".into(), true);
                    return;
                }
                let result = self.repo.commit(&message);
                if result.is_ok() {
                    self.screen = Screen::List;
                }
                self.finish_action(result);
            }
            KeyCode::Backspace => {
                if let Screen::Commit(message) = &mut self.screen {
                    message.pop();
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Screen::Commit(message) = &mut self.screen {
                    message.clear();
                }
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Screen::Commit(message) = &mut self.screen {
                    while message.ends_with(char::is_whitespace) {
                        message.pop();
                    }
                    while message
                        .chars()
                        .last()
                        .is_some_and(|value| !value.is_whitespace())
                    {
                        message.pop();
                    }
                }
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Screen::Commit(message) = &mut self.screen
                    && message.chars().count() < 200
                {
                    message.push(character);
                }
            }
            _ => {}
        }
    }

    fn handle_discard_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') => self.screen = Screen::List,
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('d') => {
                let change = match &self.screen {
                    Screen::ConfirmDiscard(change) => change.clone(),
                    _ => return,
                };
                self.screen = Screen::List;
                let result = self.repo.discard(&change);
                self.finish_action(result);
            }
            _ => {}
        }
    }

    fn open_diff(&mut self) {
        let Some(change) = self.selected_change().cloned() else {
            return;
        };
        match self.diff_for(&change) {
            Ok(text) => {
                self.screen = Screen::Diff(DiffView {
                    path: change.path.clone(),
                    title: change.display_path(),
                    text,
                    vertical: 0,
                    horizontal: 0,
                    viewport_height: 1,
                    goto_line: None,
                    search_input: None,
                    search_query: None,
                    wrap: true,
                    content_width: 80,
                });
            }
            Err(error) => self.set_notice(error.to_string(), true),
        }
    }

    fn open_adjacent_diff(&mut self, forward: bool) {
        if self.changes.is_empty() {
            return;
        }
        let current = match &self.screen {
            Screen::Diff(diff) => self
                .changes
                .iter()
                .position(|change| change.path == diff.path)
                .unwrap_or(self.selected),
            _ => self.selected,
        }
        .min(self.changes.len() - 1);
        let adjacent = if forward {
            (current + 1).min(self.changes.len() - 1)
        } else {
            current.saturating_sub(1)
        };
        if adjacent != current {
            self.selected = adjacent;
            self.open_diff();
        }
    }

    fn refresh_open_diff(&mut self) {
        let Screen::Diff(diff) = &self.screen else {
            return;
        };
        let path = diff.path.clone();
        let current = self
            .changes
            .iter()
            .find(|change| change.path == path)
            .cloned();
        let result = current
            .as_ref()
            .map(|change| self.diff_for(change))
            .unwrap_or_else(|| {
                Ok(if self.is_branch_mode() {
                    "This path no longer differs from the branch base.".into()
                } else {
                    "This path no longer has uncommitted changes.".into()
                })
            });
        match result {
            Ok(text) => {
                if let Screen::Diff(diff) = &mut self.screen {
                    diff.text = text;
                    diff.clamp_scroll();
                }
            }
            Err(error) => self.set_notice(error.to_string(), true),
        }
    }

    fn finish_action(&mut self, result: anyhow::Result<String>) {
        match result {
            Ok(message) => {
                self.set_notice(message, false);
                self.refresh();
            }
            Err(error) => self.set_notice(error.to_string(), true),
        }
    }

    fn set_notice(&mut self, text: String, error: bool) {
        let text = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        self.notice = Some(Notice {
            text,
            error,
            created_at: Instant::now(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn next_and_previous_open_adjacent_diffs() {
        let directory = tempfile::tempdir().unwrap();
        let output = Command::new("git")
            .args(["init", "-q"])
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        fs::write(directory.path().join("a.txt"), "a\n").unwrap();
        fs::write(directory.path().join("b.txt"), "b\n").unwrap();

        let mut app = App::new(Repo::at(directory.path().to_owned()), None, false);
        app.open_diff();
        assert_eq!(open_diff_path(&app), std::path::Path::new("a.txt"));

        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(open_diff_path(&app), std::path::Path::new("b.txt"));

        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
        assert_eq!(open_diff_path(&app), std::path::Path::new("a.txt"));

        app.handle_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let Screen::Diff(diff) = &app.screen else {
            panic!("expected diff screen");
        };
        assert!(diff.vertical > 0);
        assert!(diff.goto_line.is_none());

        app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let Screen::Diff(diff) = &app.screen else {
            panic!("expected diff screen");
        };
        assert_eq!(diff.search_query.as_deref(), Some("a"));
        assert!(diff.search_input.is_none());

        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        let Screen::Diff(diff) = &app.screen else {
            panic!("expected diff screen");
        };
        assert!(!diff.wrap);
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        let Screen::Diff(diff) = &app.screen else {
            panic!("expected diff screen");
        };
        assert_eq!(diff.horizontal, 4);
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        let Screen::Diff(diff) = &app.screen else {
            panic!("expected diff screen");
        };
        assert!(diff.wrap);
        assert_eq!(diff.horizontal, 0);
    }

    #[test]
    fn toggling_shows_branch_changes_and_blocks_staging() {
        let directory = tempfile::tempdir().unwrap();
        for args in [
            ["init", "-q", "--initial-branch=main"].as_slice(),
            &["config", "user.name", "Gitwatch Tests"],
            &["config", "user.email", "gitwatch@example.com"],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(directory.path())
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(directory.path())
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        fs::write(directory.path().join("base.txt"), "base\n").unwrap();
        git(&["add", "base.txt"]);
        git(&["commit", "-qm", "initial"]);
        git(&["checkout", "-qb", "feature"]);
        fs::write(directory.path().join("committed.txt"), "committed\n").unwrap();
        git(&["add", "committed.txt"]);
        git(&["commit", "-qm", "on the branch"]);
        fs::write(directory.path().join("dirty.txt"), "dirty\n").unwrap();

        let mut app = App::new(Repo::at(directory.path().to_owned()), None, false);
        assert_eq!(app.mode, ViewMode::Worktree);
        assert_eq!(
            app.changes.len(),
            1,
            "only the untracked file is uncommitted"
        );

        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(app.is_branch_mode());
        assert_eq!(app.base.as_ref().unwrap().label, "main");
        assert_eq!(app.changes.len(), 2, "the branch commit is included too");

        // Staging cannot apply to a committed range, so it is refused outright.
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        let notice = app.notice.as_ref().unwrap();
        assert!(notice.error);
        assert!(notice.text.contains("cannot stage"), "{}", notice.text);
        assert!(
            app.changes.iter().all(|change| !change.is_staged()),
            "the index was left alone"
        );
        assert!(matches!(app.screen, Screen::List), "no dialog was opened");

        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(app.mode, ViewMode::Worktree);
        assert_eq!(app.changes.len(), 1);
        assert!(app.base.is_none());
    }

    fn open_diff_path(app: &App) -> &std::path::Path {
        match &app.screen {
            Screen::Diff(diff) => &diff.path,
            _ => panic!("expected diff screen"),
        }
    }
}
