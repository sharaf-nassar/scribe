//! What runs in the demo computer's sessions: a shell with a few commands
//! over a made-up home directory, an agent that asks before it edits, and a
//! server printing its log. Each is a script written here; none runs anything.

use std::time::{Duration, Instant};

use scribe_remote_core::session::{AgentState, InputAction};

use super::{
    Typed,
    screen::{Ink, Line, Screen, line},
    typed,
};

pub(crate) enum Program {
    Shell(Shell),
    Agent(Agent),
    Server(Server),
}

impl Program {
    pub(crate) fn shell(cwd: &'static str) -> Self {
        Self::Shell(Shell::new(cwd, WELCOME, None))
    }

    /// A shell that has already shown how to connect a real computer.
    pub(crate) fn guide() -> Self {
        Self::Shell(Shell::new("~", "", Some("cat getting-started.txt")))
    }

    pub(crate) fn agent() -> Self {
        Self::Agent(Agent { phase: Phase::Asking, typed: String::new(), shown: 0 })
    }

    pub(crate) fn server(now: Instant) -> Self {
        Self::Server(Server { running: Some(now), printed: 0 })
    }

    /// Fill a new session's screen with what it shows before anyone types.
    pub(crate) fn open(&self, screen: &mut Screen) {
        match self {
            Self::Shell(shell) => shell.open(screen),
            Self::Agent(_) => Agent::open(screen),
            Self::Server(_) => Server::open(screen),
        }
    }

    pub(crate) fn cwd(&self) -> &'static str {
        match self {
            Self::Shell(shell) => shell.home,
            Self::Agent(_) | Self::Server(_) => "~/scribe-demo",
        }
    }

    /// Print whatever the passing of time has produced by `now`.
    pub(crate) fn tick(&mut self, screen: &mut Screen, now: Instant) {
        match self {
            Self::Shell(_) => {}
            Self::Agent(agent) => agent.tick(screen, now),
            Self::Server(server) => server.tick(screen, now),
        }
    }

    /// The line being typed, when the program is waiting for one.
    pub(crate) fn prompt(&self) -> Option<Line> {
        match self {
            Self::Shell(shell) => Some(shell.prompt()),
            Self::Agent(agent) => agent.prompt(),
            Self::Server(server) => server.prompt(),
        }
    }

    pub(crate) fn agent_state(&self) -> Option<AgentState> {
        match self {
            Self::Agent(agent) => Some(agent.state()),
            Self::Shell(_) | Self::Server(_) => None,
        }
    }

    /// Take input. Returns whether any of it did something.
    pub(crate) fn input(&mut self, screen: &mut Screen, action: InputAction, now: Instant) -> bool {
        let mut used = false;
        for key in typed(action) {
            used |= match self {
                Self::Shell(shell) => shell.key(screen, key),
                Self::Agent(agent) => agent.key(screen, key, now),
                Self::Server(server) => server.key(screen, key, now),
            };
        }
        used
    }
}

// Everything a session prints stays within 46 columns, which is what a
// phone shows of an 80-column session at its usual text size without panning.

const WELCOME: &str = "\
This is Scribe's demo computer. It runs
inside this app: nothing here is real, and
nothing leaves this device.

Take control to type, then try: help";

const GETTING_STARTED: &str = "\
Scribe shows the terminal sessions of your
own computer.

 1. Install Scribe on your Mac or Linux
    computer.
 2. In its settings, open Remote and turn
    on local network access, or Tailscale.
 3. Here, go back to the first screen. Your
    computer is listed under \"On this
    network\", or tap \"Add a computer\".
 4. Compare the six words on both screens,
    then approve this device on the
    computer when it asks.

Then its windows, tabs and sessions are
here to watch or type in.";

const README: &str = "\
# scribe-demo

A made-up project for Scribe's demo
computer. The pane beside this one is an
agent waiting for an answer, and the next
tab runs a dev server.";

const NOTES: &str = "\
- the key row: esc, tab, ctrl, alt, arrows
- ctrl then c clears the line
- ctrl then l clears the screen
- drag to scroll back, pinch to resize
- long-press to select and copy";

const MAIN_RS: &str = "\
fn main() {
    println!(\"hello from the demo computer\");
}";

const CARGO_TOML: &str = "\
[package]
name = \"scribe-demo\"
version = \"0.1.0\"
edition = \"2024\"";

/// The made-up home directory: each directory and what it holds. A name
/// ending in a slash is a directory.
const TREE: &[(&str, &[&str])] = &[
    ("~", &["scribe-demo/", "getting-started.txt", "notes.txt"]),
    ("~/scribe-demo", &["src/", "Cargo.toml", "README.md"]),
    ("~/scribe-demo/src", &["main.rs"]),
];

const FILES: &[(&str, &str)] = &[
    ("~/getting-started.txt", GETTING_STARTED),
    ("~/notes.txt", NOTES),
    ("~/scribe-demo/Cargo.toml", CARGO_TOML),
    ("~/scribe-demo/README.md", README),
    ("~/scribe-demo/src/main.rs", MAIN_RS),
];

const COMMANDS: &[(&str, &str)] = &[
    ("help", "list these commands"),
    ("ls", "list a directory"),
    ("cd", "change directory"),
    ("pwd", "print the current directory"),
    ("cat", "print a file"),
    ("echo", "print its arguments"),
    ("colors", "show the sixteen colours"),
    ("history", "list what was typed"),
    ("whoami", "print the user"),
    ("clear", "clear the screen"),
];

fn entries(directory: &str) -> Option<&'static [&'static str]> {
    TREE.iter().find(|(path, _)| *path == directory).map(|(_, entries)| *entries)
}

pub(crate) struct Shell {
    home: &'static str,
    cwd: String,
    input: String,
    history: Vec<String>,
    /// How far back the arrow keys have gone; zero is the line being typed.
    recalled: usize,
    banner: &'static str,
    first: Option<&'static str>,
}

impl Shell {
    fn new(cwd: &'static str, banner: &'static str, first: Option<&'static str>) -> Self {
        Self {
            home: cwd,
            cwd: cwd.to_owned(),
            input: String::new(),
            history: Vec::new(),
            recalled: 0,
            banner,
            first,
        }
    }

    fn open(&self, screen: &mut Screen) {
        if !self.banner.is_empty() {
            screen.say(Ink::QUIET, self.banner);
            screen.push(Line::new());
        }
        if let Some(command) = self.first {
            let mut prompt = self.prompt();
            prompt.push((Ink::PLAIN, command.to_owned()));
            screen.push(prompt);
            Self::new(self.home, "", None).run(screen, command);
        }
    }

    fn prompt(&self) -> Line {
        vec![
            (Ink::GREEN.bold(), "demo@scribe".to_owned()),
            (Ink::PLAIN, " ".to_owned()),
            (Ink::BLUE.bold(), self.cwd.clone()),
            (Ink::PLAIN, format!(" % {}", self.input)),
        ]
    }

    fn key(&mut self, screen: &mut Screen, key: Typed) -> bool {
        match key {
            Typed::Text(text) => self.input.push_str(&text),
            Typed::Backspace => {
                self.input.pop();
            }
            Typed::Enter => self.enter(screen),
            Typed::Tab => self.complete(),
            Typed::Up => self.recall(self.recalled + 1),
            Typed::Down => self.recall(self.recalled.saturating_sub(1)),
            Typed::Control('c') => {
                let mut cancelled = self.prompt();
                cancelled.push((Ink::PLAIN, "^C".to_owned()));
                screen.push(cancelled);
                self.input.clear();
            }
            Typed::Control('u') => self.input.clear(),
            Typed::Control('w') => {
                let kept = self.input.trim_end().rfind(' ').map_or(0, |space| space + 1);
                self.input.truncate(kept);
            }
            Typed::Control('l') => screen.clear(),
            Typed::Control(_) | Typed::Other => return false,
        }
        true
    }

    fn enter(&mut self, screen: &mut Screen) {
        screen.push(self.prompt());
        let entered = std::mem::take(&mut self.input);
        self.recalled = 0;
        let command = entered.trim();
        if command.is_empty() {
            return;
        }
        self.history.push(command.to_owned());
        self.run(screen, command);
    }

    /// Show the line typed `back` commands ago; zero empties the line.
    fn recall(&mut self, back: usize) {
        let back = back.min(self.history.len());
        self.recalled = back;
        self.input = match self.history.len().checked_sub(back) {
            Some(index) if back > 0 => self.history.get(index).cloned().unwrap_or_default(),
            _ => String::new(),
        };
    }

    /// Finish the word being typed when only one thing it could be remains.
    fn complete(&mut self) {
        let start = self.input.rfind(' ').map_or(0, |space| space + 1);
        let word = self.input.get(start..).unwrap_or_default();
        let here = entries(&self.cwd).unwrap_or_default();
        let mut matches: Vec<&str> = if start == 0 {
            COMMANDS.iter().map(|(name, _)| *name).filter(|name| name.starts_with(word)).collect()
        } else {
            here.iter().copied().filter(|name| name.starts_with(word)).collect()
        };
        if let (Some(only), None) = (matches.pop(), matches.pop()) {
            self.input.truncate(start);
            self.input.push_str(only);
            if !only.ends_with('/') {
                self.input.push(' ');
            }
        }
    }

    fn run(&mut self, screen: &mut Screen, command: &str) {
        let (name, argument) = command.split_once(' ').unwrap_or((command, ""));
        let argument = argument.trim();
        match name {
            "help" => {
                for (name, about) in COMMANDS {
                    screen.push(vec![
                        (Ink::PLAIN, format!("  {name:<9}")),
                        (Ink::QUIET, (*about).to_owned()),
                    ]);
                }
            }
            "ls" => self.list(screen, argument),
            "cd" => self.change(screen, argument),
            "cat" => self.print(screen, argument),
            "pwd" => screen.say(Ink::PLAIN, &self.cwd.replacen('~', "/home/demo", 1)),
            "echo" => screen.say(Ink::PLAIN, argument),
            "whoami" => screen.say(Ink::PLAIN, "demo"),
            "clear" => screen.clear(),
            "colors" => colors(screen),
            "history" => {
                for (number, entry) in (1..).zip(&self.history) {
                    screen.say(Ink::PLAIN, &format!("{number:>5}  {entry}"));
                }
            }
            "exit" | "logout" => {
                screen.say(Ink::QUIET, "This shell stays open: it is part of the demo.");
            }
            _ => {
                screen.say(Ink::PLAIN, &format!("zsh: command not found: {name}"));
                screen.say(Ink::QUIET, "This demo shell knows a few commands: help");
            }
        }
    }

    /// The directory `argument` names from here, when there is one.
    fn resolve(&self, argument: &str) -> Option<String> {
        let name = argument.trim_end_matches('/');
        let path = match name {
            "" | "~" => "~".to_owned(),
            "." => self.cwd.clone(),
            ".." => self.cwd.rsplit_once('/').map_or("~", |(parent, _)| parent).to_owned(),
            _ if name.starts_with("~/") => name.to_owned(),
            _ => format!("{}/{name}", self.cwd),
        };
        entries(&path).map(|_| path)
    }

    fn change(&mut self, screen: &mut Screen, argument: &str) {
        match self.resolve(argument) {
            Some(path) => self.cwd = path,
            None => screen.say(Ink::PLAIN, &format!("cd: no such directory: {argument}")),
        }
    }

    fn list(&self, screen: &mut Screen, argument: &str) {
        let target = if argument.is_empty() { "." } else { argument };
        let Some(listed) = self.resolve(target).and_then(|path| entries(&path)) else {
            screen.say(Ink::PLAIN, &format!("ls: no such directory: {argument}"));
            return;
        };
        let mut row = Line::new();
        for entry in listed {
            let ink = if entry.ends_with('/') { Ink::BLUE.bold() } else { Ink::PLAIN };
            row.push((ink, (*entry).to_owned()));
            row.push((Ink::PLAIN, "  ".to_owned()));
        }
        screen.push(row);
    }

    fn print(&self, screen: &mut Screen, argument: &str) {
        if argument.is_empty() {
            screen.say(Ink::PLAIN, "cat: name a file, such as README.md");
            return;
        }
        let path = if argument.starts_with("~/") {
            argument.to_owned()
        } else {
            format!("{}/{argument}", self.cwd)
        };
        match FILES.iter().find(|(file, _)| *file == path) {
            Some((_, content)) => screen.say(Ink::PLAIN, content),
            None if self.resolve(argument).is_some() => {
                screen.say(Ink::PLAIN, &format!("cat: {argument}: is a directory"));
            }
            None => screen.say(Ink::PLAIN, &format!("cat: {argument}: no such file")),
        }
    }
}

/// The sixteen colours by name, each in itself, four to a line.
fn colors(screen: &mut Screen) {
    const NAMES: [&str; 8] =
        ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];
    for (first, label) in [(0u8, "normal"), (4, ""), (8, "bright"), (12, "")] {
        let mut row = vec![(Ink::QUIET, format!("{label:<8}"))];
        let names = NAMES.iter().skip(usize::from(first % 8)).take(4);
        for (index, name) in (first..).zip(names) {
            row.push((Ink::ansi(index), format!("{name} ")));
        }
        screen.push(row);
    }
}

/// How long the agent takes over each step of its work.
const STEP: Duration = Duration::from_millis(900);

const WORK: &[(Ink, &str)] = &[
    (Ink::PLAIN, "● Editing src/retry.rs  (+14 -6)"),
    (Ink::PLAIN, "● Editing tests/retry.rs  (+9 -11)"),
    (Ink::PLAIN, "● Running cargo test retry"),
    (Ink::QUIET, "    test retry::backs_off ... ok"),
    (Ink::QUIET, "    test retry::gives_up_after_three ... ok"),
    (Ink::QUIET, "    test result: ok. 2 passed; 0 failed"),
    (Ink::GREEN, "✓ Done. The test no longer waits on a clock."),
];

enum Phase {
    /// Waiting for a yes or no before it edits anything.
    Asking,
    Working {
        since: Instant,
    },
    /// Finished or told no: waiting to be given something to do.
    Idle,
}

pub(crate) struct Agent {
    phase: Phase,
    typed: String,
    /// Steps of [`WORK`] printed so far.
    shown: usize,
}

impl Agent {
    fn open(screen: &mut Screen) {
        screen.say(Ink::BOLD, "Agent (demo)");
        screen.push(Line::new());
        Self::ask(screen, "Fix the flaky retry test");
    }

    /// The one task this agent knows, up to where it asks permission.
    fn ask(screen: &mut Screen, task: &str) {
        screen.push(vec![(Ink::QUIET, "> ".to_owned()), (Ink::PLAIN, task.to_owned())]);
        screen.push(Line::new());
        screen.say(Ink::PLAIN, "● Reading tests/retry.rs and src/retry.rs");
        screen.say(Ink::PLAIN, "● The test sleeps for real and expects");
        screen.say(Ink::PLAIN, "  three attempts. A slow machine fits two,");
        screen.say(Ink::PLAIN, "  so it fails now and then.");
        screen.say(Ink::PLAIN, "● I can pass the clock in, so the test");
        screen.say(Ink::PLAIN, "  controls time.");
        screen.push(Line::new());
        screen.say(Ink::YELLOW, "  Allow editing 2 files in this project?");
        screen.say(Ink::PLAIN, "  1 Yes    2 No");
    }

    fn state(&self) -> AgentState {
        match self.phase {
            Phase::Asking => AgentState::PermissionPrompt,
            Phase::Working { .. } => AgentState::Processing,
            Phase::Idle => AgentState::IdlePrompt,
        }
    }

    fn prompt(&self) -> Option<Line> {
        let ask = match self.phase {
            Phase::Asking => "  Answer: ",
            Phase::Idle => "> ",
            Phase::Working { .. } => return None,
        };
        Some(vec![(Ink::QUIET, ask.to_owned()), (Ink::PLAIN, self.typed.clone())])
    }

    fn tick(&mut self, screen: &mut Screen, now: Instant) {
        let Phase::Working { since } = self.phase else { return };
        let steps = now.saturating_duration_since(since).as_millis() / STEP.as_millis();
        let due = usize::try_from(steps).unwrap_or(usize::MAX).min(WORK.len());
        for (ink, text) in WORK.iter().take(due).skip(self.shown) {
            screen.say(*ink, text);
        }
        self.shown = self.shown.max(due);
        if self.shown == WORK.len() {
            screen.push(Line::new());
            self.phase = Phase::Idle;
        }
    }

    fn key(&mut self, screen: &mut Screen, key: Typed, now: Instant) -> bool {
        let asking = match self.phase {
            // Nothing can be typed at an agent that is busy.
            Phase::Working { .. } => return false,
            Phase::Asking => true,
            Phase::Idle => false,
        };
        match key {
            Typed::Text(text) => self.typed.push_str(&text),
            Typed::Backspace => {
                self.typed.pop();
            }
            Typed::Control('c' | 'u') => self.typed.clear(),
            Typed::Enter if asking => self.answer(screen, now),
            Typed::Enter => self.begin(screen),
            _ => return false,
        }
        true
    }

    fn answer(&mut self, screen: &mut Screen, now: Instant) {
        let answer = std::mem::take(&mut self.typed).trim().to_ascii_lowercase();
        match answer.as_str() {
            "1" | "y" | "yes" => {
                screen.say(Ink::QUIET, "  Answer: yes");
                screen.push(Line::new());
                self.shown = 0;
                self.phase = Phase::Working { since: now };
            }
            "2" | "n" | "no" => {
                screen.say(Ink::QUIET, "  Answer: no");
                screen.push(Line::new());
                screen.say(Ink::PLAIN, "● Understood. Both files are as they were.");
                screen.push(Line::new());
                self.phase = Phase::Idle;
            }
            _ => screen.say(Ink::QUIET, "  Type 1 for yes or 2 for no, then return."),
        }
    }

    fn begin(&mut self, screen: &mut Screen) {
        let task = std::mem::take(&mut self.typed);
        if task.trim().is_empty() {
            return;
        }
        screen.push(vec![(Ink::QUIET, "> ".to_owned()), (Ink::PLAIN, task.trim().to_owned())]);
        screen.push(Line::new());
        screen.say(Ink::QUIET, "● This is the demo: I only know one task.");
        screen.say(Ink::QUIET, "  Here it is again.");
        screen.push(Line::new());
        Self::ask(screen, "Fix the flaky retry test");
        self.phase = Phase::Asking;
    }
}

/// How often the server prints a request.
const BEAT: Duration = Duration::from_millis(1500);

/// The most lines printed at once after nobody has looked for a while.
const CATCH_UP: u64 = 40;

const ROUTES: &[&str] =
    &["/", "/api/sessions", "/assets/app.css", "/api/health", "/api/windows", "/favicon.ico"];

pub(crate) struct Server {
    /// When the server was started, or `None` once it has been stopped.
    running: Option<Instant>,
    /// Requests printed since then.
    printed: u64,
}

impl Server {
    fn open(screen: &mut Screen) {
        screen.push(vec![
            (Ink::GREEN.bold(), "demo@scribe".to_owned()),
            (Ink::PLAIN, " ".to_owned()),
            (Ink::BLUE.bold(), "~/scribe-demo".to_owned()),
            (Ink::PLAIN, " % scribe-demo serve".to_owned()),
        ]);
        Self::started(screen);
    }

    fn started(screen: &mut Screen) {
        screen.say(Ink::CYAN, "listening on http://localhost:8080");
    }

    fn prompt(&self) -> Option<Line> {
        self.running
            .is_none()
            .then(|| line(Ink::QUIET, "Stopped. Press return to start it again. "))
    }

    fn tick(&mut self, screen: &mut Screen, now: Instant) {
        let Some(since) = self.running else { return };
        let beats = now.saturating_duration_since(since).as_millis() / BEAT.as_millis();
        let due = u64::try_from(beats).unwrap_or(u64::MAX);
        self.printed = self.printed.max(due.saturating_sub(CATCH_UP));
        while self.printed < due {
            self.printed += 1;
            screen.push(request(self.printed));
        }
    }

    fn key(&mut self, screen: &mut Screen, key: Typed, now: Instant) -> bool {
        match (key, self.running) {
            (Typed::Control('c'), Some(_)) => {
                screen.say(Ink::PLAIN, "^C");
                self.running = None;
            }
            (Typed::Enter, None) => {
                Self::started(screen);
                self.running = Some(now);
                self.printed = 0;
            }
            _ => return false,
        }
        true
    }
}

/// The log line for the `number`th request: the same every time, with the
/// odd missing page and failure among the successes.
fn request(number: u64) -> Line {
    let seconds = number * 3 / 2;
    let route = usize::try_from(number).ok().and_then(|index| ROUTES.get(index % ROUTES.len()));
    let (status, ink) = match number % 23 {
        0 => (500, Ink::RED),
        7 | 15 => (404, Ink::YELLOW),
        _ => (200, Ink::GREEN),
    };
    vec![
        (Ink::QUIET, format!("[+{:02}:{:02}] ", seconds / 60, seconds % 60)),
        (Ink::MAGENTA, "GET ".to_owned()),
        (Ink::PLAIN, format!("{} ", route.copied().unwrap_or("/"))),
        (ink, status.to_string()),
        (Ink::QUIET, format!(" {}ms", 2 + number % 9)),
    ]
}
