use std::time::Duration;

use scribe_remote_core::{
    frame::Frame,
    keyboard::{KeyInput, KeyLocation, KeyState, KeyToken, Modifiers, NamedKey},
    session::{AgentState, InputAction, Refusal, Request, Response},
};

use super::{programs::Program, screen::Screen, *};

fn fresh() -> Shared {
    Arc::new(Mutex::new(Host::new()))
}

/// A frame as the rows of text a person would read.
fn text(frame: &Frame) -> String {
    let rows: Vec<String> = frame
        .lines
        .iter()
        .map(|row| {
            let line: String =
                row.iter().map(|run| run.cell.text.repeat(usize::from(run.count))).collect();
            line.trim_end().to_owned()
        })
        .collect();
    rows.join("\n")
}

fn line(text: &str) -> InputAction {
    InputAction::Text { text: text.into(), submit: true }
}

fn key(token: KeyToken, modifiers: u8) -> InputAction {
    InputAction::Key {
        key: KeyInput {
            token,
            base: None,
            text: None,
            modifiers: Modifiers::from_bits(modifiers).unwrap(),
            location: KeyLocation::Standard,
            state: KeyState::Pressed,
        },
    }
}

const SHELL: &str = "5c1be000-0000-4000-8000-000000000001";

/// The client refuses a layout or a frame that is not valid, so getting
/// each back at all is the check that the demo's are.
#[tokio::test]
async fn the_demo_has_something_for_every_screen() {
    let mut phone = connect_to(fresh()).await.unwrap();
    assert!(phone.layout_available());
    let sessions = phone.sessions().await.unwrap();
    assert_eq!(sessions.len(), 4);
    // One session waits on a person, which the app lists first.
    let waiting = AgentState::PermissionPrompt.name();
    assert_eq!(sessions.iter().filter(|s| s.ai_state.as_deref() == Some(waiting)).count(), 1);
    let windows = phone.layout().await.unwrap();
    let placed = windows.first().unwrap().place();
    assert_eq!(placed.workspaces.len(), 2);
    // The first workspace has a tab of two panes and a tab of one.
    let tabs: Vec<usize> = placed.workspaces[0].tabs.iter().map(Vec::len).collect();
    assert_eq!(tabs, [2, 1]);
    let ids: Vec<String> = sessions.iter().map(|session| session.session_id.clone()).collect();
    let previews = phone.previews(ids).await.unwrap();
    assert_eq!(previews.len(), 4);
    assert!(previews.iter().all(|preview| !text(&preview.frame).is_empty()));
}

/// The client refuses a project or a board past its bounds, so these too
/// are valid for having arrived. Neither needs a session open.
#[tokio::test]
async fn a_workspace_in_the_project_shows_its_ci_run_and_its_board() {
    use scribe_remote_core::project::{Project, RunState};
    let mut phone = connect_to(fresh()).await.unwrap();
    assert!(phone.project_available());
    let said = phone.project("project".into(), None).await.unwrap();
    let shown = said.project.expect("a project");
    let [head] = shown.ci.as_slice() else { panic!("one push, got {shown:?}") };
    assert_eq!((head.branch.as_str(), head.state), ("main", RunState::Running));
    assert_eq!(head.workflows.len(), 3);
    // Its times are read against the clock the computer says it has.
    let started = head.workflows[1].started_at_epoch_secs.expect("the tests' start");
    assert!(started < said.now_epoch_secs);
    let board = shown.board.expect("a board");
    let answer = phone.board("project".into(), None).await.unwrap();
    let lanes = answer.lanes.expect("lanes");
    assert_eq!(answer.revision, board.revision);
    let counted: Vec<u32> = lanes.all().iter().map(|lane| lane.total).collect();
    let totals = board.totals;
    assert_eq!(
        counted,
        [totals.backlog, totals.ready, totals.in_progress, totals.blocked, totals.done]
    );
    // Every lane has something to show, and a blocker is an issue on the board.
    assert!(lanes.all().iter().all(|lane| !lane.issues.is_empty()));
    let ids: Vec<&str> =
        lanes.all().iter().flat_map(|lane| &lane.issues).map(|issue| issue.id.as_str()).collect();
    let blocked = &lanes.blocked.issues[0];
    assert!(blocked.blocker_ids.iter().all(|id| ids.contains(&id.as_str())));
    // Asked again by a phone that holds both, it sends neither.
    let again = phone.project("project".into(), Some(said.revision)).await.unwrap();
    assert_eq!((again.revision, again.project), (said.revision, None));
    assert!(phone.board("project".into(), Some(answer.revision)).await.unwrap().lanes.is_none());
    // The notes workspace is outside the project and shows neither.
    let notes = phone.project("notes".into(), None).await.unwrap();
    assert_eq!(notes.project, Some(Project::default()));
    let bare = phone.board("notes".into(), None).await.unwrap();
    assert_eq!((bare.revision, bare.lanes), (0, None));
}

/// The run moves on its own, so the bar has something to report: tests
/// pass, then the package builds, then the push has passed.
#[test]
fn the_demo_run_finishes_a_few_minutes_after_the_computer_starts() {
    use scribe_remote_core::project::RunState::{Passed, Queued, Running};
    let states = |seconds| {
        let head = project::ci(Duration::from_secs(seconds), 1_000);
        (head.state, head.workflows.iter().map(|run| run.state).collect::<Vec<_>>())
    };
    assert_eq!(states(0), (Running, vec![Passed, Running, Queued]));
    assert_eq!(states(100), (Running, vec![Passed, Passed, Running]));
    assert_eq!(states(600), (Passed, vec![Passed, Passed, Passed]));
    // A run that has finished says when, and one that has not does not.
    let midway = project::ci(Duration::from_secs(100), 1_000);
    assert_eq!(midway.workflows[1].updated_at_epoch_secs, Some(1_090));
    assert_eq!(midway.workflows[2].started_at_epoch_secs, Some(1_090));
    assert_eq!(midway.workflows[2].updated_at_epoch_secs, None);
}

#[tokio::test]
async fn a_phone_takes_control_types_fits_the_session_and_gives_it_back() {
    let mut phone = connect_to(fresh()).await.unwrap();
    phone.attach(SHELL.into()).await.unwrap();
    let watched = phone.frame(0, true).await.unwrap();
    assert_eq!((watched.columns, watched.rows), DESKTOP);
    assert!(text(&watched).contains("demo computer"));
    assert!(phone.control().can_claim && !phone.control().can_type());
    assert!(phone.claim().await.unwrap().yours());
    phone.input(line("echo it works"), &mut false).await.unwrap();
    let typed = phone.frame(0, true).await.unwrap();
    assert!(text(&typed).contains("% echo it works\nit works\n"));
    assert!(typed.cursor.visible);
    // Fitting the session to a phone reflows it, and the layout says so.
    phone.resize(30, 12).await.unwrap();
    let fitted = phone.frame(0, true).await.unwrap();
    assert_eq!((fitted.columns, fitted.rows), (30, 12));
    assert!(fitted.available_history > 0);
    let back = phone.frame(fitted.available_history, true).await.unwrap();
    assert!(!back.cursor.visible && back.history_offset == fitted.available_history);
    // Releasing control hands the computer's own size back.
    assert!(!phone.release().await.unwrap().yours());
    let released = phone.frame(0, true).await.unwrap();
    assert_eq!((released.columns, released.rows), DESKTOP);
}

#[tokio::test]
async fn a_phone_that_leaves_gives_back_what_it_held_and_finds_its_work_on_return() {
    let computer = fresh();
    let mut phone = connect_to(Arc::clone(&computer)).await.unwrap();
    phone.attach(SHELL.into()).await.unwrap();
    // A frame is what tells a phone that control is there to take.
    phone.frame(0, true).await.unwrap();
    phone.claim().await.unwrap();
    phone.resize(30, 12).await.unwrap();
    phone.input(line("echo still here"), &mut false).await.unwrap();
    drop(phone);
    // The computer notices the closed pipe on its own task.
    while locked(&computer).sessions[0].holder.is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut again = connect_to(computer).await.unwrap();
    again.attach(SHELL.into()).await.unwrap();
    let frame = again.frame(0, true).await.unwrap();
    assert_eq!((frame.columns, frame.rows), DESKTOP);
    assert!(again.control().can_claim);
    assert!(text(&frame).contains("still here"));
}

#[test]
fn input_under_a_control_the_phone_does_not_hold_is_refused() {
    let mut host = Host::new();
    let now = Instant::now();
    let mut attached = None;
    let attach = Request::Attach { request_id: 1, session_id: SHELL.into() };
    let Response::Attached { attachment_id, .. } = host.answer(1, &mut attached, attach, now)
    else {
        panic!("attached");
    };
    let input = |epoch| Request::Input {
        request_id: 2,
        attachment_id: attachment_id.clone(),
        epoch,
        sequence: 1,
        action: line("echo no"),
    };
    let refused = |response: Response| {
        matches!(response, Response::Refused { reason: Refusal::ControlLost, .. })
    };
    assert!(refused(host.answer(1, &mut attached, input(1), now)));
    let claim = Request::Claim { request_id: 3, attachment_id: attachment_id.clone() };
    host.answer(1, &mut attached, claim, now);
    // The epoch granted, and no other, types.
    assert!(refused(host.answer(1, &mut attached, input(7), now)));
    assert!(matches!(host.answer(1, &mut attached, input(1), now), Response::Input { .. }));
    // An attachment that was never made names no session.
    let stale = Request::Read {
        request_id: 4,
        attachment_id: "x".into(),
        history_offset: 0,
        images: false,
    };
    assert!(matches!(
        host.answer(1, &mut attached, stale, now),
        Response::Refused { reason: Refusal::StaleAttachment, .. }
    ));
}

/// Type into a program and return what its screen then says.
fn after(program: &mut Program, screen: &mut Screen, actions: Vec<InputAction>) -> String {
    let now = Instant::now();
    for action in actions {
        program.input(screen, action, now);
    }
    let typing: Option<String> =
        program.prompt().map(|line| line.iter().map(|(_, text)| text.as_str()).collect());
    format!("{}\n{}", screen.text(), typing.unwrap_or_default())
}

#[test]
fn the_shell_walks_its_made_up_home_directory() {
    let mut shell = Program::shell("~/scribe-demo");
    let mut screen = Screen::default();
    let said = after(
        &mut shell,
        &mut screen,
        vec![line("ls"), line("cat README.md"), line("cd src"), line("pwd"), line("cd nowhere")],
    );
    assert!(said.contains("src/  Cargo.toml  README.md"));
    assert!(said.contains("# scribe-demo"));
    assert!(said.contains("/home/demo/scribe-demo/src"));
    assert!(said.contains("cd: no such directory: nowhere"));
    assert!(said.ends_with("~/scribe-demo/src % "));
    let said = after(&mut shell, &mut screen, vec![line("cd .."), line("cd .."), line("cd ..")]);
    assert!(said.ends_with("demo@scribe ~ % "), "the home directory has no parent: {said}");
    // Anything else is answered as a shell would, with where to look.
    let said = after(&mut shell, &mut screen, vec![line("sudo rm -rf /")]);
    assert!(said.contains("zsh: command not found: sudo") && said.contains("commands: help"));
}

#[test]
fn the_shell_edits_recalls_and_completes_a_line() {
    let mut shell = Program::shell("~");
    let mut screen = Screen::default();
    let named = |key| self::key(KeyToken::Named(key), 0);
    let control = |letter| self::key(KeyToken::Char(letter), Modifiers::CONTROL);
    let said = after(&mut shell, &mut screen, vec![line("echo one"), named(NamedKey::ArrowUp)]);
    assert!(said.ends_with("% echo one"));
    let said = after(&mut shell, &mut screen, vec![named(NamedKey::ArrowDown)]);
    assert!(said.ends_with("% "));
    // One command begins with "hi", and one entry here with "get".
    let tab = || named(NamedKey::Tab);
    let typing = |text: &str| InputAction::Text { text: text.into(), submit: false };
    let said = after(&mut shell, &mut screen, vec![typing("hi"), tab()]);
    assert!(said.ends_with("% history "));
    let said = after(&mut shell, &mut screen, vec![control('u'), typing("cat get"), tab()]);
    assert!(said.ends_with("% cat getting-started.txt "));
    let said = after(&mut shell, &mut screen, vec![control('w'), named(NamedKey::Backspace)]);
    assert!(said.ends_with("% cat"));
    let said = after(&mut shell, &mut screen, vec![control('c')]);
    assert!(said.contains("% cat^C") && said.ends_with("% "));
    // A paste of two lines runs the first and leaves the second typed.
    let paste = InputAction::Paste { text: "echo a\necho b".into() };
    let said = after(&mut shell, &mut screen, vec![paste]);
    assert!(said.contains("% echo a\na\n") && said.ends_with("% echo b"));
}

#[test]
fn the_agent_asks_works_when_allowed_and_then_waits() {
    let mut agent = Program::agent();
    let mut screen = Screen::default();
    agent.open(&mut screen);
    let start = Instant::now();
    assert_eq!(agent.agent_state(), Some(AgentState::PermissionPrompt));
    assert!(screen.text().contains("Allow editing"));
    // An answer that is neither is asked again.
    assert!(agent.input(&mut screen, line("maybe"), start));
    assert_eq!(agent.agent_state(), Some(AgentState::PermissionPrompt));
    agent.input(&mut screen, line("1"), start);
    assert_eq!(agent.agent_state(), Some(AgentState::Processing));
    assert!(agent.prompt().is_none(), "a busy agent takes no typing");
    assert!(!agent.input(&mut screen, line("stop"), start));
    agent.tick(&mut screen, start + Duration::from_secs(2));
    assert!(screen.text().contains("Editing tests/retry.rs"));
    assert!(!screen.text().contains("Done."));
    agent.tick(&mut screen, start + Duration::from_secs(60));
    assert!(screen.text().contains("Done."));
    assert_eq!(agent.agent_state(), Some(AgentState::IdlePrompt));
    // Given anything else to do, it says what it is and asks again.
    agent.input(&mut screen, line("write me a poem"), start);
    assert!(screen.text().contains("> write me a poem"));
    assert_eq!(agent.agent_state(), Some(AgentState::PermissionPrompt));
    agent.input(&mut screen, line("no"), start);
    assert_eq!(agent.agent_state(), Some(AgentState::IdlePrompt));
}

#[test]
fn the_server_logs_by_the_clock_until_it_is_stopped() {
    let start = Instant::now();
    let mut server = Program::server(start);
    let mut screen = Screen::default();
    server.open(&mut screen);
    let lines = |screen: &Screen| screen.text().lines().filter(|line| line.contains("GET")).count();
    server.tick(&mut screen, start + Duration::from_secs(6));
    assert_eq!(lines(&screen), 4);
    // Nobody looking for an hour does not print an hour of requests at once.
    server.tick(&mut screen, start + Duration::from_secs(3600));
    assert!(lines(&screen) <= 44);
    let later = start + Duration::from_secs(3601);
    let control_c = key(KeyToken::Char('c'), Modifiers::CONTROL);
    assert!(server.input(&mut screen, control_c, later));
    let stopped = lines(&screen);
    server.tick(&mut screen, later + Duration::from_secs(30));
    assert_eq!(lines(&screen), stopped);
    assert!(server.prompt().is_some());
    assert!(server.input(&mut screen, key(KeyToken::Named(NamedKey::Enter), 0), later));
    server.tick(&mut screen, later + Duration::from_secs(3));
    assert_eq!(lines(&screen), stopped + 2);
}

/// A phone shows about 46 columns of an 80-column session before it has to
/// be panned, so nothing the demo says of its own accord is wider.
#[test]
fn nothing_the_demo_prints_needs_panning_to_read() {
    let now = Instant::now();
    let mut screens = Vec::new();
    for mut program in [Program::shell("~/scribe-demo"), Program::guide()] {
        let mut screen = Screen::default();
        program.open(&mut screen);
        for typed in ["help", "colors", "cat README.md", "cat src/main.rs", "cat Cargo.toml"] {
            program.input(&mut screen, line(typed), now);
        }
        for typed in ["cd", "cat notes.txt", "exit", "nonsense", "cat nothing"] {
            program.input(&mut screen, line(typed), now);
        }
        screens.push(screen);
    }
    let mut agent = Program::agent();
    let mut screen = Screen::default();
    agent.open(&mut screen);
    for typed in ["maybe", "2", "something else", "1"] {
        agent.input(&mut screen, line(typed), now);
    }
    agent.tick(&mut screen, now + Duration::from_secs(60));
    screens.push(screen);
    let mut server = Program::server(now);
    let mut screen = Screen::default();
    server.open(&mut screen);
    server.tick(&mut screen, now + Duration::from_secs(600));
    server.input(&mut screen, key(KeyToken::Char('c'), Modifiers::CONTROL), now);
    screens.push(screen);
    for screen in screens {
        let wide: Vec<&str> = Vec::new();
        let text = screen.text();
        let over: Vec<&str> = text.lines().filter(|line| line.chars().count() > 46).collect();
        assert_eq!(over, wide);
    }
}

#[test]
fn any_text_a_keyboard_can_send_lays_out_as_a_valid_frame() {
    let mut screen = Screen::default();
    screen.say(screen::Ink::PLAIN, "wide 漢字 and e\u{301} and \u{7} a bell");
    let prompt = screen::line(screen::Ink::PLAIN, &"x".repeat(20));
    for columns in [1, 2, 7, 20, 80] {
        let frame = screen.frame(Some(&prompt), columns, 5, 0);
        frame.validate().unwrap();
        assert!(frame.cursor.visible);
    }
    // A line that ends at the edge leaves the cursor at the start of the next.
    let frame = screen.frame(Some(&prompt), 20, 5, 0);
    assert_eq!((frame.cursor.column, frame.cursor.row), (0, 3));
    // A wide character takes two cells and is never split across rows.
    let frame = screen.frame(None, 7, 5, 0);
    assert!(text(&frame).starts_with("wide 漢\n字"), "{}", text(&frame));
    assert!(!frame.cursor.visible);
}
