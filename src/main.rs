mod app;
mod diff;
mod git;
mod ui;

use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use app::App;
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use git::Repo;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

fn main() {
    if let Err(error) = run() {
        eprintln!("gitwatch: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut base = None;
    let mut branch_mode = false;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            "--version" | "-V" => {
                println!("gitwatch {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--all" | "-a" => branch_mode = true,
            "--base" => {
                base = Some(
                    arguments
                        .next()
                        .context("--base needs a ref, for example --base origin/main")?,
                );
                branch_mode = true;
            }
            value if value.starts_with("--base=") => {
                base = Some(value["--base=".len()..].to_owned());
                branch_mode = true;
            }
            value if value.starts_with('-') => bail!("unknown argument {value:?}; try --help"),
            _ => {
                bail!("gitwatch does not accept a repository path; run it from inside a repository")
            }
        }
    }

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("an interactive terminal is required");
    }

    let repo = Repo::discover()?;
    // Fail before taking over the screen, so a bad --base is readable.
    if branch_mode {
        repo.resolve_base(base.as_deref())?;
    }
    let mut terminal = TerminalSession::start()?;
    let mut app = App::new(repo, base, branch_mode);
    let mut next_refresh = Instant::now() + REFRESH_INTERVAL;

    while !app.should_quit {
        terminal
            .terminal
            .draw(|frame| ui::draw(frame, &mut app))
            .context("could not draw the terminal UI")?;

        let now = Instant::now();
        let timeout = next_refresh
            .saturating_duration_since(now)
            .min(Duration::from_millis(250));
        if event::poll(timeout).context("could not poll terminal input")? {
            match event::read().context("could not read terminal input")? {
                Event::Key(key) => app.handle_key(key),
                Event::Resize(_, _) => {}
                _ => {}
            }
        }

        if Instant::now() >= next_refresh {
            app.refresh();
            next_refresh = Instant::now() + REFRESH_INTERVAL;
        }
        app.expire_notice();
    }
    Ok(())
}

fn print_help() {
    println!(
        "gitwatch {}\n\nA minimalist terminal UI for watching Git changes.\n\nUSAGE:\n    gitwatch [--all] [--base <ref>]\n\nOPTIONS:\n    -a, --all       start showing every change on this branch since it\n                    forked, rather than just the working tree\n        --base <ref>\n                    compare against <ref> instead of the detected base\n                    branch; implies --all\n\nWithout --base, gitwatch tries origin/HEAD, then origin/main, origin/master,\nupstream/main, upstream/master, main, master, and develop.\n\nRun gitwatch from anywhere inside the repository you want to watch.\nPress a inside the application to toggle the two views, and ? to see all\nkeybindings.",
        env!("CARGO_PKG_VERSION")
    );
}

struct TerminalSession {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

impl TerminalSession {
    fn start() -> Result<Self> {
        enable_raw_mode().context("could not enable terminal raw mode")?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(error).context("could not enter the alternate screen");
        }
        let backend = CrosstermBackend::new(stdout);
        match Terminal::new(backend) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(error) => {
                let _ = disable_raw_mode();
                let _ = execute!(io::stdout(), LeaveAlternateScreen);
                Err(error).context("could not initialize the terminal")
            }
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}
