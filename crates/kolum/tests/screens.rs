//! The screen as a user sees it: keys in, a rendered terminal out. The
//! board, the picker, the detail and the help page are pinned as
//! snapshots; the rest is checked on what the keys did.

use kolum::config::UiConfig;
use kolum::keymap::{Key, Keymap, parse_keys};
use kolum::ui::{App, EditPurpose, Effect, Settings};
use kolum_app::{Command, Event, IssueDetail, load_board};
use kolum_domain::{DomainError, IssueAction, IssueKey, IssueReader, Provider, UserDirectory};
use kolum_provider_fake::FakeProvider;
use ratatui::{Terminal, backend::TestBackend};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn settings() -> Settings {
    // No sync on its own: deadlines stay the test's to decide.
    let ui = UiConfig { sync_secs: 0, ..UiConfig::default() };
    Settings {
        ui,
        writable: true,
        links: true,
        mentions: true,
        actions: true,
        ..Settings::default()
    }
}

async fn loaded_with(settings: Settings) -> App {
    let fake = FakeProvider::new();
    let mut app = App::new(settings, Arc::new(|| {}));
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadBoard(None, 1))]);
    app.on_event(Event::Me(fake.me().await.unwrap()));
    app.on_event(Event::BoardLoaded {
        snapshot: load_board(&fake, None).await.unwrap(),
        fresh: true,
        request: 1,
    });
    app
}

async fn loaded() -> App {
    loaded_with(settings()).await
}

fn press(app: &mut App, keys: &str) {
    for key in parse_keys(keys, Key::char(' ')).unwrap() {
        app.on_key(key, Instant::now());
    }
}

/// Matching runs on nucleo's threads; give it the moment it needs.
fn settle(app: &mut App) {
    for _ in 0..20 {
        app.tick();
    }
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    terminal.backend().to_string()
}

fn selected(app: &App) -> &str {
    app.selected_issue().map(IssueKey::as_str).unwrap_or("")
}

#[tokio::test]
async fn the_board() {
    let mut app = loaded().await;
    insta::assert_snapshot!(screen(&mut app, 150, 40));
}

#[tokio::test]
async fn hjkl_counts_and_jumps_move_the_highlight() {
    let mut app = loaded().await;
    assert_eq!(selected(&app), "ACME-9", "the first card of the first column");
    press(&mut app, "j");
    assert_eq!(selected(&app), "ACME-16");
    press(&mut app, "ll");
    assert_eq!(selected(&app), "ACME-5", "the first card of In Progress");
    press(&mut app, "3j");
    assert_eq!(selected(&app), "ACME-13", "5, 10, 11, then 13");
    press(&mut app, "G");
    assert_eq!(selected(&app), "ACME-42");
    press(&mut app, "gg");
    assert_eq!(selected(&app), "ACME-5");
    press(&mut app, "$");
    assert_eq!(selected(&app), "ACME-8", "Done");
    press(&mut app, "0k");
    assert_eq!(selected(&app), "ACME-9", "back to the first column, at its top");
    press(&mut app, "9l");
    assert_eq!(selected(&app), "ACME-8", "a count past the last column stops there");
}

#[tokio::test]
async fn the_filter_narrows_the_board_and_n_steps_through_it() {
    let mut app = loaded().await;
    press(&mut app, "/billing<CR>");
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("/billing"), "the header shows the filter");
    assert!(!shown.contains("ACME-9 "), "a card without the label is gone");
    let first = selected(&app).to_string();
    press(&mut app, "n");
    assert_ne!(selected(&app), first);
    press(&mut app, "N");
    assert_eq!(selected(&app), first);
    press(&mut app, "<Esc>");
    assert!(!screen(&mut app, 150, 40).contains("/billing"), "Esc clears it");
}

#[tokio::test]
async fn the_issue_picker_matches_as_you_type() {
    let mut app = loaded().await;
    press(&mut app, "<Space>flogin");
    settle(&mut app);
    insta::assert_snapshot!(screen(&mut app, 150, 40));
}

#[tokio::test]
async fn picker_prefixes_filter_before_matching() {
    let mut app = loaded().await;
    press(&mut app, "<Space>f@me #bug");
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("ACME-5 Login times out"), "my bug");
    assert!(shown.contains("ACME-29 Stripe"), "my other bug");
    assert!(!shown.contains("ACME-13 Webhooks"), "mine, but a story");
    assert!(!shown.contains("ACME-10 Search"), "a bug, not mine");
}

#[tokio::test]
async fn enter_in_the_picker_opens_the_issue() {
    let mut app = loaded().await;
    press(&mut app, "<Space>fstripe");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-29"));
    assert_eq!(selected(&app), "ACME-29", "the board follows");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(IssueKey::parse("ACME-29")))]);
}

#[tokio::test]
async fn the_picker_has_a_normal_mode_and_resumes() {
    let mut app = loaded().await;
    press(&mut app, "<Space>fsso");
    settle(&mut app);
    press(&mut app, "<Esc>j");
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("NORMAL"), "Esc leaves insert mode, and j moves instead of typing");
    assert!(shown.contains("\u{f002} sso "), "{shown}");
    press(&mut app, "q");
    assert!(!screen(&mut app, 150, 40).contains("\u{f002} sso"), "q closes it in normal mode");
    press(&mut app, "<Space>'");
    assert!(screen(&mut app, 150, 40).contains("\u{f002} sso"), "<leader>' reopens it as it was");
}

/// ACME-5 opened from the board, then read whole: comments and history in.
async fn open_read(app: &mut App) {
    press(app, "ll<CR>");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-5"));
    detail_of(app, "ACME-5").await;
}

#[tokio::test]
async fn the_issue_detail() {
    let mut app = loaded().await;
    open_read(&mut app).await;
    insta::assert_snapshot!(screen(&mut app, 150, 60));
    press(&mut app, "q");
    assert_eq!(app.open_issue(), None, "q closes the detail, not the app");
    assert!(!app.quit);
}

fn drawn(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    terminal.backend().buffer().clone()
}

/// Where `text` starts on the screen, the first from the top; for text
/// with nothing wide before it on its row.
fn find(screen: &ratatui::buffer::Buffer, text: &str) -> Option<(u16, u16)> {
    (0..screen.area.height).find_map(|y| {
        let row: String = (0..screen.area.width).map(|x| screen[(x, y)].symbol()).collect();
        row.find(text).map(|at| (row[..at].chars().count() as u16, y))
    })
}

/// `/` in an issue searches what it shows, highlights the matches and
/// scrolls to the first; `n` and `N` step through them, round the end.
#[tokio::test]
async fn slash_in_an_issue_finds_its_text_and_n_steps_through_the_matches() {
    let mut app = loaded().await;
    open_read(&mut app).await;
    let (description, comment) = ("30 s TTL", "Raising the TTL");
    assert_eq!(find(&drawn(&mut app, 150, 20), description), None, "below the fold");
    press(&mut app, "/ttl");
    let screen = drawn(&mut app, 150, 20);
    let (x, y) = find(&screen, description).expect("scrolled to the first match");
    let lit = app.theme().match_current;
    assert_eq!(screen[(x + 5, y)].bg, lit, "TTL highlighted, smartcase");
    assert_ne!(screen[(x, y)].bg, lit);
    assert!(find(&screen, "1/2").is_some(), "the count");
    press(&mut app, "<CR>n");
    let screen = drawn(&mut app, 150, 20);
    assert!(find(&screen, comment).is_some() && find(&screen, description).is_none());
    assert!(find(&screen, "2/2").is_some());
    press(&mut app, "n");
    assert!(find(&drawn(&mut app, 150, 20), description).is_some(), "round to the first");
    press(&mut app, "N");
    assert!(find(&drawn(&mut app, 150, 20), comment).is_some(), "and back");
    // Scrolled off the match, a step counts from the top of the view.
    press(&mut app, "ggn");
    assert!(find(&drawn(&mut app, 150, 20), "1/2").is_some(), "the first below the top");
    press(&mut app, "GN");
    assert!(find(&drawn(&mut app, 150, 20), "1/2").is_some(), "the last above the top");
    press(&mut app, "nn");
    assert!(find(&drawn(&mut app, 150, 20), "1/2").is_some(), "steps add up between draws");
    press(&mut app, "n");
    assert!(find(&drawn(&mut app, 150, 20), comment).is_some());
    press(&mut app, "<Esc>");
    let screen = drawn(&mut app, 150, 20);
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-5"), "Esc clears first");
    let (x, y) = find(&screen, comment).unwrap();
    assert_ne!(screen[(x + 12, y)].bg, lit, "no highlight left");
    assert!(find(&screen, "2/2").is_none());
    press(&mut app, "<Esc>");
    assert_eq!(app.open_issue(), None, "then closes");
}

/// Over a transparent background the match keeps the dark text of the
/// badges, not the terminal's own (light) one.
#[tokio::test]
async fn a_match_keeps_its_dark_text_over_a_transparent_background() {
    let mut settings = settings();
    settings.theme_overrides = toml::from_str("bg = \"reset\"\nbadge_fg = \"#010203\"").unwrap();
    let mut app = loaded_with(settings).await;
    open_read(&mut app).await;
    press(&mut app, "/ttl");
    let screen = drawn(&mut app, 150, 20);
    let (x, y) = find(&screen, "30 s TTL").unwrap();
    assert_eq!(screen[(x + 5, y)].fg, ratatui::style::Color::Rgb(1, 2, 3));
}

/// The match `n` landed on stands out from the others, as vim's
/// `CurSearch`, with the same dark text over a transparent background.
#[tokio::test]
async fn the_current_match_has_its_own_colour() {
    let mut settings = settings();
    settings.theme_overrides =
        toml::from_str("bg = \"reset\"\nbadge_fg = \"#010203\"\nmatch_current = \"#040506\"")
            .unwrap();
    let mut app = loaded_with(settings).await;
    open_read(&mut app).await;
    let (other, current) = (app.theme().match_highlight, ratatui::style::Color::Rgb(4, 5, 6));
    press(&mut app, "/ttl");
    let screen = drawn(&mut app, 150, 60);
    let (description, comment) =
        (find(&screen, "30 s TTL").unwrap(), find(&screen, "the TTL").unwrap());
    let cell = |(x, y): (u16, u16), dx| (screen[(x + dx, y)].bg, screen[(x + dx, y)].fg);
    let dark = ratatui::style::Color::Rgb(1, 2, 3);
    assert_eq!(cell(description, 5), (current, dark), "1/2");
    assert_eq!(cell(comment, 4), (other, dark));
    press(&mut app, "<CR>n");
    let screen = drawn(&mut app, 150, 60);
    let cell = |(x, y): (u16, u16), dx| screen[(x + dx, y)].bg;
    assert_eq!((cell(description, 5), cell(comment, 4)), (other, current), "2/2");
}

/// The header and the fields beside the text stand at the top of the
/// view: `n` past the last match of the text wraps to them, and scrolls
/// back up, as vim's `wrapscan`.
#[tokio::test]
async fn n_past_the_last_match_wraps_to_the_first_and_scrolls_up_to_it() {
    let mut app = loaded().await;
    open_read(&mut app).await;
    press(&mut app, "/ana<CR>N");
    let screen = drawn(&mut app, 150, 20);
    assert!(find(&screen, "5/5").is_some(), "N from the first is the last");
    assert!(find(&screen, "Only caution").is_some(), "in the last comment");
    press(&mut app, "n");
    let screen = drawn(&mut app, 150, 20);
    assert!(find(&screen, "1/5").is_some(), "the first, in the header");
    assert!(find(&screen, "After the SSO redirect").is_some(), "back at the top");
}

/// The screen but its status line, which says what was done.
fn view(app: &mut App) -> Vec<String> {
    let mut rows: Vec<String> = screen(app, 150, 20).lines().map(String::from).collect();
    rows.pop();
    rows
}

/// `<C-o>` reopens the issues left or closed, each where it was left;
/// `<C-i>` comes forward again, back to the board, and switches no tab.
#[tokio::test]
async fn ctrl_o_walks_back_through_the_views_left_and_ctrl_i_forward() {
    let mut app = loaded().await;
    open_read(&mut app).await;
    press(&mut app, "5jgt");
    let a = view(&mut app);
    press(&mut app, "gp");
    detail_of(&mut app, "ACME-1").await;
    press(&mut app, "2j");
    let b = view(&mut app);
    press(&mut app, "<Esc>");
    let board = view(&mut app);
    assert_eq!(app.open_issue(), None);
    press(&mut app, "<C-o>");
    detail_of(&mut app, "ACME-1").await;
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-1"), "the issue closed");
    assert_eq!(view(&mut app), b, "where it was left");
    press(&mut app, "<C-o>");
    detail_of(&mut app, "ACME-5").await;
    assert_eq!(view(&mut app), a, "the one it was opened from, on its tab");
    press(&mut app, "<C-o>");
    assert_eq!(view(&mut app), a, "nothing older: the board is kept where it was last left");
    press(&mut app, "<C-i>");
    detail_of(&mut app, "ACME-1").await;
    assert_eq!(view(&mut app), b);
    press(&mut app, "<C-i>");
    assert_eq!(view(&mut app), board, "the board, as it was left");
    press(&mut app, "<C-i>");
    assert_eq!(view(&mut app), board, "nothing newer, and no tab switched");
    press(&mut app, "<C-o><Esc><C-i>");
    assert_eq!(app.open_issue(), None, "leaving after going back drops the way forward");
}

/// Board 1 as the fake has it, under another id.
async fn board_seven(app: &mut App, request: u64) {
    let mut snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
    snapshot.board.id = kolum_domain::BoardId::new("7");
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request });
}

/// Going board, issue, another board, issue, `<C-o>` stops on each
/// board as it was left, filter and highlighted card; the board that is
/// not the one shown is asked for again, its card highlighted when it
/// arrives.
#[tokio::test]
async fn ctrl_o_goes_back_to_each_board_as_it_was_left() {
    let mut app = loaded().await;
    press(&mut app, "/billing<CR>l");
    let card = selected(&app).to_string();
    press(&mut app, "<CR>:board 7<CR>");
    board_seven(&mut app, 2).await;
    assert_eq!(app.open_issue(), None, ":board leaves the issue");
    assert!(screen(&mut app, 150, 40).contains("/billing"), "the filter goes on");
    press(&mut app, "<Esc>");
    press(&mut app, "l<CR>");
    let opened = app.open_issue().unwrap().clone();
    press(&mut app, "<C-o>");
    assert_eq!(app.open_issue(), None, "board 7");
    assert!(!screen(&mut app, 150, 40).contains("/billing"), "its filter, cleared there");
    press(&mut app, "<C-o>");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some(card.as_str()));
    app.take_effects();
    press(&mut app, "<C-o>");
    assert_eq!(app.open_issue(), None);
    let one = Effect::Send(Command::LoadBoard(Some(kolum_domain::BoardId::new("1")), 3));
    assert!(app.take_effects().contains(&one), "board 1 asked for again");
    assert!(screen(&mut app, 150, 40).contains("/billing"), "its filter");
    let snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 3 });
    assert_eq!(selected(&app), card, "its card, once it arrived");
    press(&mut app, "<C-i><C-i><C-i>");
    assert_eq!(app.open_issue(), Some(&opened), "and forward again");
}

/// A card waiting on its board is forgotten once another board is
/// asked for: that board opened later keeps the card on screen.
#[tokio::test]
async fn a_card_waiting_on_its_board_is_forgotten_when_another_is_asked_for() {
    let mut app = loaded().await;
    press(&mut app, "l:board 7<CR>");
    board_seven(&mut app, 2).await;
    press(&mut app, "h");
    let card = selected(&app).to_string();
    press(&mut app, "<C-o>:board 7<CR>");
    board_seven(&mut app, 4).await;
    press(&mut app, ":board 1<CR>");
    let snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 5 });
    assert_eq!(selected(&app), card);
}

/// The board, the provider's, without `key`.
async fn off_the_board(app: &mut App, key: &str) -> IssueKey {
    let gone = IssueKey::parse(key);
    let mut snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
    snapshot.issues.retain(|i| i.key != gone);
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    gone
}

/// A second `<C-o>` while the first step still opens counts from that
/// step, which `<C-i>` comes back to.
#[tokio::test]
async fn ctrl_o_again_while_a_step_opens_keeps_that_step() {
    let mut app = loaded().await;
    press(&mut app, "<CR><Esc>j<CR><Esc>");
    let gone = off_the_board(&mut app, "ACME-16").await;
    // The board, the issue that opens, the one before it.
    press(&mut app, "j<CR><C-o><C-o><C-o>");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-9"));
    app.take_effects();
    press(&mut app, "<C-i>");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(gone))]);
}

/// An issue left that has left the board and cannot be read says so,
/// and the step before it opens.
#[tokio::test]
async fn ctrl_o_past_an_issue_that_cannot_be_read_goes_on_to_the_one_before() {
    let mut app = loaded().await;
    press(&mut app, "<CR><Esc>j<CR><Esc>");
    let gone = off_the_board(&mut app, "ACME-16").await;
    press(&mut app, "<C-o>");
    assert_eq!(app.open_issue(), None, "opened by its key, as any other");
    let error = kolum_domain::DomainError::NotFound(gone.to_string());
    app.on_event(Event::IssueLoadFailed { key: gone, error });
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-9"));
    assert!(screen(&mut app, 150, 20).contains("loading ACME-16 failed"));
}

/// `2<C-o>` goes two issues back; under the help page, nothing changes.
#[tokio::test]
async fn a_count_before_ctrl_o_steps_back_as_many_issues() {
    let mut app = loaded().await;
    press(&mut app, "<CR><Esc>j<CR><Esc>j<CR><Esc>");
    press(&mut app, "?<C-o>");
    assert_eq!(app.open_issue(), None, "not behind the help page");
    press(&mut app, "q2<C-o>");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-16"));
}

/// `<leader>l` links the open issue: a relation, then the other issue,
/// shown at once under Linked issues; `<leader>L` removes one.
#[tokio::test]
async fn links_are_added_and_removed_from_the_issue() {
    use kolum_domain::{IssueWriter, LinkId};
    let mut app = loaded().await;
    paste(&mut app, "ACME-10");
    app.take_effects();
    press(&mut app, "<Space>l");
    let key = IssueKey::parse("ACME-10");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LinkTypes(key.clone()))]);
    let result = FakeProvider::new().link_types().await;
    app.on_event(Event::LinkTypes { key: key.clone(), result });
    assert!(screen(&mut app, 150, 40).contains("Link ACME-10"));
    press(&mut app, "duplicates");
    settle(&mut app);
    press(&mut app, "<CR>login");
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("ACME-10 duplicates …"), "the picker says what for");
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects());
    let [(_, on, kolum_app::Write::Link(link))] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(
        (on.as_str(), link.relation(), link.other.as_str()),
        ("ACME-10", "duplicates", "ACME-5")
    );
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("duplicates") && shown.contains("ACME-5 Login times out"), "{shown}");

    press(&mut app, "<Space>L");
    press(&mut app, "34");
    settle(&mut app);
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects());
    let id = LinkId::new("ACME-34>ACME-10:Blocks");
    assert_eq!(sent, [(sent[0].0, "ACME-10".into(), kolum_app::Write::Unlink(id))]);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("the link to ACME-34 removed"));
    assert!(!shown.contains("is blocked by"), "gone at once: {shown}");

    press(&mut app, "<Space>l");
    assert!(app.take_effects().is_empty(), "the kinds read once a session");
    press(&mut app, "relates<CR>");
    settle(&mut app);
    press(&mut app, "<C-Space>");
    app.on_event(Event::SearchResults {
        id: 1,
        result: Ok(vec![FakeProvider::new().issue(&key).await.unwrap()]),
    });
    settle(&mut app);
    assert!(!screen(&mut app, 150, 40).contains("ACME-10 Search"), "not itself, even remote");
}

/// The kinds of link arriving once another issue is open open nothing.
#[tokio::test]
async fn a_late_reply_does_not_link_another_issue() {
    use kolum_domain::IssueWriter;
    let mut app = loaded().await;
    paste(&mut app, "ACME-10");
    press(&mut app, "<Space>lq");
    paste(&mut app, "ACME-5");
    let result = FakeProvider::new().link_types().await;
    app.on_event(Event::LinkTypes { key: IssueKey::parse("ACME-10"), result });
    assert!(!screen(&mut app, 150, 40).contains("Link ACME-10"));
}

/// A provider without links says so, rather than failing at it.
#[tokio::test]
async fn without_links_the_link_keys_say_so() {
    let mut app = loaded_with(Settings { links: false, ..settings() }).await;
    paste(&mut app, "ACME-10");
    app.take_effects();
    for keys in ["<Space>l", "<Space>L"] {
        press(&mut app, keys);
        assert!(screen(&mut app, 150, 20).contains("This provider has no issue links in kolum"));
        assert!(app.take_effects().is_empty());
    }
}

/// `gl` lists the issue's links and children; Enter opens one.
#[tokio::test]
async fn gl_opens_a_linked_issue() {
    let mut app = loaded().await;
    paste(&mut app, "ACME-10");
    press(&mut app, "gl");
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("is blocked by"));
    press(&mut app, "<CR>");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-34"));
    let lonely = load_board(&FakeProvider::new(), None).await.unwrap();
    let lonely =
        lonely.issues.iter().find(|i| i.links.is_empty() && i.subtasks.is_empty()).unwrap();
    paste(&mut app, lonely.key.as_str());
    press(&mut app, "gl");
    let said = format!("{} has no linked or child issue", lonely.key);
    assert!(screen(&mut app, 150, 20).contains(&said));
}

/// A linked issue off the board is read when `gl` highlights it, once,
/// and previewed in full when it lands; the picker stays where it was.
#[tokio::test]
async fn gl_previews_a_linked_issue_off_the_board_once_read() {
    let fake = FakeProvider::new();
    let far = IssueKey::parse("ACME-34");
    let mut app = App::new(settings(), Arc::new(|| {}));
    app.take_effects();
    let mut snapshot = load_board(&fake, None).await.unwrap();
    snapshot.issues.retain(|i| i.key != far);
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    paste(&mut app, "ACME-10");
    app.take_effects();
    press(&mut app, "gl");
    settle(&mut app);
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(far.clone()))]);
    press(&mut app, "<Esc>jk");
    settle(&mut app);
    assert!(app.take_effects().is_empty(), "asked once, when first highlighted");
    let description = fake.issue(&far).await.unwrap().description_or_empty().plain_text();
    let words: Vec<&str> = description.split_whitespace().take(3).collect();
    let words = words.join(" ");
    assert!(!screen(&mut app, 150, 40).contains(&words), "not read yet");
    detail_of(&mut app, "ACME-34").await;
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("Linked to ACME-10") && shown.contains(&words), "{shown}");
}

/// The app as the binary builds it: links read by the provider.
async fn pasting() -> App {
    let fake = FakeProvider::new();
    loaded_with(Settings { issue_at: Arc::new(move |url| fake.issue_at(url)), ..settings() }).await
}

fn paste(app: &mut App, text: &str) {
    app.on_paste(text, Instant::now());
}

/// A link or a key pasted on the board or in an issue opens it, as Enter
/// would; a link elsewhere, or text, says so.
#[tokio::test]
async fn pasting_a_link_or_a_key_opens_its_issue() {
    let mut app = pasting().await;
    paste(&mut app, "https://demo.kolum.invalid/browse/ACME-29\n");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-29"));
    assert_eq!(selected(&app), "ACME-29", "the board follows");
    paste(&mut app, " ACME-10 ");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-10"), "from an issue too");
    paste(&mut app, "https://github.com/acme/web/issues/4");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-10"));
    let shown = screen(&mut app, 150, 20);
    assert!(shown.contains("Not an issue of this site: https://github.com/acme/web/issues/4"));
    paste(&mut app, "see\nthe   logs");
    assert!(screen(&mut app, 150, 20).contains("No issue in what was pasted: see the logs"));
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-10"));
    press(&mut app, "?");
    paste(&mut app, "ACME-29");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-10"), "not under the help");
    assert!(screen(&mut app, 150, 20).contains("Paste a link or a key on the board"));
    press(&mut app, "qq");
    paste(&mut app, "acme-29");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-29"), "a key in any case");
    press(&mut app, "q3g");
    paste(&mut app, "ACME-10");
    press(&mut app, "q");
    assert_eq!(app.open_issue(), None, "the count and the `g` typed before are gone");
}

/// The config's problems shown, a paste closes them, as a key does.
#[tokio::test]
async fn a_paste_over_the_config_problems_only_closes_them() {
    let mut app = loaded_with(Settings { problems: vec!["oops".into()], ..settings() }).await;
    paste(&mut app, "ACME-5");
    assert_eq!(app.open_issue(), None);
    assert!(!screen(&mut app, 150, 20).contains("oops"));
}

/// Pasted into a picker or the `/` line, the text is typed in; a link
/// there becomes its key.
#[tokio::test]
async fn pasting_into_a_picker_or_a_line_types_it_in() {
    let mut app = pasting().await;
    press(&mut app, "<Space>f<Esc>");
    paste(&mut app, "https://demo.kolum.invalid/browse/ACME-29");
    settle(&mut app);
    assert!(!screen(&mut app, 150, 40).contains("demo.kolum"), "the key, not the link");
    press(&mut app, "<CR>");
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-29"));
    press(&mut app, "q/");
    paste(&mut app, "billing\n");
    assert!(screen(&mut app, 150, 40).contains("/billing"), "the filter, as typed");
    press(&mut app, "<Esc>:");
    paste(&mut app, "https://demo.kolum.invalid/browse/ACME-29");
    assert!(screen(&mut app, 150, 40).contains(":https://demo.kolum.invalid"), "a link, as is");
}

#[tokio::test]
async fn a_search_with_an_upper_case_letter_minds_the_case() {
    let mut app = loaded().await;
    open_read(&mut app).await;
    press(&mut app, "/Ttl");
    assert!(find(&drawn(&mut app, 150, 20), "0/0").is_some());
    press(&mut app, "<Esc>/TTL");
    assert!(find(&drawn(&mut app, 150, 20), "1/2").is_some());
}

#[tokio::test]
async fn a_narrow_detail_stacks_its_columns() {
    let mut app = loaded().await;
    press(&mut app, "<CR>");
    let shown = screen(&mut app, 70, 60);
    let description = shown.find("An admin switch").unwrap();
    let status = shown.find("Status").unwrap();
    assert!(status > description, "the fields come after the content");
}

#[tokio::test]
async fn the_help_page() {
    let mut app = loaded().await;
    press(&mut app, "?");
    insta::assert_snapshot!(screen(&mut app, 120, 50));
}

/// `/` on the help page keeps the keys whose line has every word typed;
/// Esc clears the filter, then closes the page.
#[tokio::test]
async fn the_help_page_filters_as_you_type() {
    let mut app = loaded().await;
    press(&mut app, "?/open parent");
    let shown = screen(&mut app, 150, 50);
    assert!(shown.contains("Open the parent issue"), "{shown}");
    assert!(!shown.contains("Change the status"), "the rest is hidden");
    assert!(!shown.contains("[keys.picker]"), "and the sections left empty");
    press(&mut app, "<CR>");
    assert!(!screen(&mut app, 150, 50).contains("Change the status"), "kept after Enter");
    press(&mut app, "<Esc>");
    assert!(screen(&mut app, 150, 50).contains("Change the status"), "Esc clears it");
    press(&mut app, "<Esc>");
    assert!(!screen(&mut app, 150, 50).contains("[keys.board]"), "then closes the page");
    assert!(!app.quit);
}

#[tokio::test]
async fn the_help_page_follows_a_rebinding() {
    let mut settings = settings();
    let keys = toml::from_str("[board]\n\"J\" = \"move_card_right\"\n").unwrap();
    settings.keymap = Keymap::from_config(&keys).0;
    let mut app = loaded_with(settings).await;
    press(&mut app, "?");
    let shown = screen(&mut app, 120, 50);
    assert!(shown.contains("L J "), "{shown}");
}

#[tokio::test]
async fn a_prefix_shows_what_can_follow() {
    let mut app = loaded().await;
    press(&mut app, "y");
    insta::assert_snapshot!(screen(&mut app, 100, 30));
}

#[tokio::test]
async fn copying_and_opening_hand_the_work_to_the_event_loop() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "yy");
    assert_eq!(app.take_effects(), [Effect::Copy("ACME-9".into())]);
    press(&mut app, "o");
    assert_eq!(
        app.take_effects(),
        [Effect::Open("https://demo.kolum.invalid/browse/ACME-9".into())]
    );
}

#[tokio::test]
async fn config_problems_are_shown_until_a_key() {
    let mut settings = settings();
    settings.problems = vec!["unknown setting `ui.thme`".into()];
    let mut app = loaded_with(settings).await;
    assert!(screen(&mut app, 100, 30).contains("unknown setting `ui.thme`"));
    press(&mut app, "j");
    assert!(!screen(&mut app, 100, 30).contains("unknown setting"));
    assert_eq!(selected(&app), "ACME-9", "the key that closed the box did nothing else");
}

#[tokio::test]
async fn the_theme_changes_live_and_a_preview_is_undone_on_close() {
    let mut app = loaded().await;
    press(&mut app, ":theme gruvbox<CR>");
    assert_eq!(app.theme(), &kolum::theme::Theme::builtin("gruvbox").unwrap());
    press(&mut app, "<Space>tkanag");
    settle(&mut app);
    assert_eq!(app.theme(), &kolum::theme::Theme::builtin("kanagawa").unwrap(), "previewed");
    press(&mut app, "<Esc><Esc>");
    assert_eq!(app.theme(), &kolum::theme::Theme::builtin("gruvbox").unwrap(), "restored");
    press(&mut app, ":theme nope<CR>");
    assert!(screen(&mut app, 100, 30).contains("no theme `nope`"));
}

#[tokio::test]
async fn assign_runs_from_the_command_line_like_its_key() {
    let mut app = loaded().await;
    press(&mut app, ":assign<CR>");
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("Ana Silva (AS)") && shown.contains("Unassigned"), "{shown}");
}

#[tokio::test]
async fn q_on_the_board_quits() {
    let mut app = loaded().await;
    press(&mut app, "<Esc>");
    assert!(!app.quit, "Esc out of habit does not quit");
    press(&mut app, "q");
    assert!(app.quit);
}

#[tokio::test]
async fn every_screen_survives_a_tiny_terminal() {
    for keys in ["", "<CR>", "<Space>flogin", "?", "y", ":theme"] {
        for (w, h) in [(0, 0), (1, 1), (10, 3), (30, 8), (79, 12)] {
            let mut app = loaded().await;
            if !keys.is_empty() {
                press(&mut app, keys);
            }
            settle(&mut app);
            // Drawn, not printed: TestBackend cannot print a 0-wide buffer.
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
        }
    }
}

async fn detail_of(app: &mut App, key: &str) {
    let fake = FakeProvider::new();
    let key = IssueKey::parse(key);
    let detail = IssueDetail {
        issue: fake.issue(&key).await.unwrap(),
        comments: fake.comments(&key).await.unwrap(),
        activity: fake.activity(&key).await.unwrap(),
        layout: None,
        children: vec![],
        external_links: Some(fake.external_links(&key).await.unwrap()),
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
}

/// What the issue points at outside the tracker shows under Development,
/// each with its state and where it comes from; `gx` lists them and Enter
/// opens the one picked in the browser.
#[tokio::test]
async fn gx_opens_what_the_issue_points_at_in_the_browser() {
    let mut app = loaded().await;
    paste(&mut app, "ACME-5");
    press(&mut app, "gx");
    assert!(screen(&mut app, 150, 20).contains("ACME-5 is still being read: `gx` once it is"));
    detail_of(&mut app, "ACME-5").await;
    let shown = screen(&mut app, 150, 80);
    assert!(shown.contains("Development"), "{shown}");
    assert!(shown.contains("pull request   Retry the login on 401  merged  GitLab"), "{shown}");
    assert!(shown.contains("link           Runbook  Wiki"), "{shown}");
    app.take_effects();
    press(&mut app, "gx");
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("Development of ACME-5"));
    press(&mut app, "<Esc>j<CR>");
    let runbook = "https://wiki.kolum.invalid/runbook";
    assert_eq!(app.take_effects(), [Effect::Open(runbook.into())]);
    // Opened from a bulk read, which does not read them: not known yet.
    let fake = FakeProvider::new();
    let six = IssueKey::parse("ACME-6");
    let bulk = kolum_domain::IssueInFull {
        issue: fake.issue(&six).await.unwrap(),
        comments: vec![],
        activity: vec![],
    };
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(IssueDetail::from(bulk))]));
    paste(&mut app, "ACME-6");
    press(&mut app, "gx");
    assert!(screen(&mut app, 150, 20).contains("ACME-6 is still being read: `gx` once it is"));
    detail_of(&mut app, "ACME-6").await;
    assert!(!screen(&mut app, 150, 80).contains("Development"), "none, no heading");
    press(&mut app, "gx");
    let said = "ACME-6 has no merge request, branch, commit or web link";
    assert!(screen(&mut app, 150, 20).contains(said));
}

#[tokio::test]
async fn the_detail_scrolls_and_switches_tabs() {
    let mut app = loaded().await;
    press(&mut app, "ll<CR>");
    detail_of(&mut app, "ACME-5").await;
    let top = screen(&mut app, 120, 20);
    assert!(top.contains("After the SSO redirect"));
    press(&mut app, "G");
    let bottom = screen(&mut app, 120, 20);
    assert!(!bottom.contains("After the SSO redirect"), "G scrolled past the description");
    assert!(bottom.contains("single-use anyway"), "and reached the last comment");
    press(&mut app, "gg");
    assert_eq!(screen(&mut app, 120, 20), top);
    press(&mut app, "3j<C-d><C-u>3k");
    assert_eq!(screen(&mut app, 120, 20), top, "down and back up again");

    press(&mut app, "gt");
    let history = screen(&mut app, 120, 60);
    assert!(history.contains("Status: Backlog → In Progress"), "{history}");
    assert!(!history.contains("I can reproduce"), "History has no comments");
    press(&mut app, "gt");
    let all = screen(&mut app, 120, 60);
    assert!(all.contains("Status: ∅ → Backlog") && all.contains("I can reproduce"));
    press(&mut app, "gTgT");
    assert!(!screen(&mut app, 120, 60).contains("Status: ∅"), "back on Comments");
}

/// Rich text kept in custom fields, as Jira's bug templates do, shows
/// under the description: every field that has some, or the ones listed.
#[tokio::test]
async fn the_detail_shows_rich_custom_fields_under_the_description() {
    let open = |app: &mut App| {
        press(app, "/ACME-10<CR><CR>");
        screen(app, 140, 40)
    };
    let shown = open(&mut loaded().await);
    assert!(
        shown.contains("\u{f036} Description"),
        "an icon and a title head each section: {shown}"
    );
    assert!(shown.contains("\u{f036} Acceptance criteria"));
    assert!(shown.contains("Tokens refresh before they expire"));
    let mut app = loaded().await;
    press(&mut app, "/ACME-11<CR><CR>");
    let empty = screen(&mut app, 140, 40);
    assert!(empty.contains("ACME-11") && !empty.contains("Acceptance"), "an empty one is left out");

    let mut settings = settings();
    settings.ui.detail_sections = Some(vec![]);
    let none = open(&mut loaded_with(settings).await);
    assert!(!none.contains("Acceptance criteria"), "only the ones listed");
    let mut settings = self::settings();
    settings.ui.detail_sections = Some(vec!["customfield_10030".into()]);
    assert!(open(&mut loaded_with(settings).await).contains("Tokens refresh"), "by id");
}

/// The board's copy of an issue carries fewer fields than the detail
/// loaded (Jira sends rich text fields only for one issue): a sync must
/// not take them away from the open detail.
#[tokio::test]
async fn a_board_sync_keeps_the_fields_only_the_detail_loaded() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    let key = IssueKey::parse("ACME-10");
    let issue = fake.issue(&key).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    let mut snapshot = load_board(&fake, None).await.unwrap();
    for issue in &mut snapshot.issues {
        issue.fields.clear();
    }
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    assert!(screen(&mut app, 140, 40).contains("Tokens refresh before they expire"));
}

/// The board does not carry every field; an issue opened again starts from
/// what its last opening read, so its right-hand column does not fill in twice.
#[tokio::test]
async fn an_issue_opened_again_starts_from_what_it_last_read() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let mut snapshot = load_board(&fake, None).await.unwrap();
    for issue in &mut snapshot.issues {
        issue.fields.clear();
    }
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    press(&mut app, "/ACME-10<CR><CR>");
    let issue = fake.issue(&IssueKey::parse("ACME-10")).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    press(&mut app, "q");
    press(&mut app, "<CR>");
    assert_eq!(selected(&app), "ACME-10");
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("Tokens refresh before they expire"), "{shown}");
}

/// What an earlier run read in full is there at the first opening.
#[tokio::test]
async fn an_issue_read_on_an_earlier_run_opens_with_its_fields() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let mut snapshot = load_board(&fake, None).await.unwrap();
    for issue in &mut snapshot.issues {
        issue.fields.clear();
    }
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    let issue = fake.issue(&IssueKey::parse("ACME-10")).await.unwrap();
    let comments = fake.comments(&issue.key).await.unwrap();
    assert!(!comments.is_empty());
    let detail = IssueDetail {
        issue,
        comments,
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(detail)]));
    press(&mut app, "/ACME-10<CR><CR>");
    let shown = screen(&mut app, 140, 60);
    assert!(shown.contains("Tokens refresh before they expire"), "{shown}");
    assert!(shown.contains("Comments (1)"), "its comments too: {shown}");
}

/// Which read of an issue wins is the service's to say: the screen shows
/// the copy it sent last.
#[tokio::test]
async fn the_screen_shows_the_read_the_service_sent_last() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let issue = fake.issue(&IssueKey::parse("ACME-10")).await.unwrap();
    let with = |n: usize, issue: &kolum_domain::Issue| IssueDetail {
        issue: issue.clone(),
        comments: (0..n)
            .map(|i| kolum_domain::Comment {
                id: format!("c{i}"),
                author: issue.reporter.clone().unwrap(),
                body: kolum_domain::RichText::from_markdown("hello"),
                created: issue.created,
                thread: None,
                source: None,
            })
            .collect(),
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    let comments = |app: &mut App| {
        press(app, "/ACME-10<CR><CR>");
        let shown = screen(app, 140, 60);
        press(app, "q<Esc>");
        shown
    };
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(with(3, &issue))]));
    assert!(comments(&mut app).contains("Comments (3)"));
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(with(2, &issue))));
    assert!(comments(&mut app).contains("Comments (2)"));
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(with(1, &issue))]));
    assert!(comments(&mut app).contains("Comments (1)"));
}

/// Jira Cloud sends a board's descriptions as wiki markup, an open issue's
/// as rich text: a sync while the issue is open keeps the rich one.
#[tokio::test]
async fn a_board_sync_keeps_the_description_the_detail_loaded() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    let key = IssueKey::parse("ACME-10");
    let issue = fake.issue(&key).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    let mut snapshot = load_board(&fake, None).await.unwrap();
    for issue in &mut snapshot.issues {
        issue.description = Some(kolum_domain::RichText::from_markdown("h3. Context{{raw}}"));
    }
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("Offset pagination over a non-unique sort"), "{shown}");
    assert!(!shown.contains("h3. Context"), "{shown}");
}

/// A board copy newer than the detail's read takes its description when it
/// carries one (Data Center's boards do), emptied or not, and keeps the
/// detail's when it carries none (Jira Cloud's do not).
#[tokio::test]
async fn a_board_sync_brings_a_newer_description() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    let key = IssueKey::parse("ACME-10");
    let issue = fake.issue(&key).await.unwrap();
    let updated = issue.updated;
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    let sync = |minutes, description: Option<&str>| {
        let fake = &fake;
        let key = &key;
        let description = description.map(kolum_domain::RichText::from_markdown);
        async move {
            let mut snapshot = load_board(fake, None).await.unwrap();
            let issue = snapshot.issues.iter_mut().find(|i| &i.key == key).unwrap();
            issue.updated = updated + time::Duration::minutes(minutes);
            issue.description = description;
            Event::BoardLoaded { snapshot, fresh: true, request: 1 }
        }
    };
    let read = "Offset pagination over a non-unique sort";
    app.on_event(sync(1, None).await);
    assert!(screen(&mut app, 140, 40).contains(read), "a Cloud board's copy carries none");
    app.on_event(sync(2, Some("Rewritten by a colleague")).await);
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("Rewritten by a colleague"), "{shown}");
    assert!(!shown.contains(read), "{shown}");
    app.on_event(sync(3, Some("")).await);
    let shown = screen(&mut app, 140, 40);
    assert!(!shown.contains("Rewritten by a colleague"), "emptied since: {shown}");
}

/// Unset, the right-hand column shows every field: the built-in ones, then
/// each custom field the issue fills that is not rich text.
#[tokio::test]
async fn the_detail_shows_every_field_unless_the_config_lists_some() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    let shown = screen(&mut app, 140, 60);
    for label in ["Status", "Reporter", "Updated", "Team"] {
        assert!(shown.contains(label), "{label}: {shown}");
    }
    assert!(shown.contains("Platform"));
    let right: String = shown.lines().map(|l| l.chars().skip(95).collect::<String>()).collect();
    assert!(!right.contains("Acceptance"), "rich text stays in the middle: {right}");
}

/// With the provider's layout, the detail shows the fields the web does,
/// in its order: beside the issue after the status, and in the body.
#[tokio::test]
async fn the_detail_follows_the_providers_layout() {
    let open = |settings| async move {
        let mut app = loaded_with(settings).await;
        press(&mut app, "/ACME-10<CR><CR>");
        let mut issue = FakeProvider::new().issue(&IssueKey::parse("ACME-10")).await.unwrap();
        issue.due = Some(time::macros::date!(2026 - 12 - 01));
        let ids = |ids: &[&str]| ids.iter().map(|id| kolum_domain::FieldId::new(*id)).collect();
        let named = |rows: &[(&str, &str)]| {
            let field = |(id, name): &(&str, &str)| kolum_domain::LayoutField {
                id: kolum_domain::FieldId::new(id.trim_end_matches('?')),
                name: name.to_string(),
                only_filled: id.ends_with('?'),
            };
            rows.iter().map(field).collect()
        };
        let layout = kolum_domain::FieldLayout {
            side: named(&[
                ("title", "Summary"),
                ("due", "Due date"),
                ("customfield_10020", "Team"),
                ("assignee", "Assignee"),
                ("customfield_10050", "Code Owner"),
                ("labels", "Labels"),
                ("epic", "Parent"),
                ("estimate", "Story Points"),
                ("customfield_10060?", "Platforms"),
                ("priority?", "Priority"),
            ]),
            body: ids(&["customfield_10030", "description"]),
        };
        let detail = IssueDetail {
            issue,
            comments: vec![],
            activity: vec![],
            layout: Some(layout),
            children: vec![],
            external_links: None,
        };
        app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
        screen(&mut app, 140, 60)
    };
    let shown = open(settings()).await;
    let at = |label: &str| shown.find(label).unwrap_or_else(|| panic!("{label}: {shown}"));
    let side = [
        "Status",
        "Summary",
        "Due date",
        "Team",
        "Assignee",
        "Code Owner",
        "Labels",
        "Parent",
        "Story Points",
        "Priority",
    ];
    let places: Vec<usize> = side.iter().map(|l| at(l)).collect();
    assert!(places.is_sorted(), "{side:?} in this order: {shown}");
    let lines: Vec<&str> = shown.lines().collect();
    let summary = lines.iter().position(|l| l.contains("│Summary")).unwrap();
    assert!(lines[summary + 1].contains("Search API returns"), "a pinned title shows: {shown}");
    assert!(!shown.contains("Reporter") && !shown.contains("Updated"), "only the layout's");
    assert!(!shown.contains("customfield_"), "an empty field goes by its name too: {shown}");
    assert!(!shown.contains("Platforms"), "shown only once filled, and it is empty");
    assert!(at("\u{f036} Acceptance criteria") < at("\u{f036} Description"), "the body's order");

    let mut settings = settings();
    settings.ui.detail_fields = Some(vec!["reporter".into()]);
    let configured = open(settings).await;
    assert!(configured.contains("Reporter") && !configured.contains("Due date"), "config wins");
}

/// The layout is the same for every issue of a type: an issue opens with
/// the one its type had last time, before its own fields arrive.
#[tokio::test]
async fn an_issue_opens_with_the_layout_its_type_had() {
    use kolum_domain::{FieldId, FieldLayout, LayoutField};
    let issue = FakeProvider::new().issue(&IssueKey::parse("ACME-10")).await.unwrap();
    let layout = |name: &str| FieldLayout {
        side: vec![LayoutField {
            id: FieldId::new("customfield_10020"),
            name: name.into(),
            only_filled: false,
        }],
        body: vec![FieldId::new("description")],
    };
    let mut app = loaded().await;
    let kept = std::collections::BTreeMap::from([(kolum_app::layout_key(&issue), layout("Squad"))]);
    app.on_event(Event::FieldLayouts(kept));
    press(&mut app, "/ACME-10<CR><CR>");
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("Squad") && !shown.contains("Reporter"), "at once: {shown}");

    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: Some(layout("Team now")),
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    press(&mut app, "q<CR>");
    assert!(screen(&mut app, 140, 40).contains("Team now"), "the latest one is kept");
}

#[tokio::test]
async fn the_detail_lists_links_and_configured_custom_fields() {
    let mut settings = settings();
    settings.ui.detail_fields =
        Some(vec!["status".into(), "customfield_10020".into(), "Story points".into()]);
    let mut app = loaded_with(settings).await;
    press(&mut app, "ll<CR>");
    press(&mut app, ":q<CR>");
    assert!(app.quit, ":q quits from anywhere");

    let mut settings = self::settings();
    settings.ui.detail_fields =
        Some(vec!["status".into(), "customfield_10020".into(), "Story points".into()]);
    let mut app = loaded_with(settings).await;
    press(&mut app, "/ACME-10<CR><CR>");
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("is blocked by"), "{shown}");
    assert!(shown.contains("ACME-34 GraphQL endpoint"));
    assert!(shown.contains("Team") && shown.contains("Platform"), "a custom field by id");
    assert!(shown.contains("Story points") && shown.contains("None"), "a field the issue lacks");
    assert!(!shown.contains("Reporter"), "only what the config lists");
    press(&mut app, "yu");
    assert_eq!(
        app.take_effects().pop(),
        Some(Effect::Copy("https://demo.kolum.invalid/browse/ACME-10".into()))
    );
}

#[tokio::test]
async fn the_help_page_scrolls_within_its_length() {
    let mut app = loaded().await;
    press(&mut app, "?");
    let top = screen(&mut app, 120, 20);
    press(&mut app, "k");
    assert_eq!(screen(&mut app, 120, 20), top, "already at the top");
    press(&mut app, "<C-d>");
    assert_ne!(screen(&mut app, 120, 20), top);
    press(&mut app, "G");
    let bottom = screen(&mut app, 120, 20);
    press(&mut app, "j");
    assert_eq!(screen(&mut app, 120, 20), bottom, "already at the bottom");
    press(&mut app, "gg");
    assert_eq!(screen(&mut app, 120, 20), top);
    press(&mut app, "5j<C-u>q");
    assert!(!screen(&mut app, 120, 20).contains("Keys  (j/k"), "q closes it");
}

#[tokio::test]
async fn the_picker_remembers_searches() {
    let mut app = loaded().await;
    for query in ["stripe", "webhook"] {
        press(&mut app, &format!("<Space>f{query}"));
        settle(&mut app);
        press(&mut app, "<CR>q");
    }
    press(&mut app, "<Space>f<Up>");
    assert!(screen(&mut app, 150, 40).contains("\u{f002} webhook"), "the latest first");
    press(&mut app, "<Up><Up>");
    assert!(
        screen(&mut app, 150, 40).contains("\u{f002} stripe"),
        "and no further than the oldest"
    );
    press(&mut app, "<Down>");
    assert!(screen(&mut app, 150, 40).contains("\u{f002} webhook"));
    press(&mut app, "<Down>");
    assert!(screen(&mut app, 150, 40).contains("\u{f002} \u{20}"), "past the newest: empty again");
}

#[tokio::test]
async fn marks_make_an_action_apply_to_several_issues() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "<Space>f#bug @me");
    settle(&mut app);
    press(&mut app, "<Tab><Tab><C-y>");
    let Some(Effect::Copy(keys)) = app.take_effects().pop() else { panic!("expected a copy") };
    assert_eq!(keys.split(' ').count(), 2, "{keys}");
}

#[tokio::test]
async fn picker_actions_reach_the_highlighted_issue() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "<Space>fstripe");
    settle(&mut app);
    press(&mut app, "<C-o>");
    assert_eq!(
        app.take_effects(),
        [Effect::Open("https://demo.kolum.invalid/browse/ACME-29".into())]
    );
    press(&mut app, "<Space>fstripe");
    settle(&mut app);
    app.take_effects();
    press(&mut app, "<C-t>");
    assert_eq!(
        app.take_effects(),
        [Effect::Send(Command::Transitions(IssueKey::parse("ACME-29")))]
    );
    press(&mut app, "<Space>fstripe");
    settle(&mut app);
    press(&mut app, "<C-d><C-u><Esc>Gggkj");
    press(&mut app, "<C-Space>");
    assert!(screen(&mut app, 150, 40).contains("[remote"), "the picker went remote");
}

#[tokio::test]
async fn the_command_palette_runs_what_it_lists() {
    let mut app = loaded().await;
    press(&mut app, "<Space>pshow the keys");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert!(screen(&mut app, 120, 40).contains("Keys  (/ to search"), "it ran `help`");
}

/// Every action is a `:` command too, by its name.
#[tokio::test]
async fn an_action_runs_from_the_command_line() {
    use kolum_domain::IssueReader;
    let parent =
        FakeProvider::new().issue(&IssueKey::parse("ACME-5")).await.unwrap().parent.unwrap().key;
    let mut app = loaded().await;
    press(&mut app, "ll"); // ACME-5
    app.take_effects();
    press(&mut app, ":open_p");
    assert!(screen(&mut app, 140, 40).contains("Open the parent issue"), "proposed");
    press(&mut app, "arent<CR>");
    assert!(app.take_effects().contains(&Effect::Send(Command::LoadIssue(parent))));
}

#[tokio::test]
async fn the_command_line_reports_what_it_cannot_do() {
    let mut app = loaded().await;
    press(&mut app, ":frobnicate<CR>");
    assert!(screen(&mut app, 100, 20).contains("Not a command: frobnicate"));
    press(&mut app, ":jql project = X<CR>");
    let shown = screen(&mut app, 100, 20);
    assert!(
        shown.contains("\u{f002} !project = X") && shown.contains("[remote"),
        ":jql opens a remote search: {shown}"
    );
    press(&mut app, "<Esc><Esc>");
    press(&mut app, ":theme<CR>");
    assert!(screen(&mut app, 100, 20).contains(" Themes "), ":theme alone opens the picker");
    press(&mut app, "<Esc><Esc>:<Esc>");
    app.take_effects();
    press(&mut app, ":refresh<CR>");
    assert_eq!(
        app.take_effects(),
        [Effect::Send(Command::ReloadBoard(Some(kolum_domain::BoardId::new("1")), 2))]
    );
}

#[tokio::test]
async fn a_refresh_keeps_the_highlight_on_the_same_issue() {
    let mut app = loaded().await;
    press(&mut app, "ll3j");
    let before = selected(&app).to_string();
    app.on_event(Event::BoardLoaded {
        snapshot: load_board(&FakeProvider::new(), None).await.unwrap(),
        fresh: true,
        request: 1,
    });
    assert_eq!(selected(&app), before);
    app.on_event(Event::Failed {
        what: "loading the board".into(),
        error: kolum_domain::DomainError::Transport("timed out".into()),
    });
    assert!(screen(&mut app, 120, 30).contains("loading the board failed: transport: timed out"));
}

fn saved_filters(app: &mut App) -> Vec<String> {
    app.take_effects()
        .into_iter()
        .filter_map(|e| match e {
            Effect::SaveState(state) => state.applied_filter,
            _ => None,
        })
        .collect()
}

/// The board filter is kept for the next run once applied, not while typed.
#[tokio::test]
async fn the_board_filter_is_kept_when_applied_or_cleared() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "/@me");
    assert!(saved_filters(&mut app).is_empty(), "not while typed");
    press(&mut app, "<CR>");
    assert_eq!(saved_filters(&mut app), ["@me"], "Enter");
    press(&mut app, "/x<Esc>");
    assert_eq!(saved_filters(&mut app), [""], "Esc clears it");
    press(&mut app, "<Space>ubruno");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert_eq!(saved_filters(&mut app), ["@BrunoCosta"], "Space u");
    press(&mut app, "?/zz<CR>");
    assert!(saved_filters(&mut app).is_empty(), "the help page's filter is not the board's");
}

/// The filter of the last run, or the config's, is on at start.
#[tokio::test]
async fn the_board_opens_with_the_kept_filter() {
    let mut settings = settings();
    settings.ui.filter = "ACME-29".into();
    let mut app = loaded_with(settings).await;
    let shown = screen(&mut app, 150, 30);
    assert!(shown.contains("/ACME-29") && shown.contains("No cards"), "{shown}");
}

/// A toggle kept for the next run keeps the config's filter as the
/// config's: changed there, it is the new one that starts the next run.
#[tokio::test]
async fn a_toggle_does_not_keep_the_configs_filter_as_applied() {
    let kept = |app: &mut App| -> Vec<Option<String>> {
        app.take_effects()
            .into_iter()
            .filter_map(|e| match e {
                Effect::SaveState(state) => Some(state.applied_filter),
                _ => None,
            })
            .collect()
    };
    let mut settings = settings();
    settings.ui.filter = "@me".into();
    let mut app = loaded_with(settings).await;
    app.take_effects();
    press(&mut app, "ze");
    assert_eq!(kept(&mut app), [None]);
    press(&mut app, "/<CR>ze");
    assert_eq!(kept(&mut app), [Some("@me".into()), Some("@me".into())], "applied, then kept");
}

/// "Refreshing…" and "Opening…" go once what they wait for has come.
#[tokio::test]
async fn a_message_of_waiting_goes_once_it_is_done() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    press(&mut app, "r");
    assert!(screen(&mut app, 150, 30).contains("Refreshing…"));
    // The epic of ACME-9 off the board: `gp` waits for it to be read.
    let epic = IssueKey::parse("ACME-1");
    let mut snapshot = load_board(&fake, None).await.unwrap();
    snapshot.issues.retain(|i| i.key != epic);
    app.on_event(Event::BoardLoaded { snapshot: snapshot.clone(), fresh: true, request: 1 });
    assert!(!screen(&mut app, 150, 30).contains("Refreshing…"));

    assert_eq!(selected(&app), "ACME-9");
    press(&mut app, "gp");
    assert!(screen(&mut app, 150, 30).contains("Opening ACME-1…"));
    let issue = fake.issue(&epic).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    assert!(!screen(&mut app, 150, 30).contains("Opening ACME-1…"));

    press(&mut app, "q");
    press(&mut app, "r");
    app.on_event(Event::Failed {
        what: "renaming".into(),
        error: kolum_domain::DomainError::Transport("down".into()),
    });
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    assert!(screen(&mut app, 150, 30).contains("down"), "a message said since stays");
}

#[tokio::test]
async fn empty_columns_can_be_hidden() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-29<CR>");
    assert!(screen(&mut app, 150, 30).contains("No cards"));
    app.take_effects();
    press(&mut app, "ze");
    let saved = kolum::config::UiState {
        hide_empty_columns: true,
        swimlanes: kolum::config::Swimlanes::None,
        applied_filter: Some("ACME-29".into()),
    };
    assert_eq!(app.take_effects(), [Effect::SaveState(saved)], "kept for the next run");
    let shown = screen(&mut app, 150, 30);
    assert!(!shown.contains("No cards") && shown.contains("IN REVIEW"), "{shown}");
    assert_eq!(selected(&app), "ACME-29");
}

#[tokio::test]
async fn half_pages_move_by_what_is_on_screen() {
    let mut app = loaded().await;
    press(&mut app, "ll");
    screen(&mut app, 150, 36); // 5 cards a column fit: a half page is 2
    press(&mut app, "<C-d>");
    assert_eq!(selected(&app), "ACME-11");
    press(&mut app, "<C-u>");
    assert_eq!(selected(&app), "ACME-5");
}

#[tokio::test]
async fn the_board_says_it_is_loading() {
    let mut app = App::new(settings(), Arc::new(|| {}));
    assert!(screen(&mut app, 80, 20).contains("Loading the board…"));
}

#[tokio::test]
async fn the_command_line_edits_like_readline() {
    let mut app = loaded().await;
    press(&mut app, ":theme gruvbx<Left><Left><Right>o<Right><CR>");
    assert_eq!(app.theme(), &kolum::theme::Theme::builtin("gruvbox").unwrap());
}

#[tokio::test]
async fn theme_files_join_the_theme_picker() {
    let dir = std::env::temp_dir().join(format!("kolum-screens-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("zebra.toml"), "base = \"light\"\naccent = \"#123456\"\n").unwrap();
    std::fs::write(dir.join("dark.toml"), "base = \"light\"\n").unwrap();
    let mut settings = settings();
    settings.themes_dir = Some(dir.clone());
    let mut app = loaded_with(settings).await;
    press(&mut app, "<Space>t");
    settle(&mut app);
    let shown = screen(&mut app, 120, 40);
    assert_eq!(
        shown.matches("dark").count(),
        1,
        "a file named like a built-in is not listed twice"
    );
    press(&mut app, "zebra");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert_eq!(
        app.theme().accent,
        ratatui::style::Color::Rgb(0x12, 0x34, 0x56),
        "confirmed, not just previewed"
    );
    assert!(!screen(&mut app, 120, 40).contains(" Themes "));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Runs whatever falls due by `at`: a debounced search, a key timeout.
fn wait_until(app: &mut App, at: Instant) {
    app.on_timeout(at);
}

fn searches(effects: Vec<Effect>) -> Vec<(u64, kolum_domain::Query)> {
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::Send(Command::Search { id, query }) => Some((id, query)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_remote_search_waits_for_typing_to_pause_and_drops_stale_replies() {
    use kolum_domain::{Filter, IssueSearch, Query, UserSel};
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "<Space>F");
    let due = app.deadline().expect("going remote searches straight away");
    wait_until(&mut app, due);
    assert_eq!(searches(app.take_effects()), [(1, Query::Filter(Filter::default()))]);
    assert!(screen(&mut app, 150, 40).contains("searching…"), "searching");

    let typed = Instant::now();
    press(&mut app, "@me");
    wait_until(&mut app, typed + std::time::Duration::from_millis(150));
    assert!(searches(app.take_effects()).is_empty(), "still typing");
    wait_until(&mut app, typed + std::time::Duration::from_millis(300));
    let mine = Query::Filter(Filter { assignees: vec![UserSel::Me], ..Filter::default() });
    assert_eq!(searches(app.take_effects()), [(2, mine.clone())]);

    let fake = FakeProvider::new();
    let everything = fake.search(&Query::Filter(Filter::default()), None).await.unwrap().items;
    app.on_event(Event::SearchResults { id: 1, result: Ok(everything) });
    settle(&mut app);
    assert!(!screen(&mut app, 150, 40).contains("ACME-9 "), "the reply to search 1 came too late");
    let found = fake.search(&mine, None).await.unwrap().items;
    app.on_event(Event::SearchResults { id: 2, result: Ok(found) });
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("ACME-5 Login") && shown.contains("[remote]"), "{shown}");
    assert!(!shown.contains("ACME-9 "), "only what the provider answered");

    app.on_event(Event::SearchResults {
        id: 2,
        result: Err(kolum_domain::DomainError::Unauthorized("HTTP 401".into())),
    });
    assert!(screen(&mut app, 150, 40).contains("search failed: unauthorized: HTTP 401"));
    press(&mut app, "<C-Space>");
    assert!(screen(&mut app, 150, 40).contains("[local]"), "and back");
    assert_eq!(app.deadline(), None, "nothing pending once local");
}

/// From the first key, not once the debounce is over, and turning until
/// the provider answers.
#[tokio::test]
async fn a_remote_search_shows_it_is_searching() {
    let mut app = loaded().await;
    press(&mut app, "<Space>F");
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    app.take_effects();
    app.on_event(Event::SearchResults { id: 1, result: Ok(vec![]) });
    assert!(!screen(&mut app, 150, 40).contains("searching"), "answered");

    press(&mut app, "login");
    let typed = screen(&mut app, 150, 40);
    assert!(typed.contains("\u{f002} login") && typed.contains("⠋ searching…"), "{typed}");
    let next_frame = app.deadline().unwrap();
    wait_until(&mut app, next_frame);
    assert!(screen(&mut app, 150, 40).contains("⠙ searching…"), "it turns");

    while searches(app.take_effects()).is_empty() {
        let due = app.deadline().unwrap();
        wait_until(&mut app, due);
    }
    app.on_event(Event::SearchResults { id: 2, result: Ok(vec![]) });
    assert!(!screen(&mut app, 150, 40).contains("searching"), "answered");
    assert_eq!(app.deadline(), None, "and still once idle");
}

#[tokio::test]
async fn a_remote_search_for_a_number_asks_for_that_issue_of_the_board() {
    use kolum_domain::{Filter, Query};
    let mut app = loaded().await;
    let typed = Instant::now();
    press(&mut app, "<Space>F12983");
    wait_until(&mut app, typed + std::time::Duration::from_millis(300));
    let wanted = Query::Filter(Filter { text: Some("ACME-12983".into()), ..Filter::default() });
    assert_eq!(searches(app.take_effects()), [(1, wanted)]);
}

/// `E` picks one rich text field; only that one goes to `$EDITOR` and back.
#[tokio::test]
async fn one_field_is_edited_at_a_time() {
    use kolum_domain::{FieldValue, IssueUpdate, RichText};
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    app.take_effects();
    edit_field(&mut app, "accept").await;
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    assert!(text.starts_with("- Tokens refresh before they expire\n"), "{text}");
    assert!(!text.contains("cannot keep"), "nothing flattened here");

    app.on_edited(purpose.clone(), Ok(text.clone()));
    assert!(screen(&mut app, 140, 40).contains("No change"));
    app.on_edited(purpose.clone(), Ok(String::new()));
    assert!(screen(&mut app, 140, 40).contains("Nothing written"));
    app.on_edited(purpose, Ok(text.replacen("refresh", "rotate", 1)));
    let rotate = RichText::from_markdown("- Tokens rotate before they expire");
    let update = IssueUpdate {
        fields: vec![edit(
            "customfield_10030",
            "Acceptance criteria",
            FieldValue::RichText(rotate),
        )],
        ..Default::default()
    };
    let sent = writes(app.take_effects());
    let op = sent[0].0;
    let sent: Vec<_> = sent.into_iter().map(|(_, k, w)| (k, w)).collect();
    assert_eq!(sent, [("ACME-10".to_string(), kolum_app::Write::Update(update))]);
    assert!(screen(&mut app, 140, 40).contains("Tokens rotate before they expire"), "at once");
    let key = IssueKey::parse("ACME-10");
    let error = kolum_domain::DomainError::Conflict("stale".into());
    app.on_event(Event::WriteFailed { op, key: key.clone(), error });
    assert!(app.take_effects().is_empty(), "nothing to read back");
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("Tokens refresh before they expire"), "undone at once: {shown}");

    // A field Jira had to flatten says so before it is overwritten.
    let mut issue = FakeProvider::new().issue(&IssueKey::parse("ACME-10")).await.unwrap();
    for field in &mut issue.fields {
        if let FieldValue::RichText(text) = &mut field.value {
            text.lossy = true;
        }
    }
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    })));
    edit_field(&mut app, "accept").await;
    let Some(Effect::Edit { text, .. }) = app.take_effects().pop() else { panic!() };
    assert!(text.contains("Markdown cannot keep"), "{text}");

    edit_field(&mut app, "description").await;
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    app.on_edited(purpose, Ok(format!("Rewritten\n{text}")));
    let Some((_, _, kolum_app::Write::Update(update))) = writes(app.take_effects()).pop() else {
        panic!()
    };
    assert_eq!((update.title, update.fields), (None, vec![]), "the description alone");
    assert!(update.description.unwrap().plain_text().starts_with("Rewritten"));
}

/// A field set by id, as `E` sends it.
fn edit(id: &str, name: &str, value: kolum_domain::FieldValue) -> kolum_domain::FieldEdit {
    let id = kolum_domain::FieldId::new(id);
    kolum_domain::FieldEdit {
        provider_id: id.clone(),
        id,
        name: Some(name.into()),
        value: Some(value),
    }
}

/// What the provider says the issue lets kolum set, as the service would.
async fn editable(key: &str) -> Event {
    use kolum_domain::IssueWriter;
    let key = IssueKey::parse(key);
    let result = FakeProvider::new().editable_fields(&key).await;
    Event::EditableFields { key, result }
}

/// `E` on the open issue, then the field whose name starts with `field`.
async fn edit_field(app: &mut App, field: &str) {
    press(app, "E");
    app.on_event(editable("ACME-10").await);
    press(app, field);
    settle(app);
    press(app, "<CR>");
    settle(app);
}

fn updates(app: &mut App) -> Vec<kolum_domain::IssueUpdate> {
    writes(app.take_effects())
        .into_iter()
        .filter_map(|(_, _, w)| match w {
            kolum_app::Write::Update(u) => Some(u),
            _ => None,
        })
        .collect()
}

/// Every field the provider lets set, each edited its own way: a choice
/// in a picker, a number or a date on the bottom line.
#[tokio::test]
async fn e_edits_every_field_the_issue_lets_set() {
    use kolum_domain::{FieldId, FieldValue, IssueUpdate, Priority};
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    app.take_effects();
    press(&mut app, "E");
    let asked = app.take_effects();
    assert_eq!(asked, [Effect::Send(Command::EditableFields(IssueKey::parse("ACME-10")))]);
    app.on_event(editable("ACME-10").await);
    settle(&mut app);
    let shown = screen(&mut app, 140, 40);
    for name in ["Edit ACME-10", "Status", "Team", "Story points", "Due date"] {
        assert!(shown.contains(name), "{name}: {shown}");
    }
    press(&mut app, "<Esc><Esc>");

    edit_field(&mut app, "team").await;
    assert!(screen(&mut app, 140, 40).contains("Mobile"), "the options");
    press(&mut app, "mobile");
    settle(&mut app);
    press(&mut app, "<CR>");
    let team = edit("customfield_10020", "Team", FieldValue::Text("Mobile".into()));
    assert_eq!(
        updates(&mut app),
        [IssueUpdate { fields: vec![team.clone()], ..Default::default() }]
    );

    edit_field(&mut app, "story").await;
    assert!(screen(&mut app, 140, 40).contains("Story points: 3"), "the bottom line");
    press(&mut app, "<C-u>5<CR>");
    let points = edit(FieldId::ESTIMATE, "Story points", FieldValue::Number(5.0));
    assert_eq!(updates(&mut app), [IssueUpdate { fields: vec![points], ..Default::default() }]);

    edit_field(&mut app, "due").await;
    press(&mut app, "soon<CR>");
    assert!(screen(&mut app, 140, 40).contains("a date reads YYYY-MM-DD"));
    assert_eq!(updates(&mut app), [], "nothing sent");

    edit_field(&mut app, "priority").await;
    press(&mut app, "lowest");
    settle(&mut app);
    press(&mut app, "<CR>");
    let lowest = Priority { rank: 4, name: "Lowest".into() };
    let lowest = IssueUpdate { priority: Some(lowest), ..Default::default() };
    assert_eq!(updates(&mut app), [lowest]);

    edit_field(&mut app, "summary").await;
    assert!(screen(&mut app, 140, 40).contains("Summary: Search API returns duplicates"));
    press(&mut app, "<C-u><CR>");
    assert!(screen(&mut app, 140, 40).contains("Summary is required"));
    assert_eq!(updates(&mut app), []);

    edit_field(&mut app, "reviewer").await;
    assert!(screen(&mut app, 140, 40).contains("Reviewer of ACME-10"));
    press(&mut app, "ana");
    settle(&mut app);
    press(&mut app, "<CR>");
    let [IssueUpdate { fields, .. }] = &updates(&mut app)[..] else { panic!() };
    let [kolum_domain::FieldEdit { id, value: Some(FieldValue::User(ana)), .. }] = &fields[..]
    else {
        panic!("{fields:?}")
    };
    assert_eq!((id.as_str(), ana.display_name.as_str()), ("customfield_10050", "Ana Silva"));

    edit_field(&mut app, "platforms").await;
    press(&mut app, "<Tab><Tab><CR>");
    let both = FieldValue::Options(vec!["Web".into(), "iOS".into()]);
    let platforms = edit("customfield_10060", "Platforms", both);
    assert_eq!(updates(&mut app), [IssueUpdate { fields: vec![platforms], ..Default::default() }]);

    edit_field(&mut app, "team").await;
    press(&mut app, "none");
    settle(&mut app);
    press(&mut app, "<CR>");
    let emptied = kolum_domain::FieldEdit { value: None, ..team };
    assert_eq!(updates(&mut app), [IssueUpdate { fields: vec![emptied], ..Default::default() }]);

    edit_field(&mut app, "sprint").await;
    let board = kolum_domain::BoardId::new("1");
    assert!(app.take_effects().contains(&Effect::Send(Command::Sprints(board.clone()))));
    let sprints = kolum_domain::BoardSource::sprints(&FakeProvider::new(), &board).await;
    app.on_event(Event::Sprints(sprints));
    settle(&mut app);
    assert!(screen(&mut app, 140, 40).contains("Sprint of ACME-10"));
    press(&mut app, "15");
    settle(&mut app);
    press(&mut app, "<CR>");
    let fifteen = kolum_domain::Sprint { id: "15".into(), name: "Sprint 15".into() };
    let sprint = edit(FieldId::SPRINT, "Sprint", FieldValue::Sprint(fifteen));
    assert_eq!(updates(&mut app), [IssueUpdate { fields: vec![sprint], ..Default::default() }]);
    let error = kolum_domain::DomainError::Transport("kanban".into());
    app.on_event(Event::Sprints(Err(error.clone())));
    assert!(!screen(&mut app, 140, 40).contains("kanban"), "nothing asked for them");
    edit_field(&mut app, "sprint").await;
    app.on_event(Event::Sprints(Err(error)));
    assert!(screen(&mut app, 140, 40).contains("The board's sprints: transport: kanban"));

    press(&mut app, "E");
    let key = IssueKey::parse("ACME-10");
    let error = kolum_domain::DomainError::Transport("timed out".into());
    app.on_event(Event::EditableFields { key, result: Err(error) });
    assert!(screen(&mut app, 140, 40).contains("Reading the fields of ACME-10: transport"));

    edit_field(&mut app, "status").await;
    let asked = Effect::Send(Command::Transitions(IssueKey::parse("ACME-10")));
    assert!(app.take_effects().contains(&asked), "the transitions, as t asks");
}

/// A field set with `E` shows at once, before the provider answers: a
/// field the issue holds as a member (the due date), set then emptied,
/// and a custom field the issue had nothing in yet.
#[tokio::test]
async fn a_field_set_with_e_shows_at_once() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    let due_line = |app: &mut App| {
        let shown = screen(app, 140, 40);
        let lines: Vec<&str> = shown.lines().collect();
        let at = lines.iter().position(|l| l.contains("Due date")).expect("a due date line");
        lines[at + 1].to_string()
    };
    assert!(!due_line(&mut app).contains("2026-12-01"));

    edit_field(&mut app, "due").await;
    press(&mut app, "2026-12-01<CR>");
    assert!(due_line(&mut app).contains("2026-12-01"), "set: {}", due_line(&mut app));

    edit_field(&mut app, "due").await;
    assert!(screen(&mut app, 140, 40).contains("Due date: 2026-12-01"), "the value to edit");
    press(&mut app, "<C-u><CR>");
    assert!(due_line(&mut app).contains("None"), "emptied: {}", due_line(&mut app));

    assert!(!screen(&mut app, 140, 60).contains("Reviewer"), "empty, so not shown");
    edit_field(&mut app, "reviewer").await;
    press(&mut app, "ana");
    settle(&mut app);
    press(&mut app, "<CR>");
    let shown = screen(&mut app, 140, 60);
    assert!(!shown.contains("customfield_10050"), "by its name: {shown}");
    let lines: Vec<&str> = shown.lines().collect();
    let at = lines.iter().position(|l| l.contains("Reviewer"));
    let at = at.unwrap_or_else(|| panic!("{shown}"));
    assert!(lines[at + 1].contains("Ana Silva"), "{shown}");
}

/// The line under a label in the detail's right-hand column.
fn detail_value(app: &mut App, label: &str) -> String {
    let shown = screen(app, 140, 60);
    let lines: Vec<&str> = shown.lines().collect();
    let at = lines.iter().position(|l| l.contains(&format!("│{label} ")));
    let at = at.unwrap_or_else(|| panic!("{label}: {shown}"));
    lines[at + 1].to_string()
}

/// What `E`'s preview on ACME-10 shows for the field whose name starts so.
async fn preview(app: &mut App, field: &str) -> String {
    press(app, "E");
    app.on_event(editable("ACME-10").await);
    press(app, field);
    settle(app);
    let shown = screen(app, 140, 40);
    press(app, "<Esc><Esc>");
    shown.lines().nth(4).unwrap_or("").rsplit("││").next().unwrap_or("").to_string()
}

/// The sprint and the story points are the issue's own: `E` shows them
/// and sets them at once, with no custom field beside.
#[tokio::test]
async fn e_reads_and_sets_the_sprint_and_the_estimate_of_the_issue() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    let sprint = preview(&mut app, "sprint").await;
    assert!(sprint.starts_with("Sprint 14"), "{sprint:?}");
    let points = preview(&mut app, "story").await;
    assert!(points.starts_with("3 "), "{points:?}");

    edit_field(&mut app, "story").await;
    press(&mut app, "<C-u>5<CR>");
    assert!(
        detail_value(&mut app, "Estimate").contains('5'),
        "{}",
        detail_value(&mut app, "Estimate")
    );
    edit_field(&mut app, "sprint").await;
    let board = kolum_domain::BoardId::new("1");
    let sprints = kolum_domain::BoardSource::sprints(&FakeProvider::new(), &board).await;
    app.on_event(Event::Sprints(sprints));
    press(&mut app, "15");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert!(detail_value(&mut app, "Sprint").contains("Sprint 15"));
    let shown = screen(&mut app, 140, 60);
    assert!(!shown.contains("customfield_") && !shown.contains("Story points"), "{shown}");
}

/// A parent set by key shows whole when the board has that issue; one it
/// does not have waits for the read-back rather than show a blank.
#[tokio::test]
async fn a_parent_set_with_e_shows_the_issue_the_board_knows() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    assert!(detail_value(&mut app, "Parent").contains("None"));
    edit_field(&mut app, "parent").await;
    press(&mut app, "ACME-1<CR>");
    assert!(detail_value(&mut app, "Parent").contains("None"), "not on the board: as it was");
    edit_field(&mut app, "parent").await;
    press(&mut app, "<C-u>acme-13<CR>");
    let parent = detail_value(&mut app, "Parent");
    assert!(parent.contains("◆ Webhooks for invoice events"), "{parent}");
}

/// A provider that cannot list its fields still lets `E` edit the
/// description and the status.
#[tokio::test]
async fn e_falls_back_to_the_description_and_the_status() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>E");
    let key = IssueKey::parse("ACME-10");
    let unsupported =
        kolum_domain::DomainError::Unsupported(kolum_domain::Capability::CustomFields);
    app.on_event(Event::EditableFields { key, result: Err(unsupported) });
    settle(&mut app);
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("Status") && shown.contains("Description"), "{shown}");
    assert!(!shown.contains("Due date"), "only what every provider has");
}

/// The board keeps up with Jira by itself: what changed, every `sync_secs`;
/// and 5 s after a change of yours, once Jira automations have run on it.
/// Each board request under the next number.
#[tokio::test]
async fn the_board_syncs_by_itself_and_soon_after_a_change() {
    use std::time::Duration;
    // The board as it was asked for: the provider's first here.
    let sync = |n| Effect::Send(Command::SyncBoard(None, n));
    assert_eq!(loaded().await.deadline(), None, "sync_secs = 0: none on its own");

    let mut settings = settings();
    settings.ui.sync_secs = 30;
    let start = Instant::now();
    let mut app = loaded_with(settings).await;
    let due = app.deadline().expect("the next sync");
    assert!(due >= start + Duration::from_secs(29), "in 30 s");
    wait_until(&mut app, due);
    assert_eq!(app.take_effects(), [sync(2)]);

    press(&mut app, "<Space>A"); // assign the card to me: on its way
    let (op, key, _) = writes(app.take_effects()).remove(0);
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    assert!(app.take_effects().contains(&sync(3)), "the write on its way shows over it");
    let saved = Instant::now();
    app.on_event(Event::Written { op, key: IssueKey::parse(&key), issue: None });
    let due = app.deadline().unwrap();
    assert!(due <= saved + Duration::from_secs(6), "soon after Jira has it");
    wait_until(&mut app, due);
    assert!(app.take_effects().contains(&sync(4)));

    press(&mut app, ":board 7<CR>");
    app.on_event(Event::Written { op: 99, key: IssueKey::parse("ACME-5"), issue: None });
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    let seven = Effect::Send(Command::SyncBoard(Some(kolum_domain::BoardId::new("7")), 6));
    assert!(app.take_effects().contains(&seven), "the board asked for since");
}

#[tokio::test]
async fn the_boards_picker_opens_another_board() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "<Space>b");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadBoards)]);
    let boards = kolum_domain::BoardSource::boards(&FakeProvider::new()).await.unwrap();
    app.on_event(Event::Boards(boards));
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("Acme Web board  ACME  Kanban #1"));
    press(&mut app, "<CR>");
    assert_eq!(
        app.take_effects(),
        [Effect::Send(Command::LoadBoard(Some(kolum_domain::BoardId::new("1")), 2))]
    );
    press(&mut app, ":board 7<CR>");
    assert_eq!(
        app.take_effects(),
        [Effect::Send(Command::LoadBoard(Some(kolum_domain::BoardId::new("7")), 3))]
    );
}

#[tokio::test]
async fn a_cached_board_says_so_until_the_sync_lands() {
    let fake = FakeProvider::new();
    let snapshot = load_board(&fake, None).await.unwrap();
    let mut app = App::new(settings(), Arc::new(|| {}));
    app.on_event(Event::BoardLoaded { snapshot: snapshot.clone(), fresh: false, request: 1 });
    assert!(screen(&mut app, 150, 40).contains("cached, syncing…"));
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    assert!(!screen(&mut app, 150, 40).contains("cached"));
}

#[tokio::test]
async fn pickers_without_a_remote_say_so() {
    let mut app = loaded().await;
    press(&mut app, "<Space>t<C-Space>");
    assert!(screen(&mut app, 150, 40).contains("This picker has no remote search"));
}

/// The transitions the fake has for `key`, as the service would answer.
async fn transitions_event(key: &str) -> Event {
    use kolum_domain::IssueWriter;
    let key = IssueKey::parse(key);
    let result = FakeProvider::new().transitions(&key).await;
    Event::Transitions { key, result }
}

/// What the demo lets one do to each of these issues, as it starts.
async fn actions_event(keys: &[&str]) -> Event {
    use kolum_domain::IssueActions;
    let fake = FakeProvider::new();
    let mut read = vec![];
    for key in keys.iter().map(|k| IssueKey::parse(*k)) {
        let open = fake.actions(&key).await;
        read.push((key, open));
    }
    Event::Actions(read)
}

/// The issues the effects act on, each with what is done to it.
fn acts(app: &mut App) -> Vec<(String, IssueAction)> {
    let act = |(_, key, write)| match write {
        kolum_app::Write::Act(action) => (key, action),
        other => panic!("{other:?}"),
    };
    writes(app.take_effects()).into_iter().map(act).collect()
}

/// The op of the only write sent.
fn op(app: &mut App) -> u64 {
    let sent = writes(app.take_effects());
    assert_eq!(sent.len(), 1, "{sent:?}");
    sent[0].0
}

#[tokio::test]
async fn w_watches_the_card_at_once() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "w");
    let nine = IssueKey::parse("ACME-9");
    assert_eq!(app.take_effects(), [Effect::Send(Command::Actions(vec![nine]))]);
    app.on_event(actions_event(&["ACME-9"]).await);
    assert_eq!(acts(&mut app), [("ACME-9".into(), IssueAction::Watch)], "one way: not asked");
    assert!(screen(&mut app, 120, 30).contains("ACME-9: Watch"));
}

/// Two cards in a row, typed faster than the tracker answers.
#[tokio::test]
async fn the_next_card_watched_does_not_lose_the_one_before() {
    let mut app = loaded().await;
    press(&mut app, "wjw");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9"]).await);
    app.on_event(actions_event(&["ACME-16"]).await);
    let watched: Vec<_> = acts(&mut app).into_iter().map(|(key, _)| key).collect();
    assert_eq!(watched, ["ACME-9", "ACME-16"]);
    app.on_event(actions_event(&["ACME-9"]).await);
    assert!(app.take_effects().is_empty(), "an answer no one waits for");
}

#[tokio::test]
async fn the_menu_of_an_issue() {
    let mut app = loaded().await;
    press(&mut app, "ll<Space>m");
    app.take_effects();
    app.on_event(actions_event(&["ACME-5"]).await);
    settle(&mut app);
    insta::assert_snapshot!(screen(&mut app, 120, 30));
    press(&mut app, "Pin");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert_eq!(acts(&mut app), [("ACME-5".into(), IssueAction::Pin)]);
}

#[tokio::test]
async fn a_range_says_how_many_each_choice_is_open_on() {
    let mut app = loaded().await;
    press(&mut app, "vj<Space>m");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9", "ACME-16"]).await);
    settle(&mut app);
    let shown = screen(&mut app, 120, 30);
    assert!(shown.contains("Actions ACME-9, ACME-16"), "{shown}");
    assert!(shown.contains("Vote (1 of 2)") && !shown.contains("Watch ("), "{shown}");
    press(&mut app, "Vote");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert_eq!(acts(&mut app), [("ACME-16".into(), IssueAction::Vote)], "not on one's own");
}

#[tokio::test]
async fn an_action_open_on_no_card_says_so() {
    let mut app = loaded().await;
    press(&mut app, ":pin<CR>");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9"]).await);
    assert!(app.take_effects().is_empty());
    assert!(screen(&mut app, 120, 30).contains("Pin is not open on ACME-9"));
    press(&mut app, "<Space>m");
    app.on_event(Event::Actions(vec![(IssueKey::parse("ACME-9"), Ok(vec![]))]));
    assert!(screen(&mut app, 120, 30).contains("No action is open on ACME-9"));
}

#[tokio::test]
async fn an_issue_that_cannot_be_read_is_named_and_left_out() {
    let mut app = loaded().await;
    press(&mut app, "vjw");
    app.take_effects();
    let Event::Actions(mut read) = actions_event(&["ACME-9", "ACME-16"]).await else { panic!() };
    read[0].1 = Err(DomainError::NotFound("ACME-9".into()));
    app.on_event(Event::Actions(read));
    assert_eq!(acts(&mut app), [("ACME-16".into(), IssueAction::Watch)]);
    assert!(screen(&mut app, 120, 30).contains("not found: ACME-9"));
}

#[tokio::test]
async fn an_archived_card_leaves_the_board_and_a_refusal_puts_it_back() {
    let mut app = loaded().await;
    press(&mut app, ":archive<CR>");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9"]).await);
    let shown = screen(&mut app, 160, 40);
    assert!(!shown.contains("ACME-9 "), "{shown}");
    assert_eq!(selected(&app), "ACME-16");
    let op = op(&mut app);
    assert_eq!(app.deadline(), None);
    let error = DomainError::Unauthorized("no right to archive".into());
    app.on_event(Event::WriteFailed { op, key: IssueKey::parse("ACME-9"), error });
    assert!(screen(&mut app, 160, 40).contains("ACME-9 "), "back");
    let due = app.deadline().expect("only the tracker knows: a sync");
    assert!(due <= Instant::now() + Duration::from_secs(6));
}

#[tokio::test]
async fn an_archived_issue_stays_open() {
    let mut app = loaded().await;
    press(&mut app, "ll<CR>");
    detail_of(&mut app, "ACME-5").await;
    press(&mut app, ":archive<CR>");
    app.take_effects();
    app.on_event(actions_event(&["ACME-5"]).await);
    let (op, key) = (op(&mut app), IssueKey::parse("ACME-5"));
    app.on_event(Event::Written { op, key: key.clone(), issue: None });
    assert_eq!(app.open_issue(), Some(&key));
    press(&mut app, "<Space>m");
    app.on_event(Event::Actions(vec![(key, Ok(vec![IssueAction::Unarchive]))]));
    settle(&mut app);
    assert!(screen(&mut app, 120, 30).contains("Unarchive"));
}

/// The board's copies do not say who watches: the open issue, read whole,
/// does not forget it for that.
#[tokio::test]
async fn the_open_issue_says_it_is_watched() {
    let mut app = loaded().await;
    press(&mut app, "ll<CR>");
    detail_of(&mut app, "ACME-5").await;
    assert!(!screen(&mut app, 120, 30).contains("watching"));
    let fake = FakeProvider::new();
    let five = IssueKey::parse("ACME-5");
    let mut issue = fake.issue(&five).await.unwrap();
    issue.watched = Some(true);
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    })));
    assert!(screen(&mut app, 120, 30).contains(" ⋅ watching"));
    let snapshot = load_board(&fake, None).await.unwrap();
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    assert!(screen(&mut app, 120, 30).contains(" ⋅ watching"), "the board does not say");
    press(&mut app, "w");
    app.take_effects();
    app.on_event(Event::Actions(vec![(five, Ok(vec![IssueAction::Unwatch]))]));
    assert_eq!(acts(&mut app), [("ACME-5".into(), IssueAction::Unwatch)]);
    assert!(!screen(&mut app, 120, 30).contains(" ⋅ watching"), "at once");
}

/// As `press`, a second later: the box a deletion opens listens by then.
fn later(app: &mut App, keys: &str) {
    for key in parse_keys(keys, Key::char(' ')).unwrap() {
        app.on_key(key, Instant::now() + Duration::from_secs(1));
    }
}

/// The box over these cards, `keys` pressed to ask for it.
async fn deleting(keys: &str, issues: &[&str]) -> App {
    let mut app = loaded().await;
    press(&mut app, keys);
    app.take_effects();
    app.on_event(actions_event(issues).await);
    app
}

fn delete() -> IssueAction {
    IssueAction::Delete { subtasks: vec![] }
}

const ASKED: &str = "This cannot be undone.";

#[tokio::test]
async fn dd_asks_and_y_deletes() {
    let mut app = deleting("dd", &["ACME-9"]).await;
    insta::assert_snapshot!(screen(&mut app, 120, 30));
    assert!(app.take_effects().is_empty(), "nothing sent yet");
    later(&mut app, "y");
    let sent = writes(app.take_effects());
    let [(op, key, write)] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!((key.as_str(), write), ("ACME-9", &kolum_app::Write::Act(delete())));
    let shown = screen(&mut app, 120, 30);
    assert!(!shown.contains(ASKED) && !shown.contains("ACME-9 "), "{shown}");
    assert_eq!(selected(&app), "ACME-16");
    app.on_event(Event::Deleted { op: *op, keys: vec![IssueKey::parse("ACME-9")] });
    assert!(screen(&mut app, 120, 30).contains("ACME-9 deleted"));
    assert!(app.deadline().is_some(), "a sync follows, as after any write");
}

#[tokio::test]
async fn nothing_but_y_deletes() {
    for key in ["n", "<CR>", "q", "<Esc>", "<C-c>"] {
        let mut app = deleting("dd", &["ACME-9"]).await;
        later(&mut app, key);
        let shown = screen(&mut app, 120, 30);
        assert!(!shown.contains(ASKED) && shown.contains("Nothing deleted"), "{key}: {shown}");
        assert!(app.take_effects().is_empty() && !app.quit, "{key}");
    }
    for key in ["x", "j", "<Space>", ":", "?"] {
        let mut app = deleting("dd", &["ACME-9"]).await;
        later(&mut app, key);
        app.on_paste("y", Instant::now() + Duration::from_secs(1));
        assert!(screen(&mut app, 120, 30).contains(ASKED), "{key}");
        assert!(app.take_effects().is_empty() && selected(&app) == "ACME-9", "{key}");
    }
}

#[tokio::test]
async fn keys_typed_ahead_never_confirm() {
    let mut app = deleting("ddyy", &["ACME-9"]).await;
    let shown = screen(&mut app, 120, 30);
    assert!(!shown.contains(ASKED), "{shown}");
    assert!(shown.contains("Delete cancelled: a key came before the answer"), "{shown}");
    assert!(app.take_effects().is_empty());

    let mut app = loaded().await;
    press(&mut app, "dd");
    app.take_effects();
    app.on_paste("y", Instant::now());
    app.take_effects();
    app.on_event(actions_event(&["ACME-9"]).await);
    assert!(!screen(&mut app, 120, 30).contains(ASKED), "a paste is typing too");

    let mut app = deleting("dd", &["ACME-9"]).await;
    press(&mut app, "yy");
    assert!(screen(&mut app, 120, 30).contains(ASKED), "too soon to have been read");
    assert!(app.take_effects().is_empty());
    later(&mut app, "n");
    assert!(!screen(&mut app, 120, 30).contains(ASKED));
}

#[tokio::test]
async fn delete_from_the_menu_asks_too() {
    let mut app = deleting("<Space>m", &["ACME-9"]).await;
    settle(&mut app);
    press(&mut app, "Delete");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert!(app.take_effects().is_empty(), "asked first");
    let shown = screen(&mut app, 120, 30);
    assert!(shown.contains("Delete ACME-9?") && shown.contains(ASKED), "{shown}");
    later(&mut app, "y");
    assert_eq!(acts(&mut app), [("ACME-9".into(), delete())]);
}

#[tokio::test]
async fn an_issue_that_cannot_be_deleted_says_so() {
    let mut app = loaded().await;
    app.on_paste("ACME-8", Instant::now());
    press(&mut app, "dd");
    app.take_effects();
    app.on_event(actions_event(&["ACME-8"]).await);
    let shown = screen(&mut app, 120, 30);
    assert!(shown.contains("Delete is not open on ACME-8") && !shown.contains(ASKED), "{shown}");
}

#[tokio::test]
async fn a_deleted_issue_closes_with_its_subtasks_and_is_read_no_more() {
    let mut app = loaded().await;
    press(&mut app, "ll<CR>");
    detail_of(&mut app, "ACME-5").await;
    let five = IssueKey::parse("ACME-5");
    assert_eq!(app.open_issue(), Some(&five));
    let keys = vec![five.clone(), IssueKey::parse("ACME-21")];
    let gone = || Event::Deleted { op: 9, keys: keys.clone() };
    app.on_event(gone());
    assert_eq!(app.open_issue(), None);
    let shown = screen(&mut app, 160, 40);
    assert!(shown.contains("ACME-5 and 1 sub-task deleted"), "{shown}");
    assert!(!shown.contains("ACME-5 ■") && !shown.contains("ACME-21 "), "{shown}");
    app.take_effects();
    app.on_paste("ACME-5", Instant::now());
    assert_eq!(app.open_issue(), None, "nothing left of it in memory");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(five.clone()))]);
    // Gone while it was being read: no answer comes, so nothing waits.
    app.on_event(gone());
    detail_of(&mut app, "ACME-5").await;
    assert_eq!(app.open_issue(), None);
}

/// Closed at `y`, not when the tracker answers: a key pressed meanwhile is
/// not taken by another screen than the one it was meant for.
#[tokio::test]
async fn the_open_issue_closes_as_soon_as_its_deletion_is_confirmed() {
    let mut app = loaded().await;
    press(&mut app, "ll<CR>");
    detail_of(&mut app, "ACME-5").await;
    press(&mut app, "dd");
    app.take_effects();
    app.on_event(actions_event(&["ACME-5"]).await);
    assert_eq!(app.open_issue(), Some(&IssueKey::parse("ACME-5")), "asked over it");
    later(&mut app, "y");
    assert_eq!(app.open_issue(), None);
    assert_eq!(acts(&mut app), [("ACME-5".into(), delete())]);
}

/// The save waited on a read, which a deleted issue never answers.
#[tokio::test]
async fn a_save_waiting_on_a_deleted_issue_no_longer_holds_e() {
    let mut app = loaded().await;
    press(&mut app, "<CR>");
    detail_of(&mut app, "ACME-9").await;
    app.take_effects();
    press(&mut app, "e");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    app.on_edited(purpose, Ok(text.replace("An admin switch", "My switch")));
    app.on_event(Event::Deleted { op: 9, keys: vec![IssueKey::parse("ACME-9")] });
    press(&mut app, "e");
    let shown = screen(&mut app, 120, 40);
    assert!(!shown.contains("still being saved"), "{shown}");
}

/// The tracker says what is open before it took the first: the second would
/// do the same again instead of undoing it.
#[tokio::test]
async fn the_same_action_again_waits_for_the_first_to_be_taken() {
    let mut app = loaded().await;
    let nine = IssueKey::parse("ACME-9");
    let waits = |app: &mut App| {
        press(app, "w");
        assert!(app.take_effects().is_empty());
        assert!(screen(app, 120, 30).contains("Watch is still being done on ACME-9"));
    };
    let mut answers = vec![];
    for refused in [false, true] {
        press(&mut app, "w");
        assert_eq!(app.take_effects(), [Effect::Send(Command::Actions(vec![nine.clone()]))]);
        waits(&mut app);
        app.on_event(actions_event(&["ACME-9"]).await);
        answers.push(op(&mut app));
        waits(&mut app);
        press(&mut app, ":vote<CR>");
        assert_eq!(app.take_effects().len(), 1, "another action does not wait");
        app.on_event(Event::Actions(vec![(nine.clone(), Ok(vec![]))]));
        let (op, key) = (*answers.last().unwrap(), nine.clone());
        app.on_event(match refused {
            false => Event::Written { op, key, issue: None },
            true => Event::WriteFailed { op, key, error: DomainError::Conflict("no".into()) },
        });
    }
    press(&mut app, "w");
    assert_eq!(app.take_effects().len(), 1, "and neither does it once answered");
}

/// Offline, the sync that follows a refusal fails too.
#[tokio::test]
async fn a_sync_that_fails_after_a_refusal_does_not_hide_it() {
    let mut app = loaded().await;
    press(&mut app, "w");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9"]).await);
    let offline = || DomainError::Transport("offline".into());
    let (op, key) = (op(&mut app), IssueKey::parse("ACME-9"));
    app.on_event(Event::WriteFailed { op, key, error: offline() });
    for _ in 0..3 {
        app.on_event(Event::Failed { what: "loading the board".into(), error: offline() });
    }
    let shown = screen(&mut app, 200, 40);
    assert!(shown.contains("ACME-9: ") && shown.contains("; undone"), "{shown}");
    assert_eq!(shown.matches("loading the board failed").count(), 1, "said once: {shown}");
}

/// A board may be read from an index that lags behind.
#[tokio::test]
async fn a_board_that_still_holds_a_deleted_card_does_not_show_it() {
    let mut app = deleting("dd", &["ACME-9"]).await;
    later(&mut app, "y");
    let op = op(&mut app);
    app.on_event(Event::Deleted { op, keys: vec![IssueKey::parse("ACME-9")] });
    let snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
    for request in [1, 2, 3] {
        app.on_event(Event::BoardLoaded { snapshot: snapshot.clone(), fresh: true, request });
        let shown = screen(&mut app, 160, 40);
        assert!(!shown.contains("■ ACME-9 "), "board {request}: {shown}");
    }
}

/// The tracker answers in any order: what it refused stays on the status
/// line, whatever it takes after.
#[tokio::test]
async fn one_refusal_in_a_range_puts_that_card_back_alone() {
    for refused_first in [false, true] {
        let mut app = deleting("vjdd", &["ACME-9", "ACME-16"]).await;
        assert!(screen(&mut app, 120, 30).contains("Delete 2 issues?"));
        later(&mut app, "y");
        let ops: Vec<u64> = writes(app.take_effects()).into_iter().map(|w| w.0).collect();
        let [nine, sixteen] = ["ACME-9", "ACME-16"].map(IssueKey::parse);
        let error = DomainError::Unauthorized("no right to delete".into());
        let mut answers = [
            Event::Deleted { op: ops[0], keys: vec![nine] },
            Event::WriteFailed { op: ops[1], key: sixteen, error },
        ];
        if refused_first {
            answers.reverse();
        }
        answers.into_iter().for_each(|answer| app.on_event(answer));
        let shown = screen(&mut app, 160, 40);
        assert!(!shown.contains("ACME-9 ") && shown.contains("ACME-16 "), "{shown}");
        assert!(shown.contains("ACME-16: unauthorized: no right to delete"), "{shown}");
    }
}

#[tokio::test]
async fn every_refusal_of_a_range_is_named_until_the_next_key() {
    let mut app = loaded().await;
    press(&mut app, "vjj:archive<CR>");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9", "ACME-16", "ACME-18"]).await);
    let ops: Vec<u64> = writes(app.take_effects()).into_iter().map(|w| w.0).collect();
    for (op, key) in ops.iter().zip(["ACME-9", "ACME-16"]) {
        let error = DomainError::Conflict("no".into());
        app.on_event(Event::WriteFailed { op: *op, key: IssueKey::parse(key), error });
    }
    app.on_event(Event::Written { op: ops[2], key: IssueKey::parse("ACME-18"), issue: None });
    let shown = screen(&mut app, 160, 40);
    for refused in ["ACME-9: conflict: no", "ACME-16: conflict: no"] {
        assert!(shown.contains(refused), "{refused}: {shown}");
    }
    press(&mut app, "j");
    assert!(!screen(&mut app, 160, 40).contains("conflict"), "read");
}

/// By its name an action shows no menu: what goes along is said once done.
#[tokio::test]
async fn archiving_says_how_many_subtasks_go_along() {
    let mut app = loaded().await;
    press(&mut app, ":archive<CR>");
    app.take_effects();
    let subtasks = ["ACME-16", "ACME-18"].map(IssueKey::parse).into();
    let open = Ok(vec![IssueAction::Archive { subtasks }]);
    app.on_event(Event::Actions(vec![(IssueKey::parse("ACME-9"), open)]));
    let shown = screen(&mut app, 160, 40);
    assert!(shown.contains("ACME-9: Archive (with 2 sub-tasks)"), "{shown}");
}

#[tokio::test]
async fn the_box_fits_a_small_terminal() {
    let mut app = deleting("dd", &["ACME-9"]).await;
    let shown = screen(&mut app, 40, 10);
    assert!(shown.contains("Delete ACME-9?") && shown.contains(ASKED), "{shown}");
    screen(&mut app, 10, 3);
}

/// What was asked for before the box may open under it: the box still has
/// every key.
#[tokio::test]
async fn a_picker_opened_under_the_box_takes_no_key() {
    let mut app = loaded().await;
    press(&mut app, "tdd");
    app.on_event(actions_event(&["ACME-9"]).await);
    app.on_event(transitions_event("ACME-9").await);
    later(&mut app, "x");
    later(&mut app, "n");
    settle(&mut app);
    let shown = screen(&mut app, 120, 30);
    assert!(shown.contains("Move ACME-9") && shown.contains("5/5"), "nothing typed in: {shown}");
}

/// The box names the keys as they are bound.
#[tokio::test]
async fn the_box_names_the_keys_it_is_given() {
    let config = toml::from_str("[confirm]\n\"y\" = \"none\"\n\"D\" = \"confirm\"").unwrap();
    let (keymap, problems) = Keymap::from_config(&config);
    assert!(problems.is_empty(), "{problems:?}");
    let mut app = loaded_with(Settings { keymap, ..settings() }).await;
    press(&mut app, "dd");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9"]).await);
    assert!(screen(&mut app, 120, 30).contains("D delete · n keep"));
    later(&mut app, "y");
    assert!(app.take_effects().is_empty());
    later(&mut app, "D");
    assert_eq!(acts(&mut app), [("ACME-9".into(), delete())]);
}

#[tokio::test]
async fn an_action_the_provider_does_not_take_says_why() {
    for (settings, why) in [
        (Settings { writable: false, ..settings() }, "read-only"),
        (Settings { actions: false, ..settings() }, "This provider has no such action in kolum"),
    ] {
        let mut app = loaded_with(settings).await;
        app.take_effects();
        press(&mut app, "w");
        assert!(app.take_effects().is_empty(), "{why}");
        assert!(screen(&mut app, 120, 30).contains(why), "{why}");
    }
}

fn writes(effects: Vec<Effect>) -> Vec<(u64, String, kolum_app::Write)> {
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::Send(Command::Write { op, key, write }) => Some((op, key.to_string(), write)),
            _ => None,
        })
        .collect()
}

/// Sideways the board scrolls like a list: from the right edge, going
/// left moves the highlight first; the columns slide only once it would
/// leave the screen.
#[tokio::test]
async fn the_columns_slide_only_when_the_highlight_leaves_the_screen() {
    let mut app = loaded().await;
    let columns = ["BACKLOG", "TO DO", "IN PROGRESS", "IN REVIEW", "DONE"];
    let mut shown = |keys: &str| {
        if !keys.is_empty() {
            press(&mut app, keys);
        }
        let top: String = screen(&mut app, 90, 40).lines().take(3).collect();
        columns.into_iter().filter(|c| top.contains(c)).collect::<Vec<_>>()
    };
    assert_eq!(shown(""), ["BACKLOG", "TO DO", "IN PROGRESS"], "three fit");
    let right = ["IN PROGRESS", "IN REVIEW", "DONE"];
    assert_eq!(shown("$"), right);
    assert_eq!(shown("h"), right, "the highlight moves, not the columns");
    assert_eq!(shown("h"), right, "still on screen");
    assert_eq!(shown("h"), ["TO DO", "IN PROGRESS", "IN REVIEW"], "past the left edge");
    assert_eq!(shown("ll"), ["TO DO", "IN PROGRESS", "IN REVIEW"]);
    assert_eq!(shown("l"), right, "past the right edge");
}

fn column_of(app: &mut App, key: &str) -> usize {
    // The board draws columns left to right; find which one holds the key.
    let shown = screen(app, 150, 60);
    let line = shown.lines().find(|l| l.contains(&format!("{key} "))).unwrap();
    let at = line.find(&format!("{key} ")).unwrap();
    line[..at].chars().count() / 30
}

#[tokio::test]
async fn l_moves_a_card_at_once_and_a_refusal_puts_it_back() {
    let mut app = loaded().await;
    app.take_effects();
    assert_eq!(column_of(&mut app, "ACME-9"), 0);
    press(&mut app, "L");
    assert_eq!(app.take_effects(), [Effect::Send(Command::Transitions(IssueKey::parse("ACME-9")))]);
    app.on_event(transitions_event("ACME-9").await);
    let sent = writes(app.take_effects());
    assert_eq!(sent.len(), 1, "one transition leads to To Do: no question asked");
    assert_eq!(sent[0].2, kolum_app::Write::Transition(kolum_domain::TransitionId::new("to-todo")));
    assert_eq!(column_of(&mut app, "ACME-9"), 1, "moved before the provider answered");
    assert_eq!(selected(&app), "ACME-9", "the highlight follows the card");

    let error = kolum_domain::DomainError::Conflict("workflow changed".into());
    app.on_event(Event::WriteFailed { op: sent[0].0, key: IssueKey::parse("ACME-9"), error });
    assert_eq!(column_of(&mut app, "ACME-9"), 0, "undone");
    assert!(screen(&mut app, 150, 60).contains("ACME-9: conflict: workflow changed; undone"));
}

/// The board as the provider has it now: ACME-9 renamed and moved to Done
/// by a colleague, ACME-11 ranked to the top.
async fn synced_meanwhile() -> kolum_app::BoardSnapshot {
    let mut fresh = load_board(&FakeProvider::new(), None).await.unwrap();
    let done = fresh.issues.iter().find(|i| i.key.as_str() == "ACME-8").unwrap().status.clone();
    let nine = fresh.issues.iter_mut().find(|i| i.key.as_str() == "ACME-9").unwrap();
    nine.title = "Renamed by Ana".into();
    nine.status = done;
    let eleven = fresh.issues.iter().position(|i| i.key.as_str() == "ACME-11").unwrap();
    let eleven = fresh.issues.remove(eleven);
    fresh.issues.insert(0, eleven);
    fresh
}

#[tokio::test]
async fn a_sync_before_the_reply_keeps_the_move_and_a_refusal_keeps_the_sync() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "L");
    app.on_event(transitions_event("ACME-9").await);
    let op = writes(app.take_effects())[0].0;
    app.on_event(Event::BoardLoaded {
        snapshot: synced_meanwhile().await,
        fresh: true,
        request: 1,
    });
    assert_eq!(column_of(&mut app, "ACME-9"), 1, "still where it was put");
    assert!(screen(&mut app, 150, 60).contains("Renamed by Ana"));

    let error = kolum_domain::DomainError::Conflict("workflow changed".into());
    app.on_event(Event::WriteFailed { op, key: IssueKey::parse("ACME-9"), error });
    assert_eq!(column_of(&mut app, "ACME-9"), 4, "where the sync has it: Done");
    assert!(screen(&mut app, 150, 60).contains("Renamed by Ana"), "the colleague's change kept");
}

#[tokio::test]
async fn a_sync_before_the_reply_keeps_the_rank_and_a_refusal_keeps_the_synced_order() {
    let mut app = loaded().await;
    press(&mut app, "ll"); // In Progress: ACME-5, 10, 11…
    app.take_effects();
    press(&mut app, "J");
    let op = writes(app.take_effects())[0].0;
    app.on_event(Event::BoardLoaded {
        snapshot: synced_meanwhile().await,
        fresh: true,
        request: 1,
    });
    assert_eq!(&column_order(&mut app, 2)[..3], ["ACME-11", "ACME-10", "ACME-5"], "both");

    let error = kolum_domain::DomainError::Conflict("Rank is not configured".into());
    app.on_event(Event::WriteFailed { op, key: IssueKey::parse("ACME-5"), error });
    assert_eq!(&column_order(&mut app, 2)[..3], ["ACME-11", "ACME-5", "ACME-10"], "the sync's");
}

/// The provider's copy of an issue read back after a write: a minute
/// newer than the board's.
async fn read_back(
    key: &str,
    change: impl FnOnce(&mut kolum_domain::Issue),
) -> kolum_domain::Issue {
    let mut issue = FakeProvider::new().issue(&IssueKey::parse(key)).await.unwrap();
    change(&mut issue);
    issue.updated += time::Duration::minutes(1);
    issue
}

/// Replies come back out of order: a sync that left before the write's
/// reply, and lands after it, does not undo the write.
#[tokio::test]
async fn a_sync_slower_than_the_write_does_not_undo_it() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "L");
    app.on_event(transitions_event("ACME-9").await);
    let op = writes(app.take_effects())[0].0;
    let todo = load_board(&FakeProvider::new(), None).await.unwrap().issues;
    let todo = todo.iter().find(|i| i.status.name == "To Do").unwrap().status.clone();
    let issue = read_back("ACME-9", |i| i.status = todo).await;
    app.on_event(Event::Written { op, key: issue.key.clone(), issue: Some(Box::new(issue)) });
    let stale = load_board(&FakeProvider::new(), None).await.unwrap();
    app.on_event(Event::BoardLoaded { snapshot: stale, fresh: true, request: 1 });
    assert_eq!(column_of(&mut app, "ACME-9"), 1, "the write's copy is newer");
}

/// A read sent before a write, answered after its reply, does not undo
/// the write on the open issue.
#[tokio::test]
async fn a_read_slower_than_the_write_does_not_undo_it_on_the_open_issue() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    let before = FakeProvider::new().issue(&IssueKey::parse("ACME-10")).await.unwrap();
    press(&mut app, "<Space>A");
    let op = writes(app.take_effects())[0].0;
    let me = FakeProvider::new().me().await.unwrap();
    let issue = read_back("ACME-10", |i| i.assignee = Some(me)).await;
    app.on_event(Event::Written { op, key: issue.key.clone(), issue: Some(Box::new(issue)) });
    let detail = IssueDetail {
        issue: before,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    assert!(detail_value(&mut app, "Assignee").contains("Camille Thibault"));
}

/// An epic, in progress but not a card: what the provider reads back
/// after a write does not put it on the board.
#[tokio::test]
async fn a_write_to_an_issue_off_the_board_leaves_it_off() {
    let mut app = loaded().await;
    let epic = FakeProvider::new().issue(&IssueKey::parse("ACME-1")).await.unwrap();
    let key = epic.key.clone();
    app.on_event(Event::Written { op: 1, key, issue: Some(Box::new(epic)) });
    assert!(!column_order(&mut app, 2).contains(&"ACME-1".to_string()));
}

/// Before the board has arrived, or after it failed, an issue opened from
/// a search is still written to.
#[tokio::test]
async fn writes_reach_the_provider_with_no_board() {
    use kolum::ui::EditPurpose;
    let fake = FakeProvider::new();
    let mut app = App::new(settings(), Arc::new(|| {}));
    app.on_event(Event::Me(fake.me().await.unwrap()));
    let key = IssueKey::parse("ACME-9");
    press(&mut app, "<Space>F");
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    let issue = fake.issue(&key).await.unwrap();
    app.on_event(Event::SearchResults { id: 1, result: Ok(vec![issue.clone()]) });
    settle(&mut app);
    press(&mut app, "<CR>");
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    assert_eq!(app.open_issue(), Some(&key));
    app.take_effects();

    press(&mut app, "<Space>A");
    let me = kolum_app::Write::Assign(Some(kolum_domain::UserId::new("u-camille")));
    assert_eq!(writes(app.take_effects()).pop().map(|w| w.2), Some(me));
    press(&mut app, "t");
    app.on_event(transitions_event("ACME-9").await);
    settle(&mut app);
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects()).pop().map(|w| w.2);
    assert!(matches!(sent, Some(kolum_app::Write::Transition(_))), "{sent:?}");
    app.on_edited(EditPurpose::Comment(key), Ok("Looks good".into()));
    let sent = writes(app.take_effects()).pop().map(|w| w.2);
    assert!(matches!(sent, Some(kolum_app::Write::Comment(_))), "{sent:?}");
}

/// A field set at once on the open issue goes again when the provider
/// refuses it, without waiting for a read.
#[tokio::test]
async fn a_refused_field_leaves_the_detail_at_once() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    edit_field(&mut app, "reviewer").await;
    press(&mut app, "ana");
    settle(&mut app);
    press(&mut app, "<CR>");
    let op = writes(app.take_effects())[0].0;
    assert!(screen(&mut app, 140, 60).contains("Reviewer"), "shown at once");
    let error = kolum_domain::DomainError::Conflict("stale".into());
    app.on_event(Event::WriteFailed { op, key: IssueKey::parse("ACME-10"), error });
    assert!(!screen(&mut app, 140, 60).contains("Reviewer"), "gone with the refusal");
}

#[tokio::test]
async fn a_move_into_a_column_of_two_statuses_asks_which() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "jL"); // ACME-16 is in the Backlog; To Do first
    app.on_event(transitions_event("ACME-16").await);
    let first = writes(app.take_effects());
    app.on_event(Event::Written { op: first[0].0, key: IssueKey::parse("ACME-16"), issue: None });
    press(&mut app, "L");
    app.on_event(transitions_event("ACME-16").await);
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(
        shown.contains("Move ACME-16")
            && shown.contains("In Progress")
            && shown.contains("Blocked"),
        "{shown}"
    );
    press(&mut app, "<C-n><CR>");
    let sent = writes(app.take_effects());
    assert_eq!(
        sent[0].2,
        kolum_app::Write::Transition(kolum_domain::TransitionId::new("to-blocked"))
    );
}

#[tokio::test]
async fn transitions_that_cannot_be_done_here_say_why() {
    let mut app = loaded().await;
    press(&mut app, "H");
    assert!(screen(&mut app, 120, 30).contains("No column that way"));
    app.take_effects();
    press(&mut app, "t");
    let mut required = transitions_event("ACME-9").await;
    if let Event::Transitions { result: Ok(ts), .. } = &mut required {
        ts.truncate(1);
        ts[0].required_fields = vec![kolum_domain::FieldId::new("resolution")];
    }
    app.on_event(required);
    settle(&mut app);
    press(&mut app, "<CR>");
    assert!(writes(app.take_effects()).is_empty());
    assert!(
        screen(&mut app, 150, 30).contains("asks for resolution: press o to do it in the browser")
    );

    press(&mut app, "L");
    app.on_event(Event::Transitions { key: IssueKey::parse("ACME-9"), result: Ok(vec![]) });
    assert!(screen(&mut app, 150, 30).contains("No transition takes ACME-9 to To Do from here"));
    press(&mut app, "t");
    app.on_event(Event::Transitions { key: IssueKey::parse("ACME-1"), result: Ok(vec![]) });
    assert!(
        !screen(&mut app, 150, 30).contains("No transition"),
        "a reply for another issue is ignored"
    );
}

/// Picked while a colleague moved the card there: nothing is sent, and
/// nothing claims a move.
#[tokio::test]
async fn a_transition_to_where_the_card_already_is_sends_nothing() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "t");
    let mut to_done = transitions_event("ACME-9").await;
    if let Event::Transitions { result: Ok(ts), .. } = &mut to_done {
        ts.retain(|t| t.to.name == "Done");
    }
    app.on_event(to_done);
    settle(&mut app);
    app.on_event(Event::BoardLoaded {
        snapshot: synced_meanwhile().await,
        fresh: true,
        request: 1,
    });
    press(&mut app, "<CR>");
    assert!(writes(app.take_effects()).is_empty());
    let shown = screen(&mut app, 150, 30);
    assert!(shown.contains("ACME-9 already in Done"), "{shown}");
}

#[tokio::test]
async fn assigning_from_the_picker_and_to_myself() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "<Space>a");
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    let me = shown.find("Camille Thibault (CT)").unwrap();
    assert!(me < shown.find("Ana Silva (AS)").unwrap(), "me first");
    assert!(shown.contains("Unassigned"));
    press(&mut app, "ana");
    settle(&mut app);
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects());
    assert_eq!(sent[0].2, kolum_app::Write::Assign(Some(kolum_domain::UserId::new("u-ana"))));
    press(&mut app, "<Space>A");
    let sent = writes(app.take_effects());
    assert_eq!(sent[0].2, kolum_app::Write::Assign(Some(kolum_domain::UserId::new("u-camille"))));
    assert!(screen(&mut app, 150, 40).contains("Assigned to Camille Thibault"));
}

/// Someone with no card on the board is found by name as it is typed:
/// the picker asks the provider, and keeps only its answer to what is
/// typed now.
#[tokio::test]
async fn the_assign_picker_finds_people_off_the_board() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "<Space>a");
    if let Some(due) = app.deadline() {
        wait_until(&mut app, due);
    }
    assert!(found(app.take_effects()).is_empty(), "nothing typed, nothing asked");
    let typed = Instant::now();
    press(&mut app, "nico");
    wait_until(&mut app, typed + std::time::Duration::from_millis(300));
    assert_eq!(found(app.take_effects()), ["nico"]);
    settle(&mut app);
    let nicolas = kolum_domain::User {
        id: kolum_domain::UserId::new("u-nicolas"),
        display_name: "Nicolas Philippe".into(),
        avatar_url: None,
    };
    let answer = |name: &str| Event::Users { name: name.into(), result: Ok(vec![nicolas.clone()]) };

    app.on_event(answer("nic"));
    settle(&mut app);
    assert!(!screen(&mut app, 150, 40).contains("Nicolas Philippe"), "the answer to another query");

    app.on_event(answer("nico"));
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("Nicolas Philippe (NP)") && shown.contains("[remote]"), "{shown}");
    let refused = kolum_domain::DomainError::Unauthorized("HTTP 401".into());
    app.on_event(Event::Users { name: "nico".into(), result: Err(refused) });
    assert!(screen(&mut app, 150, 40).contains("search failed: unauthorized: HTTP 401"));
    press(&mut app, "<C-Space>");
    settle(&mut app);
    let local = screen(&mut app, 150, 40);
    assert!(local.contains("[local]") && !local.contains("Nicolas Philippe"), "{local}");
    press(&mut app, "<C-Space>");
    app.on_event(answer("nico"));
    settle(&mut app);
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects());
    assert_eq!(sent[0].2, kolum_app::Write::Assign(Some(kolum_domain::UserId::new("u-nicolas"))));
}

#[tokio::test]
async fn a_comment_goes_through_the_editor() {
    use kolum::ui::EditPurpose;
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "i");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else {
        panic!("expected the editor")
    };
    assert_eq!(purpose, EditPurpose::Comment(IssueKey::parse("ACME-9")));
    assert!(text.contains("<!-- kolum:") && text.contains("ACME-9"));

    app.on_edited(purpose.clone(), Ok(text.clone()));
    assert!(writes(app.take_effects()).is_empty(), "left empty: cancelled");
    app.on_edited(purpose.clone(), Ok(format!("Looks **good**\n{text}")));
    let sent = writes(app.take_effects());
    assert_eq!(
        sent[0].2,
        kolum_app::Write::Comment(kolum_domain::RichText::from_markdown("Looks **good**"))
    );
    app.on_edited(purpose, Err("vim exited with 1".into()));
    assert!(screen(&mut app, 120, 30).contains("$EDITOR: vim exited with 1"));
}

/// `ACME-5` open, read with these comments.
async fn open_with_comments(comments: Vec<kolum_domain::Comment>) -> App {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    press(&mut app, "/ACME-5<CR><CR>");
    let issue = fake.issue(&IssueKey::parse("ACME-5")).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments,
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    app.take_effects();
    app
}

/// `I`: one's own comment back in `$EDITOR`, then its new body sent; left
/// as it was, nothing is sent.
#[tokio::test]
async fn ones_own_comment_is_edited_through_the_editor() {
    use kolum::ui::EditPurpose;
    let key = IssueKey::parse("ACME-5");
    let fake = FakeProvider::new();
    let comments = fake.comments(&key).await.unwrap();
    let mut app = open_with_comments(comments.clone()).await;
    press(&mut app, "I");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else {
        panic!("expected the editor: the one comment of mine")
    };
    let mine = comments.iter().find(|c| c.author.id.as_str() == "u-camille").unwrap();
    let EditPurpose::EditComment { id, .. } = &purpose else { panic!("{purpose:?}") };
    assert_eq!(id, &mine.id);
    assert!(text.starts_with("Raising the TTL to 120 s fixes it"), "{text}");

    app.on_edited(purpose.clone(), Ok(text.clone()));
    assert!(writes(app.take_effects()).is_empty(), "unchanged: nothing sent");
    assert!(screen(&mut app, 120, 30).contains("left as it was"));
    app.on_edited(purpose.clone(), Ok(String::new()));
    assert!(writes(app.take_effects()).is_empty(), "emptied: nothing sent");
    let help = &text[text.find("<!-- kolum:").unwrap()..];
    app.on_edited(purpose, Ok(format!("Raising it to **120 s**\n\n{help}")));
    let sent = writes(app.take_effects());
    let body = "Raising it to **120 s**".to_string();
    assert_eq!(sent[0].2, kolum_app::Write::EditComment { id: mine.id.clone(), body });
}

/// A comment kept as Markdown (GitHub) is edited as written: what the
/// detail cannot show, HTML or a task box, goes back untouched.
#[tokio::test]
async fn a_comment_kept_as_markdown_is_edited_as_written() {
    let key = IssueKey::parse("ACME-5");
    let comments = FakeProvider::new().comments(&key).await.unwrap();
    let mut mine = comments.iter().find(|c| c.author.id.as_str() == "u-camille").unwrap().clone();
    let written = "Raising the TTL\n<details>log</details>\n- [ ] retry";
    mine.source = Some(written.into());
    let mut app = open_with_comments(vec![mine.clone()]).await;
    press(&mut app, "I");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    assert!(text.starts_with(written), "{text}");
    assert!(!text.contains("cannot keep"), "nothing flattened: no warning");
    let edited = written.replace("TTL", "TTL to 120 s");
    app.on_edited(purpose, Ok(edited.clone()));
    let sent = writes(app.take_effects());
    assert_eq!(sent[0].2, kolum_app::Write::EditComment { id: mine.id, body: edited });
}

/// `I` before the issue is read says so; a comment Markdown flattens
/// warns of it.
#[tokio::test]
async fn editing_waits_for_the_read_and_warns_of_a_flattened_comment() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-5<CR><CR>");
    app.take_effects();
    press(&mut app, "I");
    assert!(screen(&mut app, 120, 30).contains("ACME-5 is still being read"));

    let key = IssueKey::parse("ACME-5");
    let comments = FakeProvider::new().comments(&key).await.unwrap();
    let mut mine = comments.iter().find(|c| c.author.id.as_str() == "u-camille").unwrap().clone();
    mine.body.lossy = true;
    let mut app = open_with_comments(vec![mine]).await;
    press(&mut app, "I");
    let Some(Effect::Edit { text, .. }) = app.take_effects().pop() else { panic!() };
    assert!(text.contains("Markdown cannot keep"), "{text}");
}

/// With several of one's own comments, a reply in a thread among them,
/// `I` asks which; with none, it says so.
#[tokio::test]
async fn one_of_several_own_comments_is_picked_and_none_is_said() {
    use kolum::ui::EditPurpose;
    let key = IssueKey::parse("ACME-5");
    let mut comments = FakeProvider::new().comments(&key).await.unwrap();
    let mine = comments.iter().find(|c| c.author.id.as_str() == "u-camille").unwrap().clone();
    let reply = kolum_domain::Comment {
        id: "r1".into(),
        body: kolum_domain::RichText::from_markdown("Swapped the lock order"),
        ..mine.clone()
    };
    let thread = kolum_domain::Thread { on: None, resolved: false, replies: vec![reply] };
    comments[0].thread = Some(thread);
    let mut app = open_with_comments(comments.clone()).await;
    press(&mut app, "I");
    settle(&mut app);
    let picker = screen(&mut app, 120, 30);
    assert!(
        picker.contains("Swapped the lock order") && picker.contains("Raising the TTL"),
        "{picker}"
    );
    press(&mut app, "swapped");
    settle(&mut app);
    press(&mut app, "<CR>");
    let Some(Effect::Edit { purpose: EditPurpose::EditComment { id, .. }, .. }) =
        app.take_effects().pop()
    else {
        panic!("expected the editor")
    };
    assert_eq!(id, "r1");

    let theirs: Vec<_> = comments
        .into_iter()
        .filter(|c| c.id != mine.id)
        .map(|c| kolum_domain::Comment { thread: None, ..c })
        .collect();
    let mut app = open_with_comments(theirs).await;
    press(&mut app, "I");
    assert!(app.take_effects().is_empty());
    assert!(screen(&mut app, 120, 30).contains("No comment of yours on ACME-5"));
}

/// The users the fake finds for `name`, as the service hands them back.
async fn users(name: &str) -> Event {
    Event::Users { name: name.into(), result: FakeProvider::new().find_users(name).await }
}

fn found(effects: Vec<Effect>) -> Vec<String> {
    effects
        .into_iter()
        .filter_map(|e| match e {
            Effect::Send(Command::FindUsers(name)) => Some(name),
            _ => None,
        })
        .collect()
}

fn mention(id: &str, name: &str) -> kolum_domain::rich_text::Inline {
    kolum_domain::rich_text::Inline::Mention {
        id: Some(kolum_domain::UserId::new(id)),
        name: name.into(),
    }
}

/// A comment's `@name`: the one person named so, the one picked among
/// several, or, found for no one, the text as written.
#[tokio::test]
async fn an_at_name_in_a_comment_becomes_a_mention_of_whoever_it_names() {
    use kolum_domain::rich_text::{Block, Inline};
    let mut app = loaded().await;
    app.take_effects();
    let key = IssueKey::parse("ACME-9");
    let text = "Thanks @\"ana silva\", @ma and @nobody";
    app.on_edited(EditPurpose::Comment(key), Ok(text.into()));
    assert_eq!(found(app.take_effects()), ["ana silva"], "nothing sent yet");

    app.on_event(users("ana silva").await);
    assert_eq!(found(app.take_effects()), ["ma"]);
    app.on_event(users("ma").await);
    settle(&mut app);
    let picker = screen(&mut app, 120, 30);
    assert!(picker.contains("Chloé Martin") && picker.contains("Emma Johansson"), "{picker}");
    press(&mut app, "emma");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert_eq!(found(app.take_effects()), ["nobody"]);
    app.on_event(users("nobody").await);

    let sent = writes(app.take_effects());
    assert_eq!(sent.len(), 1);
    let kolum_app::Write::Comment(text) = &sent[0].2 else { panic!("{sent:?}") };
    let runs = vec![
        Inline::text("Thanks "),
        mention("u-ana", "Ana Silva"),
        Inline::text(", "),
        mention("u-emma", "Emma Johansson"),
        Inline::text(" and @nobody"),
    ];
    assert_eq!(text.blocks, [Block::Paragraph(runs)]);
    assert!(screen(&mut app, 120, 30).contains("@nobody left as text"));
}

/// Esc in the picker, or a search that fails, leaves the name as text and
/// the comment still goes.
#[tokio::test]
async fn a_mention_left_unpicked_or_unfound_goes_as_text() {
    let mut app = loaded().await;
    app.take_effects();
    let key = IssueKey::parse("ACME-9");
    app.on_edited(EditPurpose::Comment(key), Ok("@ma and @ana".into()));
    assert_eq!(found(app.take_effects()), ["ma"]);
    app.on_event(users("ma").await);
    settle(&mut app);
    press(&mut app, "<Esc><Esc>");
    assert_eq!(found(app.take_effects()), ["ana"]);
    let error = kolum_domain::DomainError::Transport("offline".into());
    app.on_event(Event::Users { name: "ana".into(), result: Err(error) });
    let sent = writes(app.take_effects());
    let text = kolum_domain::RichText::from_markdown("@ma and @ana");
    assert_eq!(sent[0].2, kolum_app::Write::Comment(text));
    assert!(screen(&mut app, 120, 30).contains("@ma, @ana left as text"));
}

/// Found for one person not called that, a name is asked rather than
/// taken: a wrong guess would notify someone else.
#[tokio::test]
async fn a_name_only_like_the_one_found_is_asked() {
    let mut app = loaded().await;
    app.take_effects();
    app.on_edited(EditPurpose::Comment(IssueKey::parse("ACME-9")), Ok("hi @ana".into()));
    app.take_effects();
    app.on_event(users("ana").await);
    assert!(writes(app.take_effects()).is_empty(), "not sent before the choice");
    settle(&mut app);
    assert!(screen(&mut app, 120, 30).contains("Who is @ana?"));
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects());
    let kolum_app::Write::Comment(text) = &sent[0].2 else { panic!("{sent:?}") };
    let runs = vec![kolum_domain::rich_text::Inline::text("hi "), mention("u-ana", "Ana Silva")];
    assert_eq!(text.blocks, [kolum_domain::rich_text::Block::Paragraph(runs)]);
}

/// Where the provider reads `@name` itself (GitHub), it goes as written.
#[tokio::test]
async fn without_mentions_an_at_name_goes_as_written() {
    let mut app = loaded_with(Settings { mentions: false, ..settings() }).await;
    app.take_effects();
    app.on_edited(EditPurpose::Comment(IssueKey::parse("ACME-9")), Ok("hi @ana".into()));
    let sent = writes(app.take_effects());
    let text = kolum_domain::RichText::from_markdown("hi @ana");
    assert_eq!(sent[0].2, kolum_app::Write::Comment(text));
}

#[tokio::test]
async fn editing_sends_only_what_changed() {
    use kolum::ui::EditPurpose;
    let mut app = loaded().await;
    press(&mut app, "<CR>");
    app.take_effects();
    // The board's copy is no ground for an edit: the issue is read first.
    press(&mut app, "e");
    let key = IssueKey::parse("ACME-9");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(key.clone()))]);
    assert!(screen(&mut app, 120, 30).contains("Reading ACME-9…"));
    let issue = FakeProvider::new().issue(&key).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    assert!(matches!(&purpose, EditPurpose::Describe { key: k, .. } if *k == key), "{purpose:?}");
    assert!(text.starts_with("# Enforce SSO per organisation\n\nAn admin switch"), "{text}");
    assert!(!screen(&mut app, 120, 30).contains("Reading ACME-9…"));

    app.on_edited(purpose.clone(), Ok(text.clone()));
    assert!(writes(app.take_effects()).is_empty());
    assert!(screen(&mut app, 120, 30).contains("No change"));

    app.on_edited(purpose.clone(), Ok(text.replacen("# Enforce SSO", "# Require SSO", 1)));
    let sent = writes(app.take_effects());
    let kolum_app::Write::Update(update) = &sent[0].2 else { panic!() };
    assert_eq!(update.title.as_deref(), Some("Require SSO per organisation"));
    assert_eq!(update.description, None, "the description did not move");
    assert!(
        screen(&mut app, 120, 30).contains("Require SSO per organisation"),
        "the detail shows it at once"
    );

    // Edited again, from the title as it is now.
    press(&mut app, "e");
    let Some(Effect::Edit { purpose, .. }) = app.take_effects().pop() else { panic!() };
    app.on_edited(purpose, Ok("# Require SSO per organisation\n\nNew *body*".into()));
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(key.clone()))], "read first");
    let issue = FakeProvider::new().issue(&key).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    let sent = writes(app.take_effects());
    let kolum_app::Write::Update(update) = &sent[0].2 else { panic!() };
    assert_eq!(
        (update.title.as_ref(), update.description.as_ref().map(|d| d.plain_text())),
        (None, Some("New body".into()))
    );
}

/// An edit starts from the issue read whole, never from an older read: the
/// board's copy lacks what Markdown cannot hold, or the description itself.
#[tokio::test]
async fn an_edit_starts_from_a_read_as_new_as_the_board() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let key = IssueKey::parse("ACME-9");
    let mut read = fake.issue(&key).await.unwrap();
    read.description = read.description.map(|d| kolum_domain::RichText { lossy: true, ..d });
    let detail = |issue| IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(detail(read.clone()))]));
    app.take_effects();
    press(&mut app, "e");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    assert!(text.contains("An admin switch"), "{text}");
    assert!(text.contains("Markdown cannot keep"), "the loss is said: {text}");

    // The issue changed on Jira since, a comment say: it is read again,
    // and the description, which did not move, is saved.
    let mut snapshot = load_board(&fake, None).await.unwrap();
    let on_board = snapshot.issues.iter_mut().find(|i| i.key == key).unwrap();
    on_board.updated = read.updated + time::Duration::minutes(1);
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    app.on_edited(purpose, Ok(text.replace("An admin switch", "A switch")));
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(key.clone()))], "read again");
    let mut commented = read.clone();
    commented.updated = read.updated + time::Duration::minutes(1);
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(commented))));
    let sent = writes(app.take_effects());
    let kolum_app::Write::Update(update) = &sent[0].2 else { panic!("{sent:?}") };
    let saved = update.description.as_ref().map(|d| d.plain_text()).unwrap_or_default();
    assert!(saved.starts_with("A switch"), "{saved}");
    app.on_event(Event::Written { op: sent[0].0, key, issue: None });
    press(&mut app, "e");
    assert!(
        matches!(app.take_effects().pop(), Some(Effect::Edit { .. })),
        "no read left waiting: the editor opens"
    );
}

/// Someone else rewrote the description since the last sync: the save
/// reads the issue right before writing, and does not write over theirs,
/// nor lose the text; the editor opens again on it, theirs below for
/// reference, and saving that goes through.
#[tokio::test]
async fn a_description_changed_meanwhile_reopens_the_editor_on_the_text() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let key = IssueKey::parse("ACME-9");
    let read = fake.issue(&key).await.unwrap();
    let detail = |issue| IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(detail(read.clone()))]));
    app.take_effects();
    press(&mut app, "e");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };

    let mut theirs = read.clone();
    theirs.description = Some(kolum_domain::RichText::from_markdown("Their rewrite"));
    theirs.updated = read.updated + time::Duration::minutes(1);
    app.on_edited(purpose, Ok(text.replace("An admin switch", "My switch")));
    let read_first = [Effect::Send(Command::LoadIssue(key.clone()))];
    assert_eq!(app.take_effects(), read_first, "read right before writing");
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(theirs.clone()))));
    let effects = app.take_effects();
    assert!(writes(effects.clone()).is_empty(), "not saved over theirs");
    let Some(Effect::Edit { purpose, text }) = effects.into_iter().last() else {
        panic!("the editor again")
    };
    let (mine, below) = text.split_once("<!-- kolum:").unwrap();
    assert!(mine.contains("My switch"), "{mine}");
    assert!(below.contains("Their rewrite"), "{below}");
    assert!(screen(&mut app, 120, 30).contains("changed meanwhile"));

    app.on_edited(purpose, Ok(text));
    assert_eq!(app.take_effects(), read_first);
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(theirs))));
    let sent = writes(app.take_effects());
    let kolum_app::Write::Update(update) = &sent[0].2 else { panic!("{sent:?}") };
    let saved = update.description.as_ref().map(|d| d.plain_text()).unwrap_or_default();
    assert!(saved.contains("My switch") && !saved.contains("Their rewrite"), "{saved}");
}

/// The open issue shows a saved description at once, though the save
/// waited on a read; and while it waits, `e` waits too, rather than
/// dropping the text being saved.
#[tokio::test]
async fn a_saved_description_shows_at_once_and_e_waits_for_the_save() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let key = IssueKey::parse("ACME-9");
    let read = fake.issue(&key).await.unwrap();
    let detail = |issue| IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    press(&mut app, "<CR>");
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(read.clone()))));
    app.take_effects();
    press(&mut app, "e");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    app.on_edited(purpose, Ok(text.replace("An admin switch", "My switch")));
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(key.clone()))]);
    press(&mut app, "e");
    assert!(app.take_effects().is_empty(), "`e` waits for the save");
    assert!(screen(&mut app, 120, 40).contains("ACME-9 is still being saved"));

    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(read))));
    assert_eq!(writes(app.take_effects()).len(), 1);
    let shown = screen(&mut app, 120, 40);
    assert!(shown.contains("My switch"), "{shown}");
}

/// A read that failed leaves nothing waiting on it: a later read of the
/// same issue, for another reason, does not open the editor or the issue;
/// and a description waiting on it to be saved is kept as a draft.
#[tokio::test]
async fn a_failed_read_leaves_nothing_waiting_on_it() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let key = IssueKey::parse("ACME-9");
    let read = fake.issue(&key).await.unwrap();
    let detail = |issue| IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    let failed = |key: &IssueKey| Event::IssueLoadFailed {
        key: key.clone(),
        error: kolum_domain::DomainError::Transport("down".into()),
    };
    app.take_effects();
    press(&mut app, "e");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(key.clone()))]);
    app.on_event(failed(&key));
    assert!(screen(&mut app, 120, 30).contains("loading ACME-9 failed"));
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(read.clone()))));
    assert!(app.take_effects().is_empty(), "no editor out of the blue");

    // The epic of ACME-9 off the board: `gp` waits for it to be read.
    let epic = IssueKey::parse("ACME-1");
    let mut snapshot = load_board(&fake, None).await.unwrap();
    snapshot.issues.retain(|i| i.key != epic);
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    press(&mut app, "gp");
    app.on_event(failed(&epic));
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(fake.issue(&epic).await.unwrap()))));
    assert_eq!(app.open_issue(), None, "not opened out of the blue");

    // A save waits on a read; it fails, offline say: the text is kept as a
    // draft, which the next `e` on the issue opens, not the editor at once.
    press(&mut app, "e");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    app.on_edited(purpose.clone(), Ok(text.replace("An admin switch", "My switch")));
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(key.clone()))]);
    app.on_event(failed(&key));
    assert!(app.take_effects().is_empty(), "no editor over whatever is open");
    assert!(screen(&mut app, 120, 30).contains("kept as a draft"));
    press(&mut app, "e");
    let Some(Effect::Edit { purpose: again, text }) = app.take_effects().pop() else {
        panic!("the draft in the editor")
    };
    assert_eq!(again, purpose, "from where the editing began");
    assert!(text.split("<!-- kolum:").next().unwrap().contains("My switch"), "{text}");
    press(&mut app, "e");
    let Some(Effect::Edit { text, .. }) = app.take_effects().pop() else { panic!() };
    assert!(text.contains("An admin switch"), "the draft opens once: {text}");
}

/// The board's copy has no description on Jira Cloud: the picker's preview
/// takes it from the issue read whole.
#[tokio::test]
async fn the_picker_previews_the_description_read_whole() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let mut snapshot = load_board(&fake, None).await.unwrap();
    for issue in &mut snapshot.issues {
        issue.description = None;
    }
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    let issue = fake.issue(&IssueKey::parse("ACME-10")).await.unwrap();
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(detail)]));
    press(&mut app, "<Space>fACME-10");
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("Offset pagination over a non-unique sort"), "{shown}");
}

#[tokio::test]
async fn a_saved_write_shows_the_providers_version_and_refreshes_the_detail() {
    let mut app = loaded().await;
    press(&mut app, "<CR>");
    app.take_effects();
    let issues = load_board(&FakeProvider::new(), None).await.unwrap().issues;
    let mut issue = issues.into_iter().find(|i| i.key.as_str() == "ACME-9").unwrap();
    issue.title = "As the provider has it".into();
    let key = issue.key.clone();
    app.on_event(Event::Written { op: 9, key: key.clone(), issue: Some(Box::new(issue)) });
    assert!(screen(&mut app, 120, 30).contains("As the provider has it"));
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(key))]);
}

#[tokio::test]
async fn a_read_only_provider_is_told_not_tried() {
    let mut settings = settings();
    settings.writable = false;
    let mut app = loaded_with(settings).await;
    app.take_effects();
    for keys in ["L", "t", "<Space>a", "i", "e"] {
        press(&mut app, keys);
        assert!(app.take_effects().is_empty(), "{keys} sent something");
        assert!(screen(&mut app, 120, 30).contains("read-only"), "{keys}");
    }
}

fn bare(issue: kolum_domain::Issue) -> IssueDetail {
    IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    }
}

/// `e` on the open issue, its read answered, the editor's text changed by
/// `edit`, and the save sent: a title alone at once, a description once
/// the issue is read again. The write's op.
async fn describe(app: &mut App, edit: impl Fn(&str) -> String) -> u64 {
    let key = IssueKey::parse("ACME-9");
    let read = FakeProvider::new().issue(&key).await.unwrap();
    press(app, "e");
    let asked = app.take_effects();
    if asked.contains(&Effect::Send(Command::LoadIssue(key.clone()))) {
        app.on_event(Event::IssueLoaded(std::sync::Arc::new(bare(read.clone()))));
    }
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop().or(asked.last().cloned())
    else {
        panic!("expected the editor")
    };
    app.on_edited(purpose, Ok(edit(&text)));
    let mut sent = writes(app.take_effects());
    if sent.is_empty() {
        app.on_event(Event::IssueLoaded(std::sync::Arc::new(bare(read))));
        sent = writes(app.take_effects());
    }
    sent[0].0
}

/// A refused save is kept against the text its editing began from, not a
/// board copy, which on Jira Cloud has no description.
#[tokio::test]
async fn a_refused_description_keeps_the_text_it_was_edited_from() {
    let mut app = loaded().await;
    press(&mut app, "<CR>");
    app.take_effects();
    let op = describe(&mut app, |t| t.replace("An admin switch", "My switch")).await;
    let mut cloud = load_board(&FakeProvider::new(), None).await.unwrap();
    let nine = cloud.issues.iter_mut().find(|i| i.key.as_str() == "ACME-9").unwrap();
    nine.description = None;
    nine.updated += time::Duration::minutes(1);
    app.on_event(Event::BoardLoaded { snapshot: cloud, fresh: true, request: 1 });
    let error = kolum_domain::DomainError::Conflict("stale".into());
    app.on_event(Event::WriteFailed { op, key: IssueKey::parse("ACME-9"), error });
    press(&mut app, "e");
    let Some(Effect::Edit { purpose: EditPurpose::Describe { from, .. }, text }) =
        app.take_effects().pop()
    else {
        panic!("expected the draft")
    };
    assert!(text.contains("My switch"), "{text}");
    assert!(from.contains("An admin switch"), "the text it was edited from: {from}");
}

/// Two saves of one issue refused, in either order: the draft keeps the
/// title typed in one and the description typed in the other.
#[tokio::test]
async fn two_refused_saves_make_one_draft() {
    for title_first in [true, false] {
        let mut app = loaded().await;
        press(&mut app, "<CR>");
        app.take_effects();
        let title = describe(&mut app, |t| t.replacen("# Enforce SSO", "# Require SSO", 1)).await;
        let body = describe(&mut app, |t| t.replace("An admin switch", "My switch")).await;
        let key = IssueKey::parse("ACME-9");
        let ops = if title_first { [title, body] } else { [body, title] };
        for op in ops {
            let error = kolum_domain::DomainError::Conflict("stale".into());
            app.on_event(Event::WriteFailed { op, key: key.clone(), error });
        }
        press(&mut app, "e");
        let Some(Effect::Edit { purpose: EditPurpose::Describe { from, .. }, text }) =
            app.take_effects().pop()
        else {
            panic!("expected the draft")
        };
        assert!(text.contains("# Require SSO") && text.contains("My switch"), "{text}");
        assert!(from.contains("# Enforce SSO") && from.contains("An admin switch"), "{from}");
    }
}

/// The issue read back after a write is the issue whole: it replaces the
/// open one, description included, over a board copy that has none.
#[tokio::test]
async fn a_read_back_replaces_the_open_issue_whole() {
    let mut app = loaded().await;
    press(&mut app, "<CR>");
    let read = FakeProvider::new().issue(&IssueKey::parse("ACME-9")).await.unwrap();
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(bare(read.clone()))));
    press(&mut app, "<Space>A");
    let op = writes(app.take_effects())[0].0;
    let mut saved = read.clone();
    saved.description = Some(kolum_domain::RichText::from_markdown("Rewritten meanwhile"));
    saved.updated += time::Duration::minutes(1);
    let mut cloud = load_board(&FakeProvider::new(), None).await.unwrap();
    let nine = cloud.issues.iter_mut().find(|i| i.key.as_str() == "ACME-9").unwrap();
    (nine.description, nine.updated) = (None, saved.updated);
    app.on_event(Event::BoardLoaded { snapshot: cloud, fresh: true, request: 1 });
    app.on_event(Event::Written { op, key: read.key.clone(), issue: Some(Box::new(saved)) });
    let shown = screen(&mut app, 120, 40);
    assert!(shown.contains("Rewritten meanwhile"), "{shown}");
}

/// A read kept from before is not overwritten by an older board copy when
/// the issue opens.
#[tokio::test]
async fn an_issue_opens_from_a_read_newer_than_the_board() {
    let mut app = loaded().await;
    let mut read = FakeProvider::new().issue(&IssueKey::parse("ACME-9")).await.unwrap();
    read.title = "Renamed since the board".into();
    read.updated += time::Duration::minutes(1);
    app.on_event(Event::ReadIssues(vec![std::sync::Arc::new(bare(read))]));
    press(&mut app, "<CR>");
    assert!(screen(&mut app, 120, 40).contains("Renamed since the board"));
}

/// A description on its way: `e` waits for it rather than open the old
/// one; refused, the text typed is kept as a draft that `e` opens.
#[tokio::test]
async fn a_refused_description_is_kept_as_a_draft_and_e_waits_while_it_is_saved() {
    let fake = FakeProvider::new();
    let mut app = loaded().await;
    let key = IssueKey::parse("ACME-9");
    let read = fake.issue(&key).await.unwrap();
    let detail = |issue| IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    press(&mut app, "<CR>");
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(read.clone()))));
    app.take_effects();
    press(&mut app, "e");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else { panic!() };
    app.on_edited(purpose, Ok(text.replace("An admin switch", "My switch")));
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail(read))));
    let op = writes(app.take_effects())[0].0;
    press(&mut app, "e");
    assert!(app.take_effects().is_empty(), "`e` waits for the write");
    assert!(screen(&mut app, 120, 40).contains("ACME-9 is still being saved"));

    let error = kolum_domain::DomainError::Conflict("stale".into());
    app.on_event(Event::WriteFailed { op, key, error });
    assert!(screen(&mut app, 150, 40).contains("kept as a draft"));
    press(&mut app, "e");
    let Some(Effect::Edit { text, .. }) = app.take_effects().pop() else { panic!() };
    assert!(text.contains("My switch"), "{text}");
}

/// A new issue and the fake's board with and without it.
async fn created() -> (kolum_domain::Issue, kolum_app::BoardSnapshot, kolum_app::BoardSnapshot) {
    use kolum_domain::IssueWriter;
    let fake = FakeProvider::new();
    let without = load_board(&fake, None).await.unwrap();
    let template = fake.issue(&IssueKey::parse("ACME-12")).await.unwrap();
    let new = kolum_domain::NewIssue {
        project: "ACME".into(),
        kind: template.kind,
        title: "Later".into(),
        description: template.description.unwrap_or_default(),
        parent: None,
    };
    let created = fake.create(new).await.unwrap();
    (created, without, load_board(&fake, None).await.unwrap())
}

/// A new issue the board's query leaves out is not highlighted later, by
/// a sync long after.
#[tokio::test]
async fn a_new_issue_not_on_the_next_sync_is_forgotten() {
    let mut app = loaded().await;
    let (created, without, with) = created().await;
    app.on_event(Event::Created(Box::new(created)));
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    assert!(app.take_effects().contains(&Effect::Send(Command::SyncBoard(None, 2))));
    app.on_event(Event::BoardLoaded { snapshot: without, fresh: true, request: 2 });
    let before = selected(&app).to_string();
    press(&mut app, ":refresh<CR>");
    app.on_event(Event::BoardLoaded { snapshot: with, fresh: true, request: 3 });
    assert_eq!(selected(&app), before);
}

/// A board asked for before the issue was created says nothing of it: the
/// first asked for after does.
#[tokio::test]
async fn a_new_issue_is_highlighted_by_the_first_board_asked_after_it() {
    let mut app = loaded().await;
    let (created, without, with) = created().await;
    press(&mut app, ":refresh<CR>"); // request 2, on its way
    app.on_event(Event::Created(Box::new(created)));
    app.on_event(Event::BoardLoaded { snapshot: without, fresh: true, request: 2 });
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    assert!(app.take_effects().contains(&Effect::Send(Command::SyncBoard(None, 3))));
    app.on_event(Event::BoardLoaded { snapshot: with, fresh: true, request: 3 });
    assert_eq!(selected(&app), "ACME-45");
}

/// A board asked for before a write was taken may not hold it: the write
/// shows over it until one asked for after lands, which says where the
/// provider put the card. A read back after a rank does not say.
#[tokio::test]
async fn a_board_asked_before_a_write_was_taken_does_not_undo_it() {
    let mut app = loaded().await;
    press(&mut app, "ll"); // In Progress: ACME-5, 10, 11…
    app.take_effects();
    press(&mut app, "J");
    let op = writes(app.take_effects())[0].0;
    let read = read_back("ACME-5", |_| {}).await;
    app.on_event(Event::Written { op, key: read.key.clone(), issue: Some(Box::new(read)) });
    let before = load_board(&FakeProvider::new(), None).await.unwrap();
    app.on_event(Event::BoardLoaded { snapshot: before.clone(), fresh: true, request: 1 });
    assert_eq!(&column_order(&mut app, 2)[..3], ["ACME-10", "ACME-5", "ACME-11"], "still moved");

    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    assert!(app.take_effects().contains(&Effect::Send(Command::SyncBoard(None, 2))));
    app.on_event(Event::BoardLoaded { snapshot: before, fresh: true, request: 2 });
    assert_eq!(&column_order(&mut app, 2)[..3], ["ACME-5", "ACME-10", "ACME-11"], "settled");
}

/// Each column keeps its highlight on the same card when a sync moves the
/// cards above it.
#[tokio::test]
async fn a_sync_keeps_each_columns_highlight_on_its_card() {
    let mut app = loaded().await;
    press(&mut app, "jj");
    let held = selected(&app).to_string();
    press(&mut app, "ll");
    let mut synced = load_board(&FakeProvider::new(), None).await.unwrap();
    let done = synced.issues.iter().find(|i| i.key.as_str() == "ACME-8").unwrap().status.clone();
    synced.issues.iter_mut().find(|i| i.key.as_str() == "ACME-9").unwrap().status = done;
    app.on_event(Event::BoardLoaded { snapshot: synced, fresh: true, request: 1 });
    press(&mut app, "hh");
    assert_eq!(selected(&app), held);
}

#[tokio::test]
async fn c_creates_through_the_editor_and_capital_c_clones() {
    use kolum::ui::EditPurpose;
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "c");
    let Some(Effect::Edit { purpose, text }) = app.take_effects().pop() else {
        panic!("expected the editor")
    };
    let EditPurpose::Create { project, kind } = &purpose else { panic!("{purpose:?}") };
    assert_eq!(
        (project.as_str(), kind.name.as_str()),
        ("ACME", "Story"),
        "the board's project, the card's type"
    );
    assert!(text.contains("a new Story in ACME"));

    app.on_edited(purpose.clone(), Ok(text.clone()));
    assert!(app.take_effects().is_empty(), "no title: cancelled");
    app.on_edited(purpose, Ok(format!("# Write the release notes\n\nFor *0.1*\n{text}")));
    let Some(Effect::Send(Command::Create(new))) = app.take_effects().pop() else { panic!() };
    assert_eq!(new.title, "Write the release notes");
    assert_eq!(new.description.plain_text(), "For 0.1");

    use kolum_domain::IssueWriter;
    let fake = FakeProvider::new();
    let created = fake.create(new).await.unwrap();
    app.on_event(Event::Created(Box::new(created)));
    assert!(screen(&mut app, 150, 40).contains("Created ACME-45"));
    assert_ne!(selected(&app), "ACME-45", "on the board once the sync says it is");
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    assert!(app.take_effects().contains(&Effect::Send(Command::SyncBoard(None, 2))), "soon");
    let snapshot = load_board(&fake, None).await.unwrap();
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 2 });
    assert_eq!(selected(&app), "ACME-45", "the new card is highlighted");

    press(&mut app, "C");
    assert_eq!(app.take_effects(), [Effect::Send(Command::Clone(IssueKey::parse("ACME-45")))]);
}

#[tokio::test]
async fn visual_mode_acts_on_a_range_of_cards() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "ll");
    press(&mut app, "v2j");
    let shown = screen(&mut app, 150, 50);
    assert!(shown.contains("VISUAL"));
    press(&mut app, "yy");
    assert_eq!(app.take_effects(), [Effect::Copy("ACME-5 ACME-10 ACME-11".into())]);
    assert!(!screen(&mut app, 150, 50).contains("VISUAL"), "an action ends it");

    press(&mut app, "vkL");
    assert_eq!(
        app.take_effects(),
        [Effect::Send(Command::Transitions(IssueKey::parse("ACME-10")))]
    );
    app.on_event(transitions_event("ACME-10").await);
    let sent = writes(app.take_effects());
    assert_eq!(
        sent.iter().map(|w| w.1.as_str()).collect::<Vec<_>>(),
        ["ACME-10", "ACME-11"],
        "both move"
    );
    let picked = kolum_domain::TransitionId::new("to-review");
    assert_eq!(sent[0].2, kolum_app::Write::Transition(picked.clone()));
    let kolum_app::Write::TransitionTo { id, to } = &sent[1].2 else {
        panic!("ACME-11 is in another status: it goes by its own transition: {sent:?}")
    };
    assert_eq!((id, to.name.as_str()), (&picked, "In Review"));

    press(&mut app, "vj<Esc>");
    assert!(!screen(&mut app, 150, 50).contains("VISUAL"));
    press(&mut app, "vjl");
    assert!(!screen(&mut app, 150, 50).contains("VISUAL"), "another column ends it");
    press(&mut app, "0vj$");
    assert!(!screen(&mut app, 150, 50).contains("VISUAL"), "the last column too");
    press(&mut app, "vv");
    assert!(!screen(&mut app, 150, 50).contains("VISUAL"), "v again ends it");
}

/// In a selection, a card in the first's status goes by the transition
/// picked, one in another by its own to the same status, and one already
/// there stays, unwritten.
#[tokio::test]
async fn a_selection_moves_each_card_by_what_its_status_allows() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "llv2jL"); // ACME-5 in progress, ACME-10 blocked, ACME-11 in progress
    app.on_event(transitions_event("ACME-5").await);
    let sent: Vec<_> = writes(app.take_effects()).into_iter().map(|w| (w.1, w.2)).collect();
    let picked = kolum_domain::TransitionId::new("to-review");
    let by_it = kolum_app::Write::Transition(picked.clone());
    let Some((_, kolum_app::Write::TransitionTo { id, .. })) = sent.get(1) else {
        panic!("{sent:?}")
    };
    assert_eq!(id, &picked);
    assert_eq!(
        [&sent[0], &sent[2]],
        [&("ACME-5".to_string(), by_it.clone()), &("ACME-11".to_string(), by_it)],
        "no read for the cards in the first's status"
    );

    let mut app = loaded().await;
    press(&mut app, "llvjt");
    app.on_event(transitions_event("ACME-5").await);
    press(&mut app, "blocked");
    settle(&mut app);
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects());
    assert_eq!(sent.iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["ACME-5"], "{sent:?}");
}

#[tokio::test]
async fn swimlanes_group_each_column_and_navigation_follows_them() {
    let mut app = loaded().await;
    press(&mut app, "ll");
    let before = selected(&app).to_string();
    press(&mut app, "s");
    let shown = screen(&mut app, 150, 60);
    assert!(shown.contains("Swimlanes by epic"));
    assert!(shown.contains("── ◆ Billing revamp") && shown.contains("── No epic"), "{shown}");
    assert_eq!(selected(&app), before, "the highlight stays on its card");
    press(&mut app, "gg");
    assert_eq!(selected(&app), "ACME-13", "In Progress starts with the Billing revamp lane");
    press(&mut app, "G");
    let last = selected(&app).to_string();
    assert!(
        ["ACME-10", "ACME-11", "ACME-20", "ACME-21", "ACME-30"].contains(&last.as_str()),
        "{last}: no epic, last"
    );

    press(&mut app, "s");
    assert!(screen(&mut app, 150, 60).contains("── Camille Thibault"));
    press(&mut app, "s");
    assert!(screen(&mut app, 150, 60).contains("── Highest"));
    press(&mut app, "s");
    let off = screen(&mut app, 150, 60);
    assert!(
        !off.contains("── ◆") && !off.contains("── No epic") && !off.contains("── Highest"),
        "and off again"
    );
}

#[tokio::test]
async fn the_detail_shows_the_assignees_avatar() {
    use kolum_domain::UserDirectory;
    let mut settings = settings();
    settings.images = Some(ratatui_image::picker::Picker::halfblocks());
    let mut app = loaded_with(settings).await;
    press(&mut app, "ll"); // ACME-5, assigned to me
    app.take_effects();
    press(&mut app, "<CR>");
    let me = FakeProvider::new().me().await.unwrap();
    let url = me.avatar_url.clone().unwrap();
    assert!(app.take_effects().contains(&Effect::Send(Command::Image(url.clone()))));
    press(&mut app, "q<CR>");
    assert!(
        !app.take_effects().contains(&Effect::Send(Command::Image(url.clone()))),
        "asked for once"
    );

    let before = screen(&mut app, 140, 40);
    let bytes = FakeProvider::new().image(&url).await;
    app.on_event(Event::Image { url: url.clone(), result: bytes });
    let after = screen(&mut app, 140, 40);
    assert_ne!(before, after, "the picture is drawn");
    assert!(after.contains("Camille Thibault"));

    app.on_event(Event::Image { url, result: Ok(b"not an image".to_vec()) });
    screen(&mut app, 140, 40); // a broken picture is no picture, not a crash
}

/// `gi` shows the issue's pictures full screen, one at a time; the keys
/// mean what they mean elsewhere: h/l the one before or after, o the
/// browser, yu the URL, q back to the issue.
#[tokio::test]
async fn gi_views_the_pictures_full_screen() {
    let mut settings = settings();
    settings.images = Some(ratatui_image::picker::Picker::halfblocks());
    let mut app = loaded_with(settings).await;
    press(&mut app, "ll<CR>"); // ACME-5: a screenshot and a log
    app.take_effects();
    press(&mut app, "gi");
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains("session-expired.png · 47 KB · 1/1"), "{shown}");
    assert!(!shown.contains("callback.log"), "a log is not a picture");
    let waiting = screen(&mut app, 140, 40);
    let bytes = FakeProvider::new().image("fake://shot/5").await;
    app.on_event(Event::Image { url: "fake://shot/5".into(), result: bytes });
    assert_ne!(screen(&mut app, 140, 40), waiting, "the picture is drawn");
    press(&mut app, "l");
    assert!(screen(&mut app, 140, 40).contains("1/1"), "nothing after the last");
    press(&mut app, "o");
    assert_eq!(app.take_effects(), [Effect::Open("fake://shot/5".into())]);
    press(&mut app, "yu");
    assert_eq!(app.take_effects(), [Effect::Copy("fake://shot/5".into())]);
    press(&mut app, "q");
    let back = screen(&mut app, 140, 40);
    assert!(back.contains("callback.log"), "back on the issue: {back}");

    press(&mut app, "qj<CR>gi");
    assert!(screen(&mut app, 140, 40).contains("No pictures in ACME-"), "an issue without any");
}

/// `gp` opens the parent, from the issue or from its card; an epic is not
/// on the board, so it opens once read, in place of the issue, and at once
/// when it was read before.
#[tokio::test]
async fn gp_opens_the_parent() {
    use kolum_domain::IssueReader;
    let fake = FakeProvider::new();
    let parent = fake.issue(&IssueKey::parse("ACME-5")).await.unwrap().parent.unwrap().key;
    let read = || async {
        let issue = fake.issue(&parent).await.unwrap();
        let read = IssueDetail {
            issue,
            comments: vec![],
            activity: vec![],
            layout: None,
            children: vec![],
            external_links: None,
        };
        Event::IssueLoaded(std::sync::Arc::new(read))
    };
    let mut app = loaded().await;
    press(&mut app, "ll<CR>"); // ACME-5
    app.take_effects();
    press(&mut app, "gp");
    assert!(app.take_effects().contains(&Effect::Send(Command::LoadIssue(parent.clone()))));
    assert!(screen(&mut app, 140, 40).contains(&format!("Opening {parent}")));
    press(&mut app, "q<CR>"); // ACME-5 again, before the parent arrives
    app.on_event(read().await);
    assert!(
        screen(&mut app, 140, 40).contains("· ACME-5"),
        "opened since: the parent waits no more"
    );

    let title = fake.issue(&parent).await.unwrap().title;
    press(&mut app, "gp");
    let shown = screen(&mut app, 140, 40);
    assert!(shown.contains(&title) && shown.contains(&format!("· {parent}")), "{shown}");
    press(&mut app, "q");
    app.take_effects();
    press(&mut app, "gp");
    let asked = app.take_effects();
    assert!(
        asked.contains(&Effect::Send(Command::LoadIssue(parent.clone()))),
        "from the card, read again: {asked:?}"
    );
    assert!(screen(&mut app, 140, 40).contains(&format!("· {parent}")), "at once");

    let board = load_board(&fake, None).await.unwrap();
    let orphan = board.issues.iter().find(|i| i.parent.is_none()).unwrap().key.clone();
    app.on_event(Event::BoardLoaded { snapshot: board, fresh: true, request: 1 });
    press(&mut app, &format!("q/{orphan}<CR>gp"));
    assert!(screen(&mut app, 140, 40).contains(&format!("{orphan} has no parent")));
}

#[tokio::test]
async fn without_pictures_gi_says_so() {
    let mut app = loaded().await;
    press(&mut app, "ll<CR>gi");
    assert!(screen(&mut app, 140, 40).contains("Pictures are off in this terminal"));
}

#[tokio::test]
async fn without_pictures_no_avatar_is_asked_for() {
    let mut app = loaded().await;
    press(&mut app, "ll");
    app.take_effects();
    press(&mut app, "<CR>");
    assert!(!app.take_effects().iter().any(|e| matches!(e, Effect::Send(Command::Image(_)))));
}

#[tokio::test]
async fn attachments_are_listed_and_the_first_picture_previewed() {
    use kolum_domain::UserDirectory;
    let mut settings = settings();
    settings.images = Some(ratatui_image::picker::Picker::halfblocks());
    let mut app = loaded_with(settings).await;
    press(&mut app, "ll");
    app.take_effects();
    press(&mut app, "<CR>");
    let asked = app.take_effects();
    assert!(asked.contains(&Effect::Send(Command::Image("fake://shot/5".into()))), "{asked:?}");
    assert!(
        !asked.contains(&Effect::Send(Command::Image("fake://file/5".into()))),
        "a log is not fetched"
    );
    let shown = screen(&mut app, 140, 60);
    assert!(shown.contains("▪ session-expired.png  image/png  47 KB"), "{shown}");
    assert!(shown.contains("▪ callback.log  text/plain  1 KB"));

    let bytes = FakeProvider::new().image("fake://shot/5").await;
    app.on_event(Event::Image { url: "fake://shot/5".into(), result: bytes });
    let previewed = screen(&mut app, 140, 60);
    assert_ne!(shown, previewed);
    let title_row = previewed.lines().filter(|l| l.contains("session-expired.png")).count();
    assert_eq!(title_row, 2, "listed on the left and titled over the preview on the right");
}

#[tokio::test]
async fn a_search_hit_that_is_not_on_the_board_still_opens() {
    use kolum_domain::IssueReader;
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "<Space>F");
    let due = app.deadline().unwrap();
    wait_until(&mut app, due);
    app.take_effects();
    // An epic: in the project, not a card on the board.
    let fake = FakeProvider::new();
    let epic = fake.issue(&IssueKey::parse("ACME-1")).await.unwrap();
    app.on_event(Event::SearchResults { id: 1, result: Ok(vec![epic.clone()]) });
    settle(&mut app);
    press(&mut app, "<CR>");
    assert_eq!(app.take_effects(), [Effect::Send(Command::LoadIssue(IssueKey::parse("ACME-1")))]);
    assert!(screen(&mut app, 120, 30).contains("Opening ACME-1"));
    let children = kolum_domain::IssueReader::children(&fake, &epic.key).await.unwrap();
    let detail = IssueDetail {
        issue: epic,
        comments: vec![],
        activity: vec![],
        layout: None,
        children,
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    assert_eq!(app.open_issue().map(IssueKey::as_str), Some("ACME-1"), "opened once loaded");
    let shown = screen(&mut app, 120, 50);
    assert!(shown.contains("Single sign-on") && shown.contains("\u{f0e8} Child issues"), "{shown}");
    assert!(shown.contains("ACME-36"), "its children, found by their parent");
}

#[tokio::test]
async fn the_transitions_picker_leaves_out_the_status_the_issue_is_in() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "t");
    let mut event = transitions_event("ACME-9").await;
    // Jira's team-managed projects offer a transition to where it is.
    if let Event::Transitions { result: Ok(ts), .. } = &mut event {
        let mut to_itself = ts[0].clone();
        to_itself.to.id = kolum_domain::StatusId::new("backlog");
        to_itself.name = "Backlog".into();
        to_itself.to.name = "Backlog".into();
        ts.push(to_itself);
    }
    app.on_event(event);
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("Move ACME-9") && shown.contains("To Do"), "{shown}");
    assert!(!shown.contains("Backlog "), "not to where it already is: {shown}");
}

/// Every card key on screen.
fn cards_shown(app: &mut App) -> Vec<String> {
    let shown = screen(app, 150, 80);
    let mut keys: Vec<String> = shown
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| w.starts_with("ACME-"))
        .map(String::from)
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

#[tokio::test]
async fn the_board_filter_takes_the_pickers_prefixes() {
    let all = load_board(&FakeProvider::new(), None).await.unwrap().issues;
    let keys_where = |pred: &dyn Fn(&kolum_domain::Issue) -> bool| {
        let mut keys: Vec<String> =
            all.iter().filter(|i| pred(i)).map(|i| i.key.to_string()).collect();
        keys.sort();
        keys
    };
    let assigned_to = |name: &'static str| {
        move |i: &kolum_domain::Issue| i.assignee.as_ref().is_some_and(|a| a.display_name == name)
    };

    let mut app = loaded().await;
    press(&mut app, "/@me<CR>");
    assert_eq!(
        cards_shown(&mut app),
        keys_where(&assigned_to("Camille Thibault")),
        "only my cards"
    );
    assert!(
        selected(&app).is_empty()
            || keys_where(&assigned_to("Camille Thibault")).contains(&selected(&app).to_string())
    );

    press(&mut app, "/<C-u>@ana<CR>");
    assert_eq!(
        cards_shown(&mut app),
        keys_where(&assigned_to("Ana Silva")),
        "a name, in part and in any case"
    );

    press(&mut app, "/<C-u>@me #bug<CR>");
    let my_bugs = keys_where(&|i| assigned_to("Camille Thibault")(i) && i.kind.name == "Bug");
    assert_eq!(cards_shown(&mut app), my_bugs, "prefixes combine");
    assert!(!my_bugs.is_empty());

    press(&mut app, "/<C-u>@me login<CR>");
    assert_eq!(cards_shown(&mut app), ["ACME-5"], "with text");

    press(&mut app, "/<C-u>l:mobile<CR>");
    assert_eq!(cards_shown(&mut app), keys_where(&|i| i.labels.iter().any(|l| l == "mobile")));

    press(&mut app, "/<C-u>@");
    assert_eq!(cards_shown(&mut app).len(), all.len(), "a lone @ while typing hides nothing");
    press(&mut app, "<Esc>");
    assert_eq!(cards_shown(&mut app).len(), all.len());
}

#[tokio::test]
async fn space_u_picks_one_or_several_people_to_show() {
    let all = load_board(&FakeProvider::new(), None).await.unwrap().issues;
    let of = |names: &[&str]| {
        let mut keys: Vec<String> = all
            .iter()
            .filter(|i| match &i.assignee {
                Some(a) => names.contains(&a.display_name.as_str()),
                None => names.contains(&"nobody"),
            })
            .map(|i| i.key.to_string())
            .collect();
        keys.sort();
        keys
    };
    let mut app = loaded().await;
    press(&mut app, "<Space>u");
    settle(&mut app);
    let menu = screen(&mut app, 150, 50);
    let at = |s: &str| menu.find(s).unwrap_or_else(|| panic!("{s} missing from {menu}"));
    assert!(at("Everyone") < at("Camille Thibault (me)"), "everyone, then me first");
    assert!(at("Camille Thibault (me)") < at("Ana Silva"), "then the others by name");
    assert!(menu.contains("Unassigned"));
    assert!(menu.contains("6 cards"), "with how many each has: {menu}");

    press(&mut app, "ana");
    settle(&mut app);
    press(&mut app, "<Tab><C-w>camille");
    settle(&mut app);
    press(&mut app, "<Tab><CR>");
    let header = screen(&mut app, 150, 50).lines().next().unwrap_or("").to_string();
    assert!(header.contains("/@AnaSilva @me") || header.contains("/@me @AnaSilva"), "{header}");
    assert_eq!(cards_shown(&mut app), of(&["Ana Silva", "Camille Thibault"]), "both, together");

    press(&mut app, "<Space>u");
    settle(&mut app);
    let again = screen(&mut app, 150, 50);
    let shown: Vec<&str> = again.lines().filter(|l| l.contains("· shown")).collect();
    assert_eq!(shown.len(), 2, "the people already shown say so: {again}");
    assert!(
        !again.lines().any(|l| l.contains("+ ")),
        "but are not marked: Enter takes the highlighted one"
    );

    press(&mut app, "<C-w>unassigned");
    settle(&mut app);
    press(&mut app, "<Esc>"); // to normal mode
    press(&mut app, "<Esc>"); // and out: nothing changed
    assert_eq!(cards_shown(&mut app), of(&["Ana Silva", "Camille Thibault"]));

    press(&mut app, "<Space>ueveryone");
    settle(&mut app);
    press(&mut app, "<Tab><CR>");
    assert_eq!(cards_shown(&mut app).len(), all.len(), "everyone again");
    assert!(!screen(&mut app, 150, 50).contains("/@"));
}

#[tokio::test]
async fn enter_in_space_u_takes_the_highlighted_person_even_when_someone_is_shown() {
    let mut app = loaded().await;
    press(&mut app, "/@AnaSilva<CR>");
    press(&mut app, "<Space>ubruno");
    settle(&mut app);
    press(&mut app, "<CR>");
    let header = screen(&mut app, 150, 50).lines().next().unwrap_or("").to_string();
    assert!(
        header.contains("/@BrunoCosta") && !header.contains("Ana"),
        "Bruno instead of Ana: {header}"
    );
}

#[tokio::test]
async fn a_card_has_its_epic_under_the_title_and_its_labels_under_the_epic() {
    let mut app = loaded().await;
    let shown = screen(&mut app, 150, 40);
    let lines: Vec<&str> = shown.lines().collect();
    let row = |text: &str| {
        lines.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text} in {shown}"))
    };
    // ACME-9, the first card of the Backlog, under the cursor.
    let title = row("┃Enforce SSO per organisation ");
    assert!(lines[title + 1].starts_with("\"┃ "), "two lines kept for the title: {shown}");
    assert_eq!(row("┃◆ Single sign-on"), title + 2, "then the epic, whole");
    assert!(lines[title + 3].contains("┃\u{e0b6}auth\u{e0b4} "), "then the labels: {shown}");
    assert!(
        lines[title + 4].contains("┃■ ACME-9 ↓ ") && lines[title + 4].contains("5 -- "),
        "then the type, key, priority, estimate and assignee: {shown}"
    );
    // A card with no epic keeps its lines where they are.
    let ten = row("▍● ACME-10");
    assert_eq!(row("▍Search API returns"), ten - 4, "an empty epic line between");
    assert!(lines[ten - 1].contains("▍\u{e0b6}backend\u{e0b4} \u{e0b6}api\u{e0b4}"), "{shown}");
    assert!(lines[ten].contains("3 DP"), "{shown}");
}

fn column_order(app: &mut App, column: usize) -> Vec<String> {
    let shown = screen(app, 160, 120);
    shown
        .lines()
        .filter_map(|l| {
            let cell: String = l.chars().skip(column * 32).take(32).collect();
            cell.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .find(|w| w.starts_with("ACME-"))
                .map(String::from)
        })
        .collect()
}

#[tokio::test]
async fn shift_j_and_k_move_a_card_within_its_column() {
    use kolum_domain::{IssueKey as K, Rank};
    let mut app = loaded().await;
    press(&mut app, "ll"); // In Progress: ACME-5, 10, 11, 13…
    app.take_effects();
    let start = column_order(&mut app, 2);
    assert_eq!(&start[..3], ["ACME-5", "ACME-10", "ACME-11"]);

    press(&mut app, "J");
    assert_eq!(&column_order(&mut app, 2)[..3], ["ACME-10", "ACME-5", "ACME-11"], "moved at once");
    assert_eq!(selected(&app), "ACME-5", "the highlight follows it");
    let sent = writes(app.take_effects());
    assert_eq!(sent[0].2, kolum_app::Write::Rank(Rank::After(K::parse("ACME-10"))));

    press(&mut app, "K");
    assert_eq!(column_order(&mut app, 2), start);
    assert_eq!(
        writes(app.take_effects())[0].2,
        kolum_app::Write::Rank(Rank::Before(K::parse("ACME-10")))
    );

    press(&mut app, "2J");
    assert_eq!(
        &column_order(&mut app, 2)[..3],
        ["ACME-10", "ACME-11", "ACME-5"],
        "a count jumps that many"
    );
    let op = writes(app.take_effects())[0].0;
    app.on_event(Event::WriteFailed {
        op,
        key: K::parse("ACME-5"),
        error: kolum_domain::DomainError::Conflict("Rank is not configured".into()),
    });
    assert_eq!(column_order(&mut app, 2), start, "a refusal puts the order back");
    assert!(screen(&mut app, 160, 40).contains("Rank is not configured; undone"));

    press(&mut app, "ggK");
    assert!(app.take_effects().is_empty());
    assert!(screen(&mut app, 160, 40).contains("Already at the top"));

    let order = column_order(&mut app, 2);
    let last = K::parse(order.last().unwrap());
    press(&mut app, "Gk3J");
    let sent = writes(app.take_effects());
    assert_eq!(sent[0].2, kolum_app::Write::Rank(Rank::After(last)), "a count stops at the end");
}

/// The demo board's issues as a starred filter gives them: one list, in
/// the order of its query.
async fn filter_list() -> App {
    let mut snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
    snapshot.board =
        kolum_domain::Board::of_filter(kolum_domain::BoardId::new("f"), "My bugs".into());
    snapshot.issues.reverse();
    let mut app = loaded().await;
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    app.take_effects();
    app
}

/// No column says an issue's status there, so each card does.
#[tokio::test]
async fn a_filter_is_one_list_whose_cards_say_their_status() {
    let mut app = filter_list().await;
    insta::assert_snapshot!(screen(&mut app, 100, 30));
    let issues = load_board(&FakeProvider::new(), None).await.unwrap().issues;
    press(&mut app, "gg");
    assert_eq!(selected(&app), issues.last().unwrap().key.as_str(), "the filter's order");
    press(&mut app, "G");
    assert_eq!(selected(&app), issues[0].key.as_str(), "every issue, whatever its status");
    press(&mut app, "<CR>");
    assert_eq!(app.open_issue(), Some(&issues[0].key), "opens as on a board");
}

/// A filter that matches more than is loaded says that it is cut.
#[tokio::test]
async fn a_filter_cut_short_says_so() {
    let mut app = filter_list().await;
    let whole = screen(&mut app, 100, 30);
    assert!(whole.contains("Filter · 40 issues"), "{whole}");
    let mut snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
    snapshot.board =
        kolum_domain::Board::of_filter(kolum_domain::BoardId::new("f"), "My bugs".into());
    let issue = snapshot.issues[0].clone();
    snapshot.issues = (0..kolum_domain::FILTER_MAX)
        .map(|n| kolum_domain::Issue { key: IssueKey::parse(format!("ACME-{n}")), ..issue.clone() })
        .collect();
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    let cut = screen(&mut app, 100, 30);
    assert!(cut.contains("Filter · first 1000 issues"), "{cut}");
}

/// The order is the query's and the sprints a board's: neither is the
/// filter's to change, and nothing is sent.
#[tokio::test]
async fn a_filter_ranks_no_card_and_offers_no_sprint() {
    let mut app = filter_list().await;
    press(&mut app, "J");
    assert!(app.take_effects().is_empty());
    assert!(screen(&mut app, 160, 40).contains("A filter keeps the order of its query"));
    press(&mut app, "/ACME-10<CR>");
    edit_field(&mut app, "sprint").await;
    let asked = app.take_effects();
    assert!(!asked.iter().any(|e| matches!(e, Effect::Send(Command::Sprints(_)))), "{asked:?}");
    assert!(screen(&mut app, 160, 40).contains("A filter has no sprints: open the issue's board"));
}

#[tokio::test]
async fn with_swimlanes_a_card_stays_in_its_lane() {
    let mut app = loaded().await;
    press(&mut app, "lls"); // In Progress by epic: Billing revamp (ACME-13) first
    press(&mut app, "gg");
    assert_eq!(selected(&app), "ACME-13");
    app.take_effects();
    press(&mut app, "J");
    assert!(app.take_effects().is_empty(), "the next card is in another lane");
    assert!(screen(&mut app, 160, 40).contains("Already at the bottom of its lane"));
}

#[tokio::test]
async fn the_command_line_cursor_sits_after_what_was_typed() {
    let mut app = loaded().await;
    for (keys, after) in [(":ab", 3), ("<Left>", 2), ("<Esc>/x", 2)] {
        press(&mut app, keys);
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let last = terminal.backend().buffer().content.chunks(80).last().unwrap();
        let lead = last.iter().position(|c| c.symbol() == ":" || c.symbol() == "/").unwrap();
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (lead as u16 + after, 9), "after {keys}");
    }
}

#[tokio::test]
async fn the_command_line_proposes_and_tab_walks_through_them() {
    let mut app = loaded().await;
    press(&mut app, ":");
    let shown = screen(&mut app, 100, 30);
    let listed = shown.lines().any(|l| l.contains("refresh ") && l.contains("Reload the board"));
    assert!(listed, "before any key: {shown}");
    press(&mut app, "<Tab><Tab><Tab><Tab>");
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains(":theme "), "the fourth command is written in");
    assert!(shown.contains("Reload the board"), "the commands stay listed while walking");
    press(&mut app, "<S-Tab>");
    assert!(screen(&mut app, 100, 30).contains(":refresh"));
    press(&mut app, "<C-e>");
    assert!(!screen(&mut app, 100, 30).contains("Reload the board"), "hidden");
    press(&mut app, "<C-u>th");
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("Switch theme") && !shown.contains("Reload the board"), "narrowed");
    press(&mut app, "<Tab>");
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains(":theme ") && shown.contains("gruvbox"), "a lone match goes on");
    press(&mut app, "<Esc>:<Tab><Tab><Tab><Tab><C-y>");
    assert!(screen(&mut app, 100, 30).contains("tokyonight"), "taken, it lists what follows");
}

#[tokio::test]
async fn walking_through_the_themes_previews_them_until_escape_or_enter() {
    let mut app = loaded().await;
    let theme = |name| kolum::theme::Theme::builtin(name).unwrap();
    press(&mut app, ":theme <Tab><Tab>");
    assert_eq!(app.theme(), &theme("light"), "dark, then light");
    press(&mut app, "<S-Tab><S-Tab>");
    assert_eq!(app.theme(), &theme("gruvbox"), "back past the first to the last");
    press(&mut app, "<Esc>");
    assert_eq!(app.theme(), &theme("dark"), "escape puts it back");
    press(&mut app, ":theme <Tab><Tab><Tab><CR>");
    assert_eq!(app.theme(), &theme("kanagawa"), "enter keeps it");
    press(&mut app, ":theme <Tab><Tab><C-u>help<CR>");
    assert_eq!(app.theme(), &theme("kanagawa"), "another command drops the preview");
}

#[tokio::test]
async fn the_command_line_proposals() {
    let mut app = loaded().await;
    press(&mut app, ":<Tab><Tab>");
    insta::assert_snapshot!(screen(&mut app, 100, 14));
}

#[tokio::test]
async fn a_card_stripe_has_the_colour_of_its_priority() {
    let mut app = loaded().await;
    let mut terminal = Terminal::new(TestBackend::new(150, 40)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    let buffer = terminal.backend().buffer();
    let stripe_of = |key: &str| {
        for y in 0..buffer.area.height {
            let row: Vec<&str> = (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect();
            if let Some(x) = (0..row.len()).find(|&x| row[x..].concat().starts_with(key)) {
                // The key line reads `▍● KEY`: the stripe is three cells before it.
                return buffer[(x as u16 - 3, y)].fg;
            }
        }
        panic!("{key} on the board")
    };
    let theme = kolum::theme::Theme::builtin("dark").unwrap();
    assert_eq!(stripe_of("ACME-7 "), theme.priority_medium, "a story, medium");
    assert_eq!(stripe_of("ACME-10 "), theme.priority_high, "a bug, high");
    assert_eq!(stripe_of("ACME-26 "), theme.priority_lowest, "a task, lowest");
}

#[tokio::test]
async fn a_card_without_labels_has_no_labels_line() {
    use kolum::config::CardField::*;
    let mut settings = settings();
    settings.ui.card_fields = vec![Type, Key, Priority, Epic, Estimate, Assignee];
    let mut app = loaded_with(settings).await;
    let shown = screen(&mut app, 150, 40);
    let lines: Vec<&str> = shown.lines().collect();
    let row = |text: &str| {
        lines.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text} in {shown}"))
    };
    let title = row("┃Enforce SSO per");
    assert!(lines[title + 3].contains("┃■ ACME-9 ↓ "), "the key line under the epic: {shown}");
    assert_eq!(row("▍Usage-based pricing"), title + 5, "after one blank line: {shown}");
}

/// The fake's board with GitHub's keys, `repo#12`, and no project of its own.
async fn repository_board() -> App {
    let fake = FakeProvider::new();
    let mut snapshot = load_board(&fake, None).await.unwrap();
    snapshot.board.project = None;
    for (n, issue) in snapshot.issues.iter_mut().enumerate() {
        issue.key = IssueKey::new("python-language-server", "#", n as u64);
    }
    let mut app = App::new(settings(), Arc::new(|| {}));
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    app.take_effects();
    app
}

#[tokio::test]
async fn c_on_a_board_without_a_project_creates_in_the_highlighted_cards_repository() {
    use kolum::ui::EditPurpose;
    let mut app = repository_board().await;
    press(&mut app, "c");
    let Some(Effect::Edit { purpose: EditPurpose::Create { project, .. }, .. }) =
        app.take_effects().pop()
    else {
        panic!("expected the editor")
    };
    assert_eq!(project, "python-language-server");
}

#[tokio::test]
async fn the_detail_names_the_repository_an_issue_is_in() {
    let mut app = repository_board().await;
    press(&mut app, "<CR>");
    let key = app.open_issue().cloned().unwrap();
    let mut issue = FakeProvider::new().issue(&IssueKey::parse("ACME-5")).await.unwrap();
    // Read after the board: as new as its copy at least.
    (issue.key, issue.parent, issue.updated) = (key.clone(), None, time::OffsetDateTime::now_utc());
    let detail = IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    };
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(detail)));
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains(&format!(" python-language-server · {key}")), "{shown}");
}

#[tokio::test]
async fn ctrl_c_quits_from_the_issue_too() {
    let mut app = loaded().await;
    press(&mut app, "<CR><C-c>");
    assert!(app.quit);
}

#[tokio::test]
async fn i_in_the_pickers_normal_mode_types_again() {
    let mut app = loaded().await;
    press(&mut app, "<Space>fsso<Esc>ix");
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("\u{f002} ssox"), "{shown}");
    assert!(!shown.contains("NORMAL"));
}

#[tokio::test]
async fn an_action_the_picker_cannot_take_says_so_and_enter_on_nothing_does_nothing() {
    let mut app = loaded().await;
    press(&mut app, "<Space>t");
    settle(&mut app);
    press(&mut app, "<C-t>");
    assert!(screen(&mut app, 120, 30).contains("`transition` is not available here"));
    press(&mut app, "<C-c><Space>fzzzzqqqq");
    settle(&mut app);
    app.take_effects();
    press(&mut app, "<CR>");
    assert!(app.take_effects().is_empty(), "no match: nothing to open");
    assert!(screen(&mut app, 120, 30).contains("zzzzqqqq"), "the picker stays");
}

#[tokio::test]
async fn assign_me_waits_until_kolum_knows_who_i_am() {
    let fake = FakeProvider::new();
    let mut app = App::new(settings(), Arc::new(|| {}));
    app.on_event(Event::BoardLoaded {
        snapshot: load_board(&fake, None).await.unwrap(),
        fresh: true,
        request: 1,
    });
    app.take_effects();
    press(&mut app, "<Space>A");
    assert!(app.take_effects().is_empty());
    assert!(screen(&mut app, 120, 30).contains("Still finding out who you are"));
}

#[tokio::test]
async fn an_action_that_means_nothing_on_a_card_says_so() {
    let mut app = loaded().await;
    press(&mut app, ":next_tab<CR>");
    assert!(screen(&mut app, 120, 30).contains("`next_tab` is not available here"));
}

#[tokio::test]
async fn the_assignee_field_assigns_the_issue() {
    let mut app = loaded().await;
    press(&mut app, "/ACME-10<CR><CR>");
    edit_field(&mut app, "assignee").await;
    app.take_effects();
    press(&mut app, "ana");
    settle(&mut app);
    press(&mut app, "<CR>");
    let sent = writes(app.take_effects());
    assert_eq!(sent[0].2, kolum_app::Write::Assign(Some(kolum_domain::UserId::new("u-ana"))));
}

/// The issue the picker opens after some moves: `j`, `k`, counts and `gg`
/// land where the same moves one by one would.
async fn opened_after(moves: &str) -> Option<String> {
    let mut app = loaded().await;
    press(&mut app, "<Space>f");
    settle(&mut app);
    press(&mut app, &format!("<Esc>{moves}<CR>"));
    app.open_issue().map(|k| k.to_string())
}

#[tokio::test]
async fn picker_moves_count_and_come_back() {
    let second = opened_after("j").await;
    assert_ne!(second, opened_after("").await);
    assert_eq!(opened_after("jjk").await, second, "k goes back up");
    assert_eq!(opened_after("2j").await, opened_after("jj").await, "a count");
    assert_eq!(opened_after("Ggg").await, opened_after("").await, "gg is the first");
}

#[tokio::test]
async fn up_in_the_picker_recalls_the_last_search_and_none_before_any() {
    let mut app = loaded().await;
    press(&mut app, "<Space>f<Up>");
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("\u{f002}  "), "no search yet: nothing recalled");
    press(&mut app, "<C-c><Space>fsso");
    settle(&mut app);
    press(&mut app, "<CR><Esc><Space>f");
    settle(&mut app);
    press(&mut app, "<CR><Esc><Space>f<Up>");
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("\u{f002} sso"), "the last search, not the empty one: {shown}");
}

#[tokio::test]
async fn half_a_page_counts_like_any_move() {
    let mut app = loaded().await;
    press(&mut app, "ll2<C-d>");
    let twice = selected(&app).to_string();
    let mut again = loaded().await;
    press(&mut again, "ll<C-d><C-d>");
    assert_eq!(twice, selected(&again));
    press(&mut app, "2<C-u>");
    press(&mut again, "<C-u><C-u>");
    assert_eq!(selected(&app), selected(&again));
}

#[tokio::test]
async fn everyone_in_the_people_picker_shows_every_card() {
    let mut app = loaded().await;
    press(&mut app, "<Space>u");
    settle(&mut app);
    press(&mut app, "<CR>");
    assert!(screen(&mut app, 150, 40).contains("Everyone's cards"));
}

/// The number of the last search the app sent.
fn last_search(app: &mut App) -> u64 {
    let ids = app.take_effects().into_iter().filter_map(|e| match e {
        Effect::Send(Command::Search { id, .. }) => Some(id),
        _ => None,
    });
    ids.max().unwrap()
}

/// Where `text` starts on a screen drawn `width` by `height`, by cell: a
/// wide character takes two columns and one cell. The unit tests share
/// the same scan in `ui::test_support`, which this test crate cannot see.
fn find_at(app: &mut App, (width, height): (u16, u16), text: &str) -> Option<(u16, u16)> {
    let buffer = buffer(app, width, height);
    (0..height).find_map(|y| {
        let mut cells = vec![];
        let mut x = 0;
        while x < width {
            let symbol = buffer[(x, y)].symbol().to_string();
            let wide = unicode_width::UnicodeWidthStr::width(symbol.as_str()).max(1) as u16;
            cells.push((x, symbol));
            x += wide;
        }
        (0..cells.len()).find_map(|i| {
            let rest: String = cells[i..].iter().map(|(_, s)| s.as_str()).collect();
            rest.starts_with(text).then_some((cells[i].0, y))
        })
    })
}

fn buffer(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.draw(f)).unwrap();
    terminal.backend().buffer().clone()
}

#[tokio::test]
async fn shift_tab_on_an_empty_command_line_writes_the_last_proposal() {
    let mut app = loaded().await;
    press(&mut app, ":<Tab>");
    let first = screen(&mut app, 120, 40);
    press(&mut app, "<Esc>:<S-Tab>");
    let last = screen(&mut app, 120, 40);
    assert_ne!(first, last);
    press(&mut app, "<Tab>");
    assert_eq!(screen(&mut app, 120, 40), first, "and on round to the first");
}

#[test]
fn settings_from_the_config_alone_are_read_only() {
    let settings = Settings::from_config(&kolum::config::Config::default(), Keymap::defaults());
    assert!(!settings.writable, "until the provider says it writes");
}

#[tokio::test]
async fn a_sync_every_second_is_due_and_none_at_zero() {
    let mut every = settings();
    every.ui.sync_secs = 1;
    assert!(loaded_with(every).await.deadline().is_some());
    assert!(loaded().await.deadline().is_none());
}

#[tokio::test]
async fn a_failed_remote_search_stops_the_spinner() {
    let mut app = loaded().await;
    press(&mut app, "<Space>Fsso");
    app.on_timeout(Instant::now() + std::time::Duration::from_secs(5));
    let id = last_search(&mut app);
    let error = kolum_domain::DomainError::Transport("offline".into());
    app.on_event(Event::SearchResults { id, result: Err(error) });
    let shown = screen(&mut app, 120, 40);
    assert!(shown.contains("search failed: transport: offline"), "{shown}");
    assert_eq!(app.deadline(), None, "nothing turning");
}

#[tokio::test]
async fn a_count_before_gg_or_g_goes_to_that_card() {
    let mut app = loaded().await;
    press(&mut app, "ll");
    let order = column_order(&mut app, 2);
    press(&mut app, "3gg");
    assert_eq!(selected(&app), order[2]);
    press(&mut app, "2G");
    assert_eq!(selected(&app), order[1]);
}

#[tokio::test]
async fn the_people_picker_counts_one_card_in_the_singular() {
    let fake = FakeProvider::new();
    let mut snapshot = load_board(&fake, None).await.unwrap();
    let solo = kolum_domain::User {
        id: kolum_domain::UserId::new("u-solo"),
        display_name: "Solo Person".into(),
        avatar_url: None,
    };
    snapshot.issues[0].assignee = Some(solo);
    let mut app = loaded().await;
    app.on_event(Event::BoardLoaded { snapshot, fresh: true, request: 1 });
    press(&mut app, "<Space>u");
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains("Solo Person  1 card ") && !shown.contains(" 1 cards"), "{shown}");
}

#[tokio::test]
async fn filtering_the_help_page_shows_it_from_the_top() {
    let mut app = loaded().await;
    press(&mut app, "?G/quit");
    assert!(screen(&mut app, 120, 40).contains("timeoutlen"), "its first line");
}

/// The help page after `keys`, once it was drawn: its page is what it
/// last drew.
async fn help_after(keys: &str) -> String {
    let mut app = loaded().await;
    press(&mut app, "?");
    screen(&mut app, 120, 20);
    press(&mut app, keys);
    screen(&mut app, 120, 20)
}

#[tokio::test]
async fn half_a_page_of_help_is_half_its_rows_and_counts() {
    let mut app = loaded().await;
    press(&mut app, "?");
    let buf = buffer(&mut app, 120, 20);
    let row_of = |corner: &str| {
        (0..20u16).find(|&y| (0..120u16).any(|x| buf[(x, y)].symbol() == corner)).unwrap()
    };
    let page = (row_of("╰") - row_of("╭") - 1) as usize;
    let half = help_after("<C-d>").await;
    let mut steps = None;
    for k in 1..page {
        if help_after(&"j".repeat(k)).await == half {
            steps = Some(k);
            break;
        }
    }
    assert_eq!(steps, Some(page / 2), "a page of {page}");
    assert_eq!(help_after("2<C-d>").await, help_after("<C-d><C-d>").await);
}

#[tokio::test]
async fn after_a_write_the_sync_waits_for_the_providers_automations() {
    let mut app = loaded().await;
    press(&mut app, "ll");
    app.take_effects();
    press(&mut app, "J");
    let (op, key, _) = writes(app.take_effects()).remove(0);
    let saved = Instant::now();
    app.on_event(Event::Written { op, key: IssueKey::parse(&key), issue: None });
    let due = app.deadline().unwrap();
    assert!(due >= saved + std::time::Duration::from_secs(4), "about five seconds on");
}

/// An issue read back with two pictures: `l` and `h` step through them,
/// a count too, stopping at either end.
#[tokio::test]
async fn the_viewer_steps_through_the_pictures() {
    use kolum_domain::IssueReader;
    let mut settings = settings();
    settings.images = Some(ratatui_image::picker::Picker::halfblocks());
    let mut app = loaded_with(settings).await;
    press(&mut app, "ll<CR>");
    let fake = FakeProvider::new();
    let mut issue = fake.issue(&IssueKey::parse("ACME-5")).await.unwrap();
    let mut second = issue.attachments[0].clone();
    second.name = "second.png".into();
    second.url = "fake://shot/second".into();
    issue.attachments.push(second);
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(IssueDetail {
        issue,
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    })));
    press(&mut app, "gi");
    assert_eq!(
        find_at(&mut app, (140, 40), "Loading…").map(|(_, y)| y),
        Some(1 + (40 - 1 - 2) / 2)
    );
    press(&mut app, "l");
    assert!(screen(&mut app, 140, 40).contains("second.png · 47 KB · 2/2"));
    press(&mut app, "h");
    assert!(screen(&mut app, 140, 40).contains("· 1/2"));
    press(&mut app, "5l");
    assert!(screen(&mut app, 140, 40).contains("· 2/2"), "the last at most");
}

#[tokio::test]
async fn the_picker_preview_scrolls_down_and_back_by_counts() {
    let mut app = loaded().await;
    press(&mut app, "<Space>flogin");
    settle(&mut app);
    press(&mut app, "<Esc>");
    let top = screen(&mut app, 150, 40);
    press(&mut app, "<C-d><C-u>");
    assert_eq!(screen(&mut app, 150, 40), top, "back where it was");
    press(&mut app, "<C-d><C-d>");
    let twice = screen(&mut app, 150, 40);
    assert_ne!(twice, top);
    press(&mut app, "2<C-u>2<C-d>");
    assert_eq!(screen(&mut app, 150, 40), twice, "a count scrolls as far as the keys");
}

#[tokio::test]
async fn recalling_a_remote_search_searches_it_again() {
    use kolum_domain::IssueSearch;
    let mut app = loaded().await;
    press(&mut app, "<Space>Fsso");
    app.on_timeout(Instant::now() + std::time::Duration::from_secs(5));
    let id = last_search(&mut app);
    let query = kolum_app::parse_query("sso");
    let hits = FakeProvider::new().search(&query, None).await.unwrap().items;
    app.on_event(Event::SearchResults { id, result: Ok(hits) });
    settle(&mut app);
    press(&mut app, "<CR><Esc><Space>F<Up>");
    let due = app.deadline().unwrap();
    assert!(due > Instant::now(), "after the pause for typing, not at once");
    assert!(screen(&mut app, 150, 40).contains("searching…"), "and it says so");
    app.on_timeout(Instant::now() + std::time::Duration::from_secs(5));
    let searched: Vec<String> = app
        .take_effects()
        .into_iter()
        .filter_map(|e| match e {
            Effect::Send(Command::Search { query, .. }) => Some(format!("{query:?}")),
            _ => None,
        })
        .collect();
    assert!(searched.last().is_some_and(|q| q.contains("sso")), "{searched:?}");
}

#[tokio::test]
async fn a_count_scrolls_the_issue_as_far_as_the_keys() {
    let mut once = loaded().await;
    press(&mut once, "ll<CR>");
    screen(&mut once, 100, 20);
    let mut twice = loaded().await;
    press(&mut twice, "ll<CR>");
    screen(&mut twice, 100, 20);
    press(&mut once, "2<C-d>");
    press(&mut twice, "<C-d><C-d>");
    assert_eq!(screen(&mut once, 100, 20), screen(&mut twice, 100, 20));
}

/// The swimlanes tab in force is lit, and so is the rule under it alone.
#[tokio::test]
async fn the_swimlanes_tab_in_force_is_lit_with_the_rule_under_it() {
    let mut app = loaded().await;
    press(&mut app, "s");
    let accent = app.theme().accent;
    let (epic, _) = find_at(&mut app, (150, 40), "Epic").unwrap();
    let (none, _) = find_at(&mut app, (150, 40), "No lanes").unwrap();
    let buf = buffer(&mut app, 150, 40);
    assert_eq!((buf[(epic, 0)].fg, buf[(epic, 1)].fg), (accent, accent));
    assert_ne!(buf[(none, 1)].fg, accent, "the other tabs' rule is not lit");
}

#[tokio::test]
async fn the_chosen_proposal_is_highlighted_and_kept_in_sight() {
    let mut app = loaded().await;
    press(&mut app, ":<Tab>");
    let theme = app.theme().clone();
    let buf = buffer(&mut app, 120, 12);
    let lit_rows: Vec<u16> =
        (0..12).filter(|&y| (0..120).any(|x| buf[(x, y)].bg == theme.selection)).collect();
    assert!(lit_rows.len() >= 2, "the chosen one and the status bar: {lit_rows:?}");
    let corner = (0..12u16)
        .find_map(|y| (0..120u16).find(|&x| buf[(x, y)].symbol() == "╭").map(|x| (x, y)))
        .unwrap();
    assert_eq!(buf[corner].fg, theme.border, "a list, not a focused view");
    let proposal_rows = |buf: &ratatui::buffer::Buffer| -> Vec<(u16, String)> {
        let (x0, _) = corner;
        (0..11u16)
            .filter(|&y| buf[(x0 + 1, y)].bg == theme.selection)
            .map(|y| (y, (x0 + 2..120).map(|x| buf[(x, y)].symbol()).collect::<String>()))
            .collect()
    };
    let lit = proposal_rows(&buf);
    assert_eq!(lit.len(), 1, "the chosen one alone: {lit:?}");
    press(&mut app, &"<Tab>".repeat(12));
    let buf = buffer(&mut app, 120, 12);
    let typed: String = (0..120).map(|x| buf[(x, 11)].symbol()).collect();
    let chosen = typed.split(':').nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    let lit = proposal_rows(&buf);
    assert_eq!(lit.len(), 1, "{lit:?}");
    assert!(lit[0].1.trim_start().starts_with(&chosen), "scrolled to {chosen}: {lit:?}");
}

#[tokio::test]
async fn the_help_page_is_a_focused_view() {
    let mut app = loaded().await;
    press(&mut app, "?");
    let theme = app.theme().clone();
    let buf = buffer(&mut app, 120, 40);
    let corner = (0..40u16)
        .find_map(|y| (0..120u16).find(|&x| buf[(x, y)].symbol() == "╭").map(|x| (x, y)))
        .unwrap();
    assert_eq!(buf[corner].fg, theme.border_focus);
}

#[tokio::test]
async fn a_one_row_terminal_keeps_the_status_bar_and_three_rows_the_rule() {
    let mut app = loaded().await;
    assert!(screen(&mut app, 80, 1).contains("NORMAL"));
    assert!(screen(&mut app, 80, 3).lines().nth(1).is_some_and(|l| l.contains("━")));
}

#[tokio::test]
async fn half_a_page_of_a_one_row_help_page_is_still_a_row() {
    let mut app = loaded().await;
    press(&mut app, "?");
    let rows_inside = |buf: &ratatui::buffer::Buffer, h: u16| {
        let row = |c: &str| (0..h).find(|&y| (0..80u16).any(|x| buf[(x, y)].symbol() == c));
        row("╰").zip(row("╭")).map(|(b, t)| b - t - 1)
    };
    let height = (3..12u16).find(|&h| rows_inside(&buffer(&mut app, 80, h), h) == Some(1)).unwrap();
    let before = screen(&mut app, 80, height);
    press(&mut app, "<C-d>");
    assert_ne!(screen(&mut app, 80, height), before, "one row on");
}

/// An issue opened that is not on the board (an epic, read by `gp`):
/// its transitions leave out the status it is in, as a card's do.
#[tokio::test]
async fn an_issue_off_the_board_is_moved_from_where_it_is() {
    use kolum_domain::IssueReader;
    let fake = FakeProvider::new();
    let parent = fake.issue(&IssueKey::parse("ACME-5")).await.unwrap().parent.unwrap().key;
    let mut app = loaded().await;
    press(&mut app, "ll<CR>gp");
    app.on_event(Event::IssueLoaded(std::sync::Arc::new(IssueDetail {
        issue: fake.issue(&parent).await.unwrap(),
        comments: vec![],
        activity: vec![],
        layout: None,
        children: vec![],
        external_links: None,
    })));
    app.take_effects();
    press(&mut app, "t");
    let epic = fake.issue(&parent).await.unwrap();
    let mut event = transitions_event(parent.as_str()).await;
    if let Event::Transitions { result: Ok(ts), .. } = &mut event {
        let mut to_itself = ts[0].clone();
        to_itself.to.id = epic.status.id.clone();
        to_itself.name = "Stay put".into();
        ts.push(to_itself);
    }
    app.on_event(event);
    settle(&mut app);
    let shown = screen(&mut app, 150, 40);
    assert!(shown.contains(&format!("Move {parent}")), "{shown}");
    assert!(!shown.contains("Stay put"), "not to where it already is");
}

#[tokio::test]
async fn half_a_page_up_counts_too() {
    let mut once = loaded().await;
    press(&mut once, "ll<CR>");
    screen(&mut once, 100, 20);
    press(&mut once, "G2<C-u>");
    let mut twice = loaded().await;
    press(&mut twice, "ll<CR>");
    screen(&mut twice, 100, 20);
    press(&mut twice, "G<C-u><C-u>");
    assert_eq!(screen(&mut once, 100, 20), screen(&mut twice, 100, 20));
}

#[tokio::test]
async fn the_picker_preview_starts_at_the_top() {
    let mut app = loaded().await;
    press(&mut app, "<Space>flogin");
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("After the SSO redirect"));
}

#[tokio::test]
async fn the_first_preview_starts_at_its_top() {
    let mut app = loaded().await;
    press(&mut app, "<Space>f");
    settle(&mut app);
    press(&mut app, "<Esc>");
    let first = screen(&mut app, 150, 40);
    press(&mut app, "jk");
    assert_eq!(screen(&mut app, 150, 40), first, "as after moving back to it");
}

/// A prefix that changes what is searched (`#bug`) empties the list until
/// the matcher has the new candidates: no stale match is shown.
#[tokio::test]
async fn a_new_scope_shows_no_stale_matches() {
    let mut app = loaded().await;
    press(&mut app, "<Space>flogin");
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("Login times out"));
    press(&mut app, "<BS><BS><BS><BS><BS>#story ");
    let shown = screen(&mut app, 150, 40);
    assert!(!shown.contains("┃ ACME-5 Login"), "not before it matched: {shown}");
    settle(&mut app);
    assert!(screen(&mut app, 150, 40).contains("Story"), "the stories, once matched");
}

/// A theme file named like a command is never previewed while the
/// command line steps through commands: only `:theme`'s argument is one.
#[tokio::test]
async fn a_command_named_like_a_theme_file_is_not_previewed() {
    let dir = std::env::temp_dir().join(format!("kolum-themes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("quit.toml"), "base = \"gruvbox\"\n").unwrap();
    let mut settings = settings();
    settings.themes_dir = Some(dir.clone());
    let mut app = loaded_with(settings).await;
    let before = app.theme().clone();
    press(&mut app, ":qu<Tab>");
    assert_eq!(app.theme(), &before);
    press(&mut app, "<Esc>:theme qu<Tab>");
    assert_ne!(app.theme(), &before, "as a theme, it is");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn nothing_is_lit_under_the_header_before_the_board_arrives() {
    let mut app = App::new(settings(), Arc::new(|| {}));
    let accent = app.theme().accent;
    let buf = buffer(&mut app, 80, 10);
    assert!((0..80).all(|x| buf[(x, 1)].fg != accent), "no tab, no lit rule");
}
