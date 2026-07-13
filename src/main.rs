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
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => {}
        [argument] if argument == "--help" || argument == "-h" => {
            print_help();
            return Ok(());
        }
        [argument] if argument == "--version" || argument == "-V" => {
            println!("gitwatch {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        [argument] => bail!("unknown argument {argument:?}; try --help"),
        _ => bail!("gitwatch does not accept a repository path; run it from inside a repository"),
    }

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("an interactive terminal is required");
    }

    let repo = Repo::discover()?;
    let mut terminal = TerminalSession::start()?;
    let mut app = App::new(repo);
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
        "gitwatch {}\n\nA minimalist terminal UI for watching Git changes.\n\nUSAGE:\n    gitwatch\n\nRun gitwatch from anywhere inside the repository you want to watch.\nUse ? inside the application to see all keybindings.",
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
