//! The screen: what has the focus, what a key does there, and drawing it.
//!
//! [`App`] is a state machine with no I/O. Keys and service events go in;
//! drawing and a list of [`Effect`]s for the event loop come out. That is
//! what lets the tests drive it exactly as the binary does.

pub mod board;
mod complete;
mod confirm;
mod detail;
mod glyph;
mod help;
pub mod input;
mod jumps;
pub mod picker;
mod rich;
mod search;
mod sources;
#[cfg(test)]
mod test_support;
mod text;

use crate::config::{PickerLayout, Swimlanes, UiConfig};
use crate::keymap::{Action, Context, Key, Keymap, Layers, Outcome, Resolver};
use crate::theme::{self, Theme};
use board::{BoardView, DrawCtx};
use confirm::Confirming;
use detail::DetailView;
use input::Input;
use kolum_app::{
    ActionOffer, Choice, Command, Event, IssueDetail, description_update, merge_drafts, titled,
};
use kolum_domain::{ActionKind, IssueAction, IssueKey, User};
use picker::{AnyPicker, Pick, Picker, Waker};
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use std::cell::Cell;
use std::path::PathBuf;
use std::time::Instant;
use text::width;

/// What the event loop does on the app's behalf.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Send(Command),
    Copy(String),
    Open(String),
    /// The board toggles changed: keep them for the next run.
    SaveState(crate::config::UiState),
    /// Hand the terminal to `$EDITOR` with this text, and give the result
    /// to [`App::on_edited`].
    Edit {
        purpose: EditPurpose,
        text: String,
    },
}

/// What an `$EDITOR` session was for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditPurpose {
    Comment(IssueKey),
    /// One's own comment `id` of the issue, which read `from` as Markdown.
    EditComment {
        key: IssueKey,
        id: String,
        from: String,
    },
    /// The title and the description, as `# Title` then Markdown, edited
    /// from `from`, the same: what moved is sent against it.
    Describe {
        key: IssueKey,
        from: String,
    },
    /// A new issue of this type in this project.
    Create {
        project: String,
        kind: kolum_domain::IssueType,
    },
    /// One rich text field, alone.
    Field {
        key: IssueKey,
        field: kolum_domain::EditableField,
    },
}

/// What waits on the read of an issue, to know its description as it is.
enum AfterRead {
    /// `e`: its editor opens.
    Describe,
    /// A description back from `$EDITOR`, edited from `from`: saved, unless
    /// it moved meanwhile.
    Save { from: String, text: String },
}

/// A comment held while its `@names` are found, the first in `names`
/// being asked for, or chosen in the picker when `choosing`.
struct Mentioning {
    key: IssueKey,
    text: kolum_domain::RichText,
    /// The comment it is the new body of, when it edits one, and the text
    /// as written.
    edit: Option<(String, String)>,
    names: Vec<String>,
    /// Named by no one: they go as written.
    left: Vec<String>,
    choosing: bool,
}

/// What can be done to these issues, asked for a key's action on them or,
/// with no `kind`, for the menu.
struct Asked {
    keys: Vec<IssueKey>,
    kind: Option<ActionKind>,
    /// A key came since: it was typed at what was on screen then, so it
    /// must not answer a box.
    typed: bool,
}

/// An issue's pictures, and the one on screen.
struct Viewer {
    pictures: Vec<kolum_domain::Attachment>,
    at: usize,
}

/// A row of `E`'s picker.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldEntry {
    /// Through the transitions, as `t` does.
    Status,
    Field(kolum_domain::EditableField),
}

/// How long after a change of yours the board syncs: time for Jira's
/// automations to run on it.
const AFTER_WRITE: std::time::Duration = std::time::Duration::from_secs(5);

/// How often the picker's spinner turns.
const SPIN: std::time::Duration = std::time::Duration::from_millis(80);

/// Everything from here down is instructions, not content.
const MARKER: &str = "<!-- kolum:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    Command,
    Filter,
    /// A value for the field `App::field_prompt` names.
    Field,
}

struct Prompt {
    kind: PromptKind,
    input: Input,
    /// The line the proposals are for: what was typed, not what Tab wrote.
    typed: String,
    /// The proposal Tab last wrote in.
    chosen: Option<usize>,
    hidden: bool,
    themes: Vec<String>,
}

impl Prompt {
    fn new(kind: PromptKind, input: Input, themes: Vec<String>) -> Self {
        let typed = input.text().to_string();
        Prompt { kind, input, typed, chosen: None, hidden: false, themes }
    }

    /// The `/` line, holding `text`: over the help page when it is open,
    /// the board otherwise.
    fn filter(text: &str) -> Self {
        let mut input = Input::default();
        input.set(text);
        Prompt::new(PromptKind::Filter, input, vec![])
    }

    fn proposals(&self) -> (usize, Vec<complete::Proposal>) {
        match self.kind {
            PromptKind::Command => complete::proposals(&self.typed, &self.themes),
            PromptKind::Filter | PromptKind::Field => Default::default(),
        }
    }

    /// Proposals for the line as it now is.
    fn retype(&mut self) {
        self.typed = self.input.text().to_string();
        self.chosen = None;
        self.hidden = false;
    }

    /// Writes in the next or the previous proposal; a lone one is taken at
    /// once, so what follows it is proposed. Returns the theme written in.
    fn walk(&mut self, step: isize) -> Option<String> {
        let (start, list) = self.proposals();
        let n = list.len() as isize;
        if n == 0 {
            return None;
        }
        let i = match self.chosen {
            Some(i) => (i as isize + step).rem_euclid(n),
            None if step.is_positive() => 0,
            None => n - 1,
        } as usize;
        // Only `:theme`'s argument is a theme; a command is never read as one.
        let is_theme = start > 0;
        self.input.set(&format!("{}{}", &self.typed[..start], list[i].text));
        self.hidden = false;
        if n == 1 {
            self.retype()
        } else {
            self.chosen = Some(i)
        }
        is_theme.then(|| list[i].text.clone())
    }
}

/// What has the focus, topmost first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Confirm,
    Help,
    Picker,
    Prompt,
    Viewer,
    Detail,
    Board,
}

/// Everything the app is built from, read from the config by the binary.
pub struct Settings {
    pub keymap: Keymap,
    pub theme_name: String,
    pub themes_dir: Option<PathBuf>,
    pub theme_overrides: toml::Table,
    pub ui: UiConfig,
    pub picker_layout: PickerLayout,
    /// Shown in a box at start until a key is pressed.
    pub problems: Vec<String>,
    /// The board to open; the provider's first when `None`.
    pub board: Option<kolum_domain::BoardId>,
    /// The provider takes writes. When it does not, write actions say so
    /// instead of failing at the provider.
    pub writable: bool,
    /// How this terminal draws pictures; `None` draws none.
    pub images: Option<ratatui_image::picker::Picker>,
    /// How long typing must pause before a remote search goes out.
    pub remote_debounce: std::time::Duration,
    /// `ui.filter` is one applied in an earlier run, not the config's.
    pub filter_applied: bool,
    /// The issue a pasted link points at, as the provider reads its links.
    pub issue_at: IssueAt,
    /// The provider makes and removes links between issues.
    pub links: bool,
    /// A comment's `@name` is made a mention: see [`Capability::Mentions`].
    ///
    /// [`Capability::Mentions`]: kolum_domain::Capability::Mentions
    pub mentions: bool,
    /// The provider says what can be done to an issue as a whole, and does
    /// it.
    pub actions: bool,
}

pub type IssueAt = std::sync::Arc<dyn Fn(&str) -> Option<IssueKey> + Send + Sync>;

impl Settings {
    /// What the config says, with no board picked yet, nothing else to
    /// report, and no writes until the provider says it takes them.
    pub fn from_config(config: &crate::config::Config, keymap: Keymap) -> Self {
        Settings {
            keymap,
            theme_name: config.ui.theme.clone(),
            themes_dir: None,
            theme_overrides: config.theme.overrides.clone(),
            ui: config.ui.clone(),
            picker_layout: config.picker.layout,
            problems: vec![],
            board: None,
            writable: false,
            images: None,
            remote_debounce: std::time::Duration::from_millis(config.picker.remote_debounce_ms),
            filter_applied: false,
            issue_at: std::sync::Arc::new(|_| None),
            links: false,
            mentions: false,
            actions: false,
        }
    }
}

/// A run with no config file.
impl Default for Settings {
    fn default() -> Self {
        Settings::from_config(&crate::config::Config::default(), Keymap::defaults())
    }
}

pub struct App {
    keymap: Keymap,
    resolver: Resolver,
    theme: Theme,
    theme_name: String,
    themes_dir: Option<PathBuf>,
    theme_overrides: toml::Table,
    /// The theme in force before the theme picker began previewing.
    theme_before_preview: Option<(String, Theme)>,
    ui: UiConfig,
    picker_layout: PickerLayout,
    me: Option<User>,
    board: BoardView,
    detail: Option<DetailView>,
    picker: Option<Box<dyn AnyPicker>>,
    last_picker: Option<Box<dyn AnyPicker>>,
    history: Vec<String>,
    history_pos: Option<usize>,
    help: Option<u16>,
    help_page: Cell<u16>,
    prompt: Option<Prompt>,
    problems: Vec<String>,
    message: Option<(String, Level)>,
    effects: Vec<Effect>,
    waker: Waker,
    /// The board on screen is the cached copy; the sync is still out.
    board_cached: bool,
    /// The latest remote search sent; replies to any other are stale.
    search_id: u64,
    /// When the pending remote search goes out, once typing pauses.
    search_due: Option<Instant>,
    /// The field the bottom line is typing a value for.
    field_prompt: Option<(IssueKey, kolum_domain::EditableField)>,
    /// `gi`'s pictures, over the issue.
    viewer: Option<Viewer>,
    /// The help page's `/` filter.
    help_filter: String,
    /// The sprint field waiting for the board's sprints.
    sprint_for: Option<(IssueKey, kolum_domain::EditableField)>,
    /// The board as it was asked for: its cache goes by that.
    board_asked: Option<kolum_domain::BoardId>,
    /// When the board next syncs on its own.
    sync_due: Option<Instant>,
    /// The field layout of each project's issue types, by `layout_key`: an
    /// issue opens with its type's before its own arrive.
    layouts: std::collections::BTreeMap<String, kolum_domain::FieldLayout>,
    /// The last full read of each issue, opened or prefetched: it opens from
    /// there, comments and history included, rather than from the board's
    /// copy, which lacks fields.
    read: std::collections::HashMap<IssueKey, std::sync::Arc<IssueDetail>>,
    /// Waiting on a read of this issue: `e` with none as new as the board's
    /// copy, or a description's save, which reads the issue right before.
    describe_after: Option<(IssueKey, AfterRead)>,
    /// Read for a picker's preview this session: asked once, even if it fails.
    previewed: std::collections::HashSet<IssueKey>,
    /// Descriptions not saved, as their read failed: `from` and the text,
    /// which the next `e` on the issue opens.
    drafts: std::collections::HashMap<IssueKey, (String, String)>,
    /// The saves of `e` on their way, by write: `from` and the text, kept
    /// as a draft if the provider refuses them.
    saving: std::collections::HashMap<u64, (String, String)>,
    remote_debounce: std::time::Duration,
    /// The board filter is one applied, kept for the next run; until then
    /// the config's starts each.
    filter_applied: bool,
    /// The time of the key being handled, for the debounce.
    now: Instant,
    /// The number of the last board request sent.
    board_request: u64,
    /// The board as the provider last sent it; `board` shows it with the
    /// writes in flight on top.
    latest: Option<kolum_app::BoardSnapshot>,
    /// The writes not yet seen in a board the provider sent.
    pending: kolum_app::Pending,
    /// A new issue, highlighted once a sync brings it to the board.
    /// With the last board asked for then: the next one says.
    created: Option<(IssueKey, u64)>,
    /// Transitions asked for these issues; `Some(column)` when they are
    /// for a move into that column.
    awaiting: Option<(Vec<IssueKey>, Option<usize>)>,
    writable: bool,
    /// An issue asked to be opened that is neither on the board nor read,
    /// where to show it, and whether a step back (`true`) or forward
    /// through the issues left asked for it: it opens when it has been
    /// read, and one such step that cannot be read gives way to the next.
    opening: Option<(jumps::Spot, Option<bool>)>,
    /// The views left, for `<C-o>` and `<C-i>`.
    jumps: jumps::Jumps,
    /// The card a step back to another board left highlighted: it is
    /// highlighted again once that board arrives.
    card_after: Option<(kolum_domain::BoardId, IssueKey)>,
    images: Option<ratatui_image::picker::Picker>,
    /// Avatars by URL: asked for, drawn, or not to be had.
    avatars: std::collections::HashMap<String, Avatar>,
    issue_at: IssueAt,
    links: bool,
    mentions: bool,
    actions: bool,
    /// What can be done to issues, asked for and not answered yet: one per
    /// key, as a card may be watched right after another.
    acting: Vec<Asked>,
    /// The actions sent and not answered yet, by their op.
    doing: std::collections::HashMap<u64, (IssueKey, ActionKind)>,
    /// A deletion to say yes or no to, over everything else.
    confirming: Option<Confirming>,
    /// A comment back from `$EDITOR` whose `@names` are being found.
    mentioning: Option<Mentioning>,
    /// The kinds of link, once read.
    link_types: Option<Vec<kolum_domain::LinkType>>,
    pub quit: bool,
}

fn names(keys: &[IssueKey]) -> String {
    keys.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")
}

/// A picture ready to draw, if it is.
fn ready(p: Option<&mut Avatar>) -> Option<&mut ratatui_image::protocol::StatefulProtocol> {
    match p {
        Some(Avatar::Ready(protocol)) => Some(protocol.as_mut()),
        _ => None,
    }
}

enum Avatar {
    Loading,
    Ready(Box<ratatui_image::protocol::StatefulProtocol>),
    Failed,
}

impl App {
    /// Asks for the board straight away.
    pub fn new(settings: Settings, waker: Waker) -> Self {
        let mut problems = settings.problems;
        let theme = match Theme::load(&settings.theme_name, settings.themes_dir.as_deref()) {
            Ok((mut theme, mut p)) => {
                p.extend(theme.apply(&settings.theme_overrides, "[theme.overrides]"));
                problems.extend(p);
                theme
            }
            Err(e) => {
                problems.push(format!("ui.theme: {e}"));
                Theme::builtin("dark").expect("dark is built in")
            }
        };
        let mut board = BoardView::default();
        board.hide_empty = settings.ui.hide_empty_columns;
        board.set_swimlanes(settings.ui.swimlanes);
        board.set_filter(settings.ui.filter.clone());
        App {
            keymap: settings.keymap,
            resolver: Resolver::default(),
            theme,
            theme_name: settings.theme_name,
            themes_dir: settings.themes_dir,
            theme_overrides: settings.theme_overrides,
            theme_before_preview: None,
            ui: settings.ui,
            picker_layout: settings.picker_layout,
            me: None,
            board,
            detail: None,
            picker: None,
            last_picker: None,
            history: vec![],
            history_pos: None,
            help: None,
            help_page: Cell::new(10),
            prompt: None,
            problems,
            message: None,
            effects: vec![Effect::Send(Command::LoadBoard(settings.board.clone(), 1))],
            board_request: 1,
            board_asked: settings.board.clone(),
            sync_due: None,
            waker,
            board_cached: false,
            search_id: 0,
            search_due: None,
            field_prompt: None,
            sprint_for: None,
            viewer: None,
            help_filter: String::new(),
            layouts: Default::default(),
            read: Default::default(),
            describe_after: None,
            doing: Default::default(),
            previewed: Default::default(),
            drafts: Default::default(),
            saving: Default::default(),
            remote_debounce: settings.remote_debounce,
            filter_applied: settings.filter_applied,
            now: Instant::now(),
            latest: None,
            pending: kolum_app::Pending::default(),
            created: None,
            awaiting: None,
            writable: settings.writable,
            opening: None,
            jumps: Default::default(),
            card_after: None,
            images: settings.images,
            avatars: std::collections::HashMap::new(),
            issue_at: settings.issue_at,
            links: settings.links,
            mentions: settings.mentions,
            actions: settings.actions,
            acting: vec![],
            confirming: None,
            mentioning: None,
            link_types: None,
            quit: false,
        }
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// The next moment something happens without a key: a sequence
    /// times out, a debounced search goes out, or the spinner turns.
    pub fn deadline(&self) -> Option<Instant> {
        let spin = self.picker.as_ref().filter(|p| p.is_loading()).map(|_| self.now + SPIN);
        [self.resolver.deadline(), self.search_due, spin, self.sync_due].into_iter().flatten().min()
    }

    fn load_board(&mut self, id: kolum_domain::BoardId) {
        self.card_after = None;
        self.board_asked = Some(id.clone());
        self.ask_board(|n| Command::LoadBoard(Some(id), n));
    }

    /// A board request, under the next number.
    fn ask_board(&mut self, command: impl FnOnce(u64) -> Command) {
        self.board_request += 1;
        self.effects.push(Effect::Send(command(self.board_request)));
    }

    /// The next sync on its own, `sync_secs` from `now`; none at 0.
    fn next_sync(&self, now: Instant) -> Option<Instant> {
        let every = self.ui.sync_secs;
        (every > 0).then(|| now + std::time::Duration::from_secs(every))
    }

    /// What changed on the board; a change of yours on its way shows over it.
    fn sync_board(&mut self, now: Instant) {
        let id = self.board_asked.clone();
        self.ask_board(|n| Command::SyncBoard(id, n));
        self.sync_due = self.next_sync(now);
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// The highlighted card on the board.
    pub fn selected_issue(&self) -> Option<&IssueKey> {
        self.board.selected().map(|i| &i.key)
    }

    /// The issue open in the detail view.
    pub fn open_issue(&self) -> Option<&IssueKey> {
        self.detail.as_ref().map(|d| &d.issue().key)
    }

    /// The config's problems are not a focus: the first key closes them,
    /// before any binding.
    fn focus(&self) -> Focus {
        if self.confirming.is_some() {
            Focus::Confirm
        } else if self.prompt.is_some() {
            // Over the help page too: `/` there filters it.
            Focus::Prompt
        } else if self.help.is_some() {
            Focus::Help
        } else if self.picker.is_some() {
            Focus::Picker
        } else if self.viewer.is_some() {
            Focus::Viewer
        } else if self.detail.is_some() {
            Focus::Detail
        } else {
            Focus::Board
        }
    }

    /// The contexts in force, most specific first, and whether keys type.
    fn contexts(&self) -> (Vec<Context>, bool) {
        match self.focus() {
            Focus::Confirm => (vec![Context::Confirm], false),
            Focus::Help => (vec![Context::Help, Context::Global], false),
            Focus::Picker => self.picker_contexts(),
            Focus::Prompt => (vec![Context::Command], true),
            Focus::Viewer => (vec![Context::Viewer, Context::Global], false),
            Focus::Detail => (vec![Context::Detail, Context::Global], false),
            Focus::Board => (self.board_contexts(), false),
        }
    }

    /// Typing in the picker: its typing keys first.
    fn picker_contexts(&self) -> (Vec<Context>, bool) {
        if self.picker.as_ref().is_some_and(|p| p.is_insert()) {
            (vec![Context::PickerInsert, Context::Picker], true)
        } else {
            (vec![Context::Picker], false)
        }
    }

    /// A visual range: its keys first.
    fn board_contexts(&self) -> Vec<Context> {
        let visual = self.board.visual.is_some().then_some(Context::Visual);
        visual.into_iter().chain([Context::Board, Context::Global]).collect()
    }

    pub fn on_key(&mut self, key: Key, now: Instant) {
        if !self.problems.is_empty() {
            self.problems.clear();
            return;
        }
        self.typed_since();
        if self.confirming.as_ref().is_some_and(|c| !c.listens(now)) {
            return;
        }
        self.now = now;
        if self.resolver.is_idle() {
            self.message = None;
        }
        let (contexts, text) = self.contexts();
        let layers =
            Layers { tables: contexts.iter().map(|&c| self.keymap.table(c)).collect(), text };
        let outcome = self.resolver.feed(key, &layers, now, self.keymap.timeout);
        self.apply(outcome);
    }

    /// What was asked for before this key or paste must not open a box it
    /// could answer.
    fn typed_since(&mut self) {
        for asked in &mut self.acting {
            asked.typed = true;
        }
    }

    /// Text the terminal pasted: typed into the picker or the bottom line,
    /// a link there as its key; on the board or in an issue, the issue it
    /// names opens, as `<CR>` would.
    /// A paste ends the keys typed so far, as any other event would; with
    /// the config's problems shown, it only closes them, as a key does. It
    /// answers no question.
    pub fn on_paste(&mut self, text: &str, now: Instant) {
        if !self.problems.is_empty() {
            return self.problems.clear();
        }
        self.typed_since();
        if self.confirming.is_some() {
            return;
        }
        self.now = now;
        self.resolver = Resolver::default();
        self.message = None;
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        match self.focus() {
            Focus::Picker => {
                let text = self.picker_paste(text);
                self.type_paste(&text)
            }
            Focus::Prompt => self.type_paste(&text),
            Focus::Board | Focus::Detail => match pasted(&text, &*self.issue_at) {
                Ok(key) => self.open_picked(key),
                Err(why) => self.say(why, Level::Warn),
            },
            Focus::Confirm | Focus::Help | Focus::Viewer => {
                self.say("Paste a link or a key on the board or in an issue", Level::Info)
            }
        }
    }

    /// In a picker, a link is the key of its issue, which finds it.
    fn picker_paste(&mut self, text: String) -> String {
        if let Some(p) = &mut self.picker {
            p.set_insert(true);
        }
        (self.issue_at)(&text).map_or(text, |key| key.to_string())
    }

    /// As if typed.
    fn type_paste(&mut self, text: &str) {
        for c in text.chars() {
            self.type_key(Key::char(c));
        }
    }

    pub fn on_timeout(&mut self, now: Instant) {
        self.now = now;
        if let Some(p) = &mut self.picker {
            p.spin();
        }
        if self.search_due.is_some_and(|due| now >= due) {
            self.search();
        }
        if self.sync_due.is_some_and(|due| now >= due) {
            self.sync_board(now);
        }
        let (contexts, text) = self.contexts();
        let layers =
            Layers { tables: contexts.iter().map(|&c| self.keymap.table(c)).collect(), text };
        if let Some(outcome) = self.resolver.on_timeout(&layers, now) {
            self.apply(outcome);
        }
    }

    fn apply(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Fire { action, count } => self.dispatch(action, count),
            // A box open over a text field keeps what it does not take.
            Outcome::Unhandled(key) if self.confirming.is_none() => self.type_key(key),
            Outcome::Unhandled(_) | Outcome::Pending | Outcome::Dropped => {}
        }
        self.preview_hovered();
    }

    /// A key no binding took, for whichever text field has the focus.
    fn type_key(&mut self, key: Key) {
        if let Some(picker) = &mut self.picker {
            if picker.is_insert() {
                picker.type_key(key);
                self.history_pos = None;
                if picker.is_remote() {
                    picker.set_loading(true);
                    self.search_due = Some(self.now + self.remote_debounce);
                }
            }
        } else if let Some(prompt) = &mut self.prompt
            && prompt.input.handle(key)
        {
            prompt.retype();
            if prompt.kind == PromptKind::Filter {
                let text = prompt.input.text().to_string();
                self.set_filter(text);
            }
        }
    }

    /// A flat routing: each event to the one handler that takes it.
    pub fn on_event(&mut self, event: Event) {
        match event {
            Event::FieldLayouts(kept) => self.layouts.extend(kept),
            // The copies that won, which the service decides.
            Event::ReadIssues(read) => {
                self.read.extend(read.into_iter().map(|d| (d.issue.key.clone(), d)))
            }
            Event::Me(user) => self.set_me(user),
            Event::BoardLoaded { snapshot, fresh, request } => {
                self.board_loaded(snapshot, fresh, request)
            }
            Event::IssueLoaded(detail) => self.issue_loaded(detail),
            Event::Boards(boards) => self.open_picker(Box::new(Picker::new(
                sources::BoardChoice { boards },
                self.waker.clone(),
            ))),
            Event::SearchResults { id, result } => self.search_results(id, result),
            Event::Transitions { key, result } => self.on_transitions(key, result),
            Event::EditableFields { key, result } => self.open_field_picker(key, result),
            Event::LinkTypes { key, result } => self.open_relation_picker(key, result),
            Event::Actions(read) => self.on_actions(read),
            Event::Deleted { op, keys } => self.deleted(op, &keys),
            Event::Sprints(result) => self.open_sprint_picker(result),
            Event::Written { op, key, issue } => self.written(op, key, issue.as_deref()),
            Event::WriteFailed { op, key, error } => self.write_failed(op, key, error),
            Event::Image { url, result } => self.image(url, result),
            Event::Users { name, result } => self.on_users(name, result),
            Event::Created(issue) => self.on_created(issue.key),
            Event::IssueLoadFailed { key, error } => self.read_failed(key, error),
            Event::Failed { what, error } => self.say_failed(format!("{what} failed: {error}")),
        }
    }

    fn set_me(&mut self, user: User) {
        self.board.set_me(user.id.clone());
        self.me = Some(user);
        self.board.clamp();
    }

    /// An issue read whole: kept; opened in place of the open issue if it
    /// was asked to be (`gp` waits on the parent there), else shown over
    /// the open one unless older. What waited on its read goes on once the
    /// detail shows it: a save shows over it.
    fn issue_loaded(&mut self, detail: std::sync::Arc<IssueDetail>) {
        let waited = self.keep_read(&detail);
        if let Some(p) = &mut self.picker {
            p.learn(detail.issue.clone());
        }
        if self.opening.as_ref().is_some_and(|(s, _)| s.key == detail.issue.key) {
            self.opened(detail);
        } else {
            self.read_again(detail);
        }
        if let Some((key, after)) = waited {
            self.read_done(key, after);
        }
    }

    /// The issue asked to be opened, read: it opens.
    fn opened(&mut self, detail: std::sync::Arc<IssueDetail>) {
        let spot = self.opening.take().map(|(spot, _)| spot);
        let spot = spot.unwrap_or_else(|| jumps::Spot::top(detail.issue.key.clone()));
        self.said_done(&opening(&detail.issue.key));
        let mut view = DetailView::new(detail.issue.clone());
        view.loaded = Some(detail);
        self.show_view(view, &spot);
    }

    /// The issue on screen, where `spot` says.
    fn show_view(&mut self, mut view: DetailView, spot: &jumps::Spot) {
        (view.scroll, view.tab) = (spot.scroll, spot.tab);
        self.detail = Some(view);
        self.viewer = None;
        self.show_detail();
        self.want_avatar();
    }

    /// The open issue read again; a read slower than a write's reply does
    /// not undo it.
    fn read_again(&mut self, detail: std::sync::Arc<IssueDetail>) {
        if let Some(d) = &mut self.detail
            && d.latest.key == detail.issue.key
            && kolum_app::supersedes(&detail.issue, &d.latest)
        {
            d.latest = detail.issue.clone();
            d.loaded = Some(detail);
            self.show_detail();
            self.want_avatar();
        }
    }

    /// The hits of the latest remote search, to the picker that asked;
    /// those of any other are stale.
    fn search_results(&mut self, id: u64, result: kolum_domain::Result<Vec<kolum_domain::Issue>>) {
        let latest = self.search_id;
        let Some(p) = self.picker.as_mut().filter(|p| p.is_remote() && id == latest) else {
            return;
        };
        match result {
            Ok(issues) => p.receive(issues),
            Err(error) => {
                p.set_loading(false);
                self.say(format!("search failed: {error}"), Level::Error);
            }
        }
    }

    /// A picture fetched, decoded for this terminal; one that cannot be is
    /// not asked for again.
    fn image(&mut self, url: String, result: kolum_domain::Result<Vec<u8>>) {
        let decoded = result.map_err(|e| e.to_string()).and_then(|bytes| {
            let picker = self.images.as_ref().ok_or("no pictures here")?;
            let image = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
            Ok(picker.new_resize_protocol(image))
        });
        let avatar = match decoded {
            Ok(protocol) => Avatar::Ready(Box::new(protocol)),
            Err(e) => {
                tracing::info!("avatar {url}: {e}");
                Avatar::Failed
            }
        };
        self.avatars.insert(url, avatar);
    }

    /// On the board if its query takes it in, which the sync says.
    fn on_created(&mut self, key: IssueKey) {
        self.sync_soon();
        self.say(format!("Created {key}"), Level::Info);
        self.created = Some((key, self.board_request));
    }

    /// The provider's board, the cached copy or a fresh one: what is
    /// shown is it, with the writes in flight on top.
    fn board_loaded(&mut self, snapshot: kolum_app::BoardSnapshot, fresh: bool, request: u64) {
        self.board_cached = !fresh;
        if fresh {
            self.fresh_board(request);
        }
        let snapshot = kolum_app::land(self.latest.as_ref(), snapshot);
        if let Some(d) = &mut self.detail
            && let Some(copy) = snapshot.issues.iter().find(|i| i.key == d.latest.key)
            && kolum_app::supersedes(copy, &d.latest)
        {
            kolum_app::refresh(&mut d.latest, copy);
        }
        let id = snapshot.board.id.clone();
        self.latest = Some(snapshot);
        self.show();
        if let Some((_, key)) = self.card_after.take_if(|(after, _)| *after == id) {
            self.board.select(&key);
        }
        // The first board asked for after it says whether the new issue is
        // on the board; a cached one, older than any, says nothing.
        if let Some((key, _)) = self.created.take_if(|(_, asked)| fresh && request > *asked)
            && self.board.has(&key)
        {
            self.board.select(&key);
        }
    }

    /// A board from the provider, not from the cache, answering `request`:
    /// the writes it holds are settled, and the next sync is due.
    fn fresh_board(&mut self, request: u64) {
        self.said_done(REFRESHING);
        self.pending.landed(request);
        if self.sync_due.is_none() {
            self.sync_due = self.next_sync(self.now);
        }
    }

    /// An issue read whole, kept; and what waited on its read, if anything.
    fn keep_read(&mut self, detail: &std::sync::Arc<IssueDetail>) -> Option<(IssueKey, AfterRead)> {
        if let Some(layout) = &detail.layout {
            self.layouts.insert(kolum_app::layout_key(&detail.issue), layout.clone());
        }
        self.read.insert(detail.issue.key.clone(), detail.clone());
        self.describe_after.take_if(|(key, _)| *key == detail.issue.key)
    }

    /// What waited on the read of this issue goes on.
    fn read_done(&mut self, key: IssueKey, after: AfterRead) {
        self.said_done(&reading(&key));
        match after {
            AfterRead::Describe => self.describe(key),
            AfterRead::Save { from, text } => self.save_read(key, from, text),
        }
    }

    /// A read that failed: nothing waits on it any more, and a description
    /// waiting on it to be saved is kept as a draft, for the next `e`.
    fn read_failed(&mut self, key: IssueKey, error: kolum_domain::DomainError) {
        if let Some((_, Some(back))) = self.opening.take_if(|(spot, _)| spot.key == key) {
            self.jump(back, 1);
        }
        self.say(format!("loading {key} failed: {error}"), Level::Error);
        let Some((_, AfterRead::Save { from, text })) =
            self.describe_after.take_if(|(waiting, _)| *waiting == key)
        else {
            return;
        };
        let why = format!("loading {key} failed: {error}; not saved, kept as a draft for `e`");
        self.say(why, Level::Error);
        self.keep_draft(key, (from, text));
    }

    /// Lets the picker take in finished matches. Called before each draw.
    pub fn tick(&mut self) {
        if let Some(p) = &mut self.picker {
            p.tick();
        }
        self.preview_hovered();
    }

    fn say(&mut self, text: impl Into<String>, level: Level) {
        self.message = Some((text.into(), level));
    }

    /// What the provider took. A refusal said since the last key stays:
    /// the answers to a range come in any order.
    fn say_done(&mut self, text: String) {
        if !matches!(self.message, Some((_, Level::Error))) {
            self.say(text, Level::Info);
        }
    }

    /// What failed, after what did since the last key: the sync that follows
    /// a refusal fails too when offline, and again.
    fn say_failed(&mut self, text: String) {
        let text = match self.message.take() {
            Some((before, Level::Error)) if before.contains(&text) => before,
            Some((before, Level::Error)) => format!("{before}; {text}"),
            _ => text,
        };
        self.say(text, Level::Error);
    }

    /// `said` goes once what it waited for has come, unless something else
    /// was said since.
    fn said_done(&mut self, said: &str) {
        if self.message.as_ref().is_some_and(|(text, _)| text == said) {
            self.message = None;
        }
    }

    fn unavailable(&mut self, action: Action) {
        self.say(format!("`{}` is not available here", action.name()), Level::Warn);
    }

    /// A flat routing: the actions that act wherever the focus is, then
    /// the others to whatever has the focus.
    fn dispatch(&mut self, action: Action, count: Option<u32>) {
        match action {
            Action::Quit => self.quit = true,
            Action::Close => self.close(),
            Action::Help => self.help = Some(0),
            Action::CommandLine => self.open_command_line(),
            Action::Refresh => self.refresh(),
            Action::PickerIssues => self.open_issue_picker(None),
            Action::PickerRemote => self.open_remote_picker(),
            Action::PickerBoards => self.list_boards(),
            Action::PickerCommands => self.open_command_picker(),
            Action::PickerThemes => self.open_theme_picker(),
            Action::PickerResume => self.resume_picker(),
            // Not under the help page: the issue would change behind it.
            Action::JumpBack | Action::JumpForward
                if matches!(self.focus(), Focus::Board | Focus::Detail) =>
            {
                self.jump(action == Action::JumpBack, count.unwrap_or(1))
            }
            _ => self.focused_action(action, count),
        }
    }

    fn focused_action(&mut self, action: Action, count: Option<u32>) {
        let n = i64::from(count.unwrap_or(1));
        match self.focus() {
            Focus::Confirm => self.confirmed(action),
            Focus::Help => self.help_action(action, n),
            Focus::Picker => self.picker_action(action, n),
            Focus::Prompt => self.prompt_action(action),
            Focus::Viewer => self.viewer_action(action, n),
            Focus::Detail => self.detail_action(action, count),
            Focus::Board => self.board_action(action, count),
        }
    }

    fn open_command_line(&mut self) {
        let themes = self.theme_names();
        self.prompt = Some(Prompt::new(PromptKind::Command, Input::default(), themes));
    }

    /// The whole board again, not only what changed.
    fn refresh(&mut self) {
        let id = self.board.snapshot().map(|s| s.board.id.clone());
        self.ask_board(|n| Command::ReloadBoard(id, n));
        self.say(REFRESHING, Level::Info);
    }

    fn open_remote_picker(&mut self) {
        self.open_issue_picker(None);
        self.toggle_source();
    }

    /// The board picker opens when the list arrives.
    fn list_boards(&mut self) {
        self.effects.push(Effect::Send(Command::LoadBoards));
        self.say("Listing the boards…", Level::Info);
    }

    fn open_command_picker(&mut self) {
        let source = sources::CommandSource::new(&self.keymap);
        self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
    }

    fn resume_picker(&mut self) {
        match self.last_picker.take() {
            Some(p) => self.picker = Some(p),
            None => self.say("No picker to reopen", Level::Info),
        }
    }

    /// Closes what is on top; on the bare board, quits.
    fn close(&mut self) {
        match self.focus() {
            Focus::Confirm => {
                self.confirming = None;
                self.say("Nothing deleted", Level::Info);
            }
            Focus::Help => self.help = None,
            Focus::Picker => {
                self.close_picker();
                // Esc on whom a name is: it stays as written.
                if self.mentioning.as_ref().is_some_and(|m| m.choosing) {
                    self.mentioned(None);
                }
            }
            Focus::Prompt => self.close_prompt(),
            Focus::Viewer => self.viewer = None,
            Focus::Detail => self.close_detail(),
            Focus::Board => self.quit = true,
        }
    }

    /// Closing the `/` line clears its filter.
    fn close_prompt(&mut self) {
        self.undo_theme_preview();
        if self.prompt.take().is_some_and(|p| p.kind == PromptKind::Filter) {
            self.set_filter(String::new());
            if self.filters_board() {
                self.save_filter();
            }
        }
    }

    /// A flat routing: the highlight's moves to the board, the rest to
    /// [`App::board_command`].
    fn board_action(&mut self, action: Action, count: Option<u32>) {
        let n = i64::from(count.unwrap_or(1));
        let b = &mut self.board;
        match action {
            Action::VisualMode => b.toggle_visual(),
            Action::NormalMode => b.visual = None,
            Action::Left => b.move_column(-n),
            Action::Right => b.move_column(n),
            Action::Down => b.move_card(n),
            Action::Up => b.move_card(-n),
            Action::Top => b.card_at(Some(count.map_or(0, |c| c as usize - 1))),
            Action::Bottom => b.card_at(count.map(|c| c as usize - 1)),
            Action::FirstColumn => b.column_edge(false),
            Action::LastColumn => b.column_edge(true),
            Action::HalfPageDown => b.move_card(b.half_page() * n),
            Action::HalfPageUp => b.move_card(-b.half_page() * n),
            Action::NextMatch => b.step_match(n),
            Action::PrevMatch => b.step_match(-n),
            _ => self.board_command(action, n),
        }
    }

    /// A flat routing: each action on the board to the one handler that
    /// does it; whatever else changes the issues targeted.
    fn board_command(&mut self, action: Action, n: i64) {
        match action {
            Action::ClearFilter => self.clear_board_filter(),
            Action::Filter => self.prompt = Some(Prompt::filter(self.board.filter())),
            Action::ToggleSwimlanes => self.toggle_swimlanes(),
            Action::ToggleEmptyColumns => self.toggle_empty_columns(),
            Action::OpenDetail => self.open_selected(),
            Action::CopyKey if self.board.visual.is_some() => self.copy_range(),
            Action::CopyKey | Action::CopyUrl | Action::OpenBrowser => {
                self.on_selected(|app, issue| app.issue_effect(action, &issue))
            }
            Action::OpenParent => self.on_selected(|app, issue| app.open_parent(&issue)),
            Action::Create => self.create(),
            Action::PickerUsers => self.open_people_picker(),
            Action::MoveCardDown => self.rank_card(n),
            Action::MoveCardUp => self.rank_card(-n),
            Action::MoveCardLeft => self.move_card(-n),
            Action::MoveCardRight => self.move_card(n),
            _ => self.on_targets(action),
        }
    }

    /// The highlighted card, or the visual range.
    fn on_targets(&mut self, action: Action) {
        let keys = self.board.take_targets();
        self.issue_action(action, keys);
    }

    fn open_selected(&mut self) {
        if let Some(key) = self.selected_issue().cloned() {
            self.open_detail(key);
        }
    }

    /// `then` on the highlighted card, when there is one.
    fn on_selected(&mut self, then: impl FnOnce(&mut Self, kolum_domain::Issue)) {
        if let Some(issue) = self.board.selected().cloned() {
            then(self, issue);
        }
    }

    fn clear_board_filter(&mut self) {
        self.board.set_filter(String::new());
        self.board.clamp();
        self.save_filter();
    }

    /// Everyone, me, then whoever has a card on the board by name, then no
    /// one; with how many cards each has, and those already shown flagged.
    fn open_people_picker(&mut self) {
        let cards = |n: usize| if n == 1 { "1 card".to_string() } else { format!("{n} cards") };
        let me = self.me.as_ref().map(|u| &u.id);
        let row = |(user, n): (Option<User>, usize)| match user {
            Some(u) if Some(&u.id) == me => {
                ("@me".into(), format!("{} (me)  {}", u.display_name, cards(n)))
            }
            Some(u) => (
                format!("@{}", u.display_name.replace(' ', "")),
                format!("{}  {}", u.display_name, cards(n)),
            ),
            None => ("@none".into(), format!("Unassigned  {}", cards(n))),
        };
        let everyone = (String::new(), "Everyone".to_string());
        let on_board = kolum_app::assignees(self.me.as_ref(), self.board_issues());
        let mut people: Vec<(String, String)> =
            std::iter::once(everyone).chain(on_board.into_iter().map(row)).collect();
        // Those already shown say so rather than being marked: with marks,
        // Enter would act on them and not on the person highlighted.
        let shown: Vec<&str> =
            self.board.filter().split_whitespace().filter(|w| w.starts_with('@')).collect();
        for (token, label) in &mut people {
            if shown.contains(&token.as_str()) {
                label.push_str("  · shown");
            }
        }
        let picker = Picker::new(sources::PeopleChoice { people }, self.waker.clone());
        self.open_picker(Box::new(picker));
    }

    /// The `@` part of the board filter becomes these people; the rest of
    /// what was typed stays.
    fn show_people(&mut self, tokens: &[String]) {
        let everyone = tokens.iter().any(String::is_empty);
        let mut words: Vec<&str> =
            self.board.filter().split_whitespace().filter(|w| !w.starts_with('@')).collect();
        if !everyone {
            words.extend(tokens.iter().map(String::as_str));
        }
        let filter = words.join(" ");
        self.board.set_filter(filter);
        self.board.clamp();
        self.save_filter();
        let msg = if everyone || tokens.is_empty() {
            "Everyone's cards".to_string()
        } else {
            format!("Cards of {}", tokens.join(" "))
        };
        self.say(msg, Level::Info);
    }

    fn toggle_swimlanes(&mut self) {
        let b = &mut self.board;
        let key = b.selected().map(|i| i.key.clone());
        b.set_swimlanes(b.swimlanes().next());
        if let Some(key) = key {
            b.select(&key);
        }
        let name = b.swimlanes().name();
        self.say(name[..1].to_uppercase() + &name[1..], Level::Info);
        self.save_state();
    }

    fn toggle_empty_columns(&mut self) {
        let b = &mut self.board;
        b.hide_empty = !b.hide_empty;
        b.clamp();
        let what = if b.hide_empty { "Hiding" } else { "Showing" };
        self.say(format!("{what} empty columns"), Level::Info);
        self.save_state();
    }

    /// `yy` in visual mode: every key in the range, space-separated.
    fn copy_range(&mut self) {
        let keys: Vec<String> = self.board.take_targets().iter().map(|k| k.to_string()).collect();
        self.copy(keys.join(" "));
    }

    fn save_state(&mut self) {
        let state = crate::config::UiState {
            hide_empty_columns: self.board.hide_empty,
            swimlanes: self.board.swimlanes(),
            applied_filter: self.filter_applied.then(|| self.board.filter().to_string()),
        };
        self.effects.push(Effect::SaveState(state));
    }

    /// The board filter applied, or cleared: from now on it is kept.
    fn save_filter(&mut self) {
        self.filter_applied = true;
        self.save_state();
    }

    fn detail_action(&mut self, action: Action, count: Option<u32>) {
        let Some(d) = &mut self.detail else { return };
        if d.motion(action, i64::from(count.unwrap_or(1))) {
            return;
        }
        match action {
            Action::Filter | Action::ClearFilter => self.detail_search(action),
            Action::CopyKey | Action::CopyUrl | Action::OpenBrowser => {
                let issue = d.issue().clone();
                self.issue_effect(action, &issue)
            }
            Action::ViewPictures => self.open_viewer(),
            Action::OpenLinked => self.open_related(),
            Action::OpenExternal => self.open_external(),
            Action::OpenParent => {
                let issue = d.issue().clone();
                self.open_parent(&issue)
            }
            _ => {
                let key = d.issue().key.clone();
                self.issue_action(action, vec![key])
            }
        }
    }

    /// `/` searches the open issue; `<Esc>` clears the search, and then
    /// closes the issue.
    fn detail_search(&mut self, action: Action) {
        let Some(d) = &mut self.detail else { return };
        match action {
            Action::Filter => self.prompt = Some(Prompt::filter(d.query())),
            _ if d.query().is_empty() => self.close_detail(),
            _ => d.search_for(String::new()),
        }
    }

    /// The `/` line filters the help page when it is open, searches the
    /// open issue, or filters the board.
    fn set_filter(&mut self, text: String) {
        if self.help.is_some() {
            self.help_filter = text;
            self.help = Some(0);
        } else if let Some(d) = &mut self.detail {
            d.search_for(text);
        } else {
            self.board.set_filter(text);
            self.board.clamp();
        }
    }

    /// Whether the `/` line is the board's, whose filter is kept.
    fn filters_board(&self) -> bool {
        self.help.is_none() && self.detail.is_none()
    }

    fn help_action(&mut self, action: Action, n: i64) {
        match action {
            Action::Filter => return self.prompt = Some(Prompt::filter(&self.help_filter)),
            // Clears the filter first, then closes the page.
            Action::ClearFilter if self.help_filter.is_empty() => return self.help = None,
            Action::ClearFilter => return self.set_filter(String::new()),
            _ => {}
        }
        let half = i64::from(self.help_page.get() / 2).max(1);
        let Some(delta) = scroll_step(action, n, half) else { return };
        let max = help::lines(&self.keymap, &self.theme, &self.help_filter)
            .len()
            .saturating_sub(self.help_page.get() as usize);
        let at = self.help.unwrap_or_default() as i64 + delta;
        self.help = Some(at.clamp(0, max as i64) as u16);
    }

    fn issue_effect(&mut self, action: Action, issue: &kolum_domain::Issue) {
        match (action, &issue.url) {
            (Action::CopyKey, _) => self.copy(issue.key.to_string()),
            (Action::CopyUrl, Some(url)) => self.copy(url.clone()),
            (Action::OpenBrowser, Some(url)) => self.effects.push(Effect::Open(url.clone())),
            _ => self.say(format!("{} has no URL", issue.key), Level::Warn),
        }
    }

    /// The actions that change issues, wherever they were asked from.
    fn issue_action(&mut self, action: Action, keys: Vec<IssueKey>) {
        if !self.may_act(action, &keys) {
            return;
        }
        match action {
            Action::Transition => self.ask_transitions(keys, None),
            Action::Assign => self.open_user_picker(keys, None),
            Action::AssignMe => self.assign_me(keys),
            Action::IssueActions => self.ask_actions(keys, None),
            _ => match action.on_the_whole() {
                Some(kind) => self.ask_actions(keys, Some(kind)),
                None => self.first_issue_action(action, keys[0].clone()),
            },
        }
    }

    fn ask_actions(&mut self, keys: Vec<IssueKey>, kind: Option<ActionKind>) {
        if !self.actions {
            return self.say("This provider has no such action in kolum", Level::Warn);
        }
        if let Some(kind) = kind
            && let Some(key) = self.being_done(&keys, kind)
        {
            return self.say(format!("{kind:?} is still being done on {key}"), Level::Warn);
        }
        self.effects.push(Effect::Send(Command::Actions(keys.clone())));
        self.acting.push(Asked { keys, kind, typed: false });
    }

    /// The first of `keys` this is already asked for or on its way to: the
    /// tracker, asked now, would offer it again rather than its undo. A
    /// deletion asked for again has cancelled the one before.
    fn being_done(&self, keys: &[IssueKey], kind: ActionKind) -> Option<IssueKey> {
        if kind == ActionKind::Delete {
            return None;
        }
        let asked = self.acting.iter().filter(|a| a.kind == Some(kind)).flat_map(|a| &a.keys);
        let sent = self.doing.values().filter(|(_, sent)| *sent == kind).map(|(key, _)| key);
        asked.chain(sent).find(|key| keys.contains(key)).cloned()
    }

    /// What can be done to issues, to the first request for them; an answer
    /// no one waits for is ignored. An issue that could not be read is left
    /// out, and said.
    fn on_actions(&mut self, read: Vec<(IssueKey, kolum_domain::Result<Vec<IssueAction>>)>) {
        let same = |asked: &Asked| asked.keys.iter().eq(read.iter().map(|(key, _)| key));
        let Some(at) = self.acting.iter().position(same) else { return };
        let asked = self.acting.remove(at);
        let mut open = vec![];
        let mut unread = vec![];
        for (key, result) in read {
            match result {
                Ok(actions) => open.push((key, actions)),
                Err(e) => unread.push(format!("{key}: {e}")),
            }
        }
        self.offered(kolum_app::offer_actions(&open, asked.kind), &asked);
        if !unread.is_empty() {
            self.say(unread.join("; "), Level::Error);
        }
    }

    /// The one place an offer is carried out, whether a key or the menu led
    /// to it.
    fn offered(&mut self, offer: ActionOffer, asked: &Asked) {
        match offer {
            ActionOffer::Nothing => {
                let what = asked.kind.map_or("No action".into(), |kind| format!("{kind:?}"));
                let not = if asked.kind.is_some() { " not" } else { "" };
                self.say(format!("{what} is{not} open on {}", names(&asked.keys)), Level::Info)
            }
            ActionOffer::Take(choice) => self.act(choice),
            ActionOffer::Confirm(_) if asked.typed => {
                self.say("Delete cancelled: a key came before the answer", Level::Warn)
            }
            ActionOffer::Confirm(choice) => {
                let alone = (choice.on.len() == 1).then(|| self.issue(&choice.on[0].0)).flatten();
                let title = alone.map(|issue| issue.title.clone());
                self.confirming = Some(Confirming::new(choice, title, Instant::now()));
            }
            ActionOffer::Choose(choices) => {
                let source = sources::ActionChoice { keys: asked.keys.clone(), choices };
                self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
            }
        }
    }

    /// Yes, to the box.
    fn confirmed(&mut self, action: Action) {
        if let Some(asked) = self.confirming.take_if(|_| action == Action::Confirm) {
            let going = &asked.choice.on;
            self.close_if(|key| going.iter().any(|(k, a)| k == key || a.subtasks().contains(key)));
            self.act(asked.choice);
        }
    }

    /// Closes the open issue, its pictures with it, when it is gone.
    fn close_if(&mut self, gone: impl Fn(&IssueKey) -> bool) {
        if self.open_issue().is_some_and(gone) {
            (self.detail, self.viewer) = (None, None);
        }
    }

    /// The provider deleted these issues: nothing of them stays, and no
    /// board that still lists one shows it.
    fn deleted(&mut self, op: u64, keys: &[IssueKey]) {
        self.pending.written(op, false, self.board_request);
        self.doing.remove(&op);
        self.sync_soon();
        for key in keys {
            self.read.remove(key);
            self.drafts.remove(key);
        }
        if let Some(latest) = &mut self.latest {
            latest.issues.retain(|i| !keys.contains(&i.key));
        }
        // Being read, it will not be answered.
        self.opening.take_if(|(spot, _)| keys.contains(&spot.key));
        self.describe_after.take_if(|(key, _)| keys.contains(key));
        self.close_if(|key| keys.contains(key));
        self.show();
        let [first, along @ ..] = keys else { return };
        let along = match along.len() {
            0 => String::new(),
            n => format!(" and {}", text::plural(n, "sub-task")),
        };
        self.say_done(format!("{first}{along} deleted"));
    }

    fn act(&mut self, choice: Choice) {
        let ops = self.write(kolum_app::action_writes(&choice));
        let keys: Vec<IssueKey> = choice.on.iter().map(|(key, _)| key.clone()).collect();
        let kind = choice.action().kind();
        self.doing.extend(ops.into_iter().zip(keys.iter().map(|key| (key.clone(), kind))));
        self.say(format!("{}: {}", names(&keys), sources::choice_name(&choice)), Level::Info);
    }

    /// The actions that take one issue: on a range, its first.
    fn first_issue_action(&mut self, action: Action, key: IssueKey) {
        match action {
            Action::Comment => self.edit(EditPurpose::Comment(key)),
            Action::EditComment => self.edit_own_comment(key),
            Action::Edit => self.describe(key),
            Action::EditField => self.effects.push(Effect::Send(Command::EditableFields(key))),
            Action::Clone => self.clone_issue(key),
            Action::AddLink | Action::RemoveLink => self.link_action(action, key),
            _ => self.unavailable(action),
        }
    }

    /// On some issue, and a write only where the provider takes writes.
    fn may_act(&mut self, action: Action, keys: &[IssueKey]) -> bool {
        !keys.is_empty() && (!action.writes() || self.can_write())
    }

    /// A link made or removed, where the provider has them; said otherwise.
    /// The kinds of link are asked for once a session.
    fn link_action(&mut self, action: Action, key: IssueKey) {
        if !self.links {
            return self.say("This provider has no issue links in kolum", Level::Warn);
        }
        match (action, self.link_types.clone()) {
            (Action::RemoveLink, _) => self.open_unlink_picker(key),
            (_, Some(kinds)) => self.open_relation_picker(key, Ok(kinds)),
            (_, None) => self.effects.push(Effect::Send(Command::LinkTypes(key))),
        }
    }

    /// The kinds of link for the issue, each way round: then the other end.
    /// Kept; and for the open issue only, as another may be open since.
    fn open_relation_picker(
        &mut self,
        key: IssueKey,
        result: kolum_domain::Result<Vec<kolum_domain::LinkType>>,
    ) {
        match result {
            Ok(kinds) => {
                self.link_types = Some(kinds.clone());
                if self.open_issue() != Some(&key) {
                    return;
                }
                let source = sources::RelationChoice::new(key, kinds);
                self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
            }
            Err(e) => self.say(format!("The kinds of link: {e}"), Level::Error),
        }
    }

    /// `I` in an issue: one's own comment in `$EDITOR`, asked which when
    /// there are several, replies in threads among them.
    fn edit_own_comment(&mut self, key: IssueKey) {
        let read =
            self.detail.as_ref().and_then(|d| d.loaded.clone()).filter(|d| d.issue.key == key);
        let (Some(read), Some(me)) = (read, self.me.as_ref().map(|u| &u.id)) else {
            return self.say(format!("{key} is still being read: `I` once it is"), Level::Info);
        };
        let mut mine = vec![];
        for c in &read.comments {
            mine.push(c.clone());
            mine.extend(c.thread.iter().flat_map(|t| t.replies.clone()));
        }
        mine.retain(|c| &c.author.id == me);
        mine.sort_by_key(|c| std::cmp::Reverse(c.created));
        match mine.len() {
            0 => self.say(format!("No comment of yours on {key}"), Level::Info),
            1 => self.edit_comment(key, &mine[0]),
            _ => {
                let source = sources::OwnComments { key, comments: mine };
                self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
            }
        }
    }

    /// The comment in `$EDITOR`, as the provider keeps it when that is
    /// Markdown, above the line that says what it is.
    fn edit_comment(&mut self, key: IssueKey, comment: &kolum_domain::Comment) {
        let kept = comment.source.clone();
        let from = kept.unwrap_or_else(|| comment.body.to_markdown()).trim().to_string();
        let flattened = if comment.body.lossy && comment.source.is_none() { LOSSY } else { "" };
        let text = format!(
            "{from}\n\n{MARKER} your comment on {key}, in Markdown above this line. {flattened}Empty or unchanged leaves it as it is. -->\n"
        );
        let purpose = EditPurpose::EditComment { key, id: comment.id.clone(), from };
        self.effects.push(Effect::Edit { purpose, text });
    }

    /// The links of the issue that can be removed.
    fn open_unlink_picker(&mut self, key: IssueKey) {
        let links = self.full_issue(&key).map(|i| i.links.clone()).unwrap_or_default();
        let links: Vec<_> = links.into_iter().filter(|l| l.id.is_some()).collect();
        if links.is_empty() {
            return self.say(format!("{key} has no link to remove"), Level::Info);
        }
        let issues = self.linked_issues(&links);
        let source = sources::LinkChoice { key, links, issues, remove: true };
        self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
    }

    /// `gl`: the open issue's links, then its children, to open one.
    fn open_related(&mut self) {
        let Some(d) = &self.detail else { return };
        let child = |c: &kolum_domain::IssueRef| kolum_domain::IssueLink {
            id: None,
            relation: "child".into(),
            issue: c.clone(),
        };
        let mut links = d.issue().links.clone();
        links.extend(d.children().into_iter().map(child));
        let key = d.issue().key.clone();
        if links.is_empty() {
            return self.say(format!("{key} has no linked or child issue"), Level::Info);
        }
        let issues = self.linked_issues(&links);
        let source = sources::LinkChoice { key, links, issues, remove: false };
        self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
    }

    /// `gx`: what the open issue points at outside the tracker, to open
    /// one in the browser; still being read until an opening read them.
    fn open_external(&mut self) {
        let Some(d) = &self.detail else { return };
        let key = d.issue().key.clone();
        let read = d.loaded.as_ref().filter(|r| r.issue.key == key);
        let Some(links) = read.and_then(|r| r.external_links.clone()) else {
            return self.say(format!("{key} is still being read: `gx` once it is"), Level::Info);
        };
        if links.is_empty() {
            let none = format!("{key} has no merge request, branch, commit or web link");
            return self.say(none, Level::Info);
        }
        let source = sources::ExternalChoice { key, links };
        self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
    }

    /// The issues these links lead to, as whole as at hand, to preview.
    fn linked_issues(&self, links: &[kolum_domain::IssueLink]) -> Vec<kolum_domain::Issue> {
        let at_hand = |l: &kolum_domain::IssueLink| {
            self.issue_in_full(&l.issue.key).or_else(|| self.issue(&l.issue.key).cloned())
        };
        links.iter().filter_map(at_hand).collect()
    }

    fn can_write(&mut self) -> bool {
        if !self.writable {
            self.say("This provider is read-only in kolum for now", Level::Warn);
        }
        self.writable
    }

    fn assign_me(&mut self, keys: Vec<IssueKey>) {
        match self.me.clone() {
            Some(me) => self.assign(keys, Some(me)),
            None => self.say("Still finding out who you are", Level::Warn),
        }
    }

    fn clone_issue(&mut self, key: IssueKey) {
        self.effects.push(Effect::Send(Command::Clone(key.clone())));
        self.say(format!("Cloning {key}…"), Level::Info);
    }

    /// Whether what is open is a saved filter's list, not a board.
    fn on_filter(&self) -> bool {
        self.board.snapshot().is_some_and(|s| s.board.kind == kolum_domain::BoardKind::Filter)
    }

    /// The issues of the board on screen; none before it arrives.
    fn board_issues(&self) -> &[kolum_domain::Issue] {
        self.board.snapshot().map(|s| s.issues.as_slice()).unwrap_or_default()
    }

    fn issue(&self, key: &IssueKey) -> Option<&kolum_domain::Issue> {
        let on_board = self.board.snapshot().and_then(|s| s.issues.iter().find(|i| &i.key == key));
        on_board.or(self.detail.as_ref().map(|d| d.issue()).filter(|i| &i.key == key))
    }

    /// `H` and `L`: to the next visible column, by whichever transition
    /// leads there.
    fn move_card(&mut self, delta: i64) {
        let keys = self.board.take_targets();
        if keys.is_empty() {
            return;
        }
        let visible = self.board.visible();
        let pos =
            visible.iter().position(|&c| c == self.board.column).unwrap_or_default() as i64 + delta;
        match usize::try_from(pos).ok().and_then(|p| visible.get(p)) {
            Some(&column) if self.can_write() => self.ask_transitions(keys, Some(column)),
            Some(_) => {}
            None => self.say("No column that way", Level::Info),
        }
    }

    /// `J` and `K`: next to the card `delta` places away, in the provider's
    /// order, shown at once.
    fn rank_card(&mut self, delta: i64) {
        self.board.visual = None;
        if self.on_filter() {
            return self.say("A filter keeps the order of its query", Level::Info);
        }
        let Some(key) = self.board.selected().map(|i| i.key.clone()) else { return };
        let other = match self.board.neighbour(delta) {
            Ok(other) => other,
            Err(why) => return self.say(why, Level::Info),
        };
        if !self.can_write() {
            return;
        }
        let down = delta.is_positive();
        self.write(vec![kolum_app::rank_write(key.clone(), other, down)]);
        let way = if down { "down" } else { "up" };
        self.say(format!("{key} moved {way}"), Level::Info);
    }

    fn ask_transitions(&mut self, keys: Vec<IssueKey>, column: Option<usize>) {
        self.effects.push(Effect::Send(Command::Transitions(keys[0].clone())));
        self.awaiting = Some((keys, column));
    }

    fn on_transitions(
        &mut self,
        key: IssueKey,
        result: Result<Vec<kolum_domain::Transition>, kolum_domain::DomainError>,
    ) {
        let Some((keys, column)) = self.awaiting.take_if(|(keys, _)| keys[0] == key) else {
            return;
        };
        let transitions = match result {
            Ok(t) => t,
            Err(e) => return self.say(format!("{key}: {e}"), Level::Error),
        };
        let board = self.board.snapshot().map(|s| &s.board);
        let here = self.issue(&key).map(|i| i.status.id.clone());
        match kolum_app::offer(transitions, here.as_ref(), board, column) {
            kolum_app::Offer::Nothing(closed) => {
                let why = match closed {
                    kolum_app::Closed::Here => format!("No transition is open to {key}"),
                    kolum_app::Closed::Into(name) => {
                        let name = name.as_deref().unwrap_or("there");
                        format!("No transition takes {key} to {name} from here")
                    }
                };
                self.say(why, Level::Warn)
            }
            kolum_app::Offer::Take(t) => self.transition(keys, t),
            kolum_app::Offer::Choose(transitions) => {
                let source = sources::TransitionChoice { keys, transitions };
                self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
            }
        }
    }

    /// A transition that asks for fields (a resolution on the way to Done)
    /// is left to the web app, which has the form for them.
    fn transition(&mut self, keys: Vec<IssueKey>, t: kolum_domain::Transition) {
        let statuses: Vec<_> =
            keys.iter().map(|k| (k.clone(), self.issue(k).map(|i| i.status.id.clone()))).collect();
        let names = names(&keys);
        match kolum_app::transition_writes(&t, &statuses) {
            Ok(writes) => {
                self.write(writes);
                self.say(format!("{names} → {}", t.to.name), Level::Info);
            }
            Err(kolum_app::Unmoved::AlreadyThere) => {
                self.say(format!("{names} already in {}", t.to.name), Level::Info)
            }
            Err(kolum_app::Unmoved::AsksFor(why)) => {
                self.say(format!("{why}: press o to do it in the browser"), Level::Warn)
            }
        }
    }

    /// Who an issue can go to: me, then whoever is on the board.
    /// People to assign the issues to, or to put in `field`.
    fn open_user_picker(
        &mut self,
        keys: Vec<IssueKey>,
        field: Option<kolum_domain::EditableField>,
    ) {
        let users = kolum_app::assignable(self.me.as_ref(), self.board_issues());
        let source = sources::UserChoice { keys, users, field, found: None };
        let mut picker = Picker::new(source, self.waker.clone());
        // Remote from the start: whoever has no card on the board is found by name.
        picker.toggle_remote();
        self.open_picker(Box::new(picker));
    }

    fn assign(&mut self, keys: Vec<IssueKey>, user: Option<kolum_domain::User>) {
        self.write(kolum_app::assign_writes(&keys, user.as_ref()));
        let who = user.as_ref().map_or("nobody".to_string(), |u| u.display_name.clone());
        self.say(format!("Assigned to {who}"), Level::Info);
    }

    /// Sends the writes of one action, each shown at once as its change
    /// until the provider answers, on the board or off it; the first card
    /// highlighted. Their ops, in order.
    fn write(&mut self, writes: Vec<kolum_app::Outgoing>) -> Vec<u64> {
        let first = writes.first().map(|(key, ..)| key.clone());
        let ops = writes.into_iter().map(|(key, change, write)| {
            let op = self.pending.begin(key.clone(), change);
            self.effects.push(Effect::Send(Command::Write { op, key, write }));
            op
        });
        let ops = ops.collect();
        self.show();
        if let Some(key) = first {
            self.board.select(&key);
        }
        ops
    }

    /// The provider took a write: it joins the provider's copies, under
    /// the issue read back after, and the open issue is read again.
    fn written(&mut self, op: u64, key: IssueKey, read: Option<&kolum_domain::Issue>) {
        self.pending.written(op, read.is_some(), self.board_request);
        self.sync_soon();
        self.saving.remove(&op);
        self.doing.remove(&op);
        if let (Some(latest), Some(read)) = (&mut self.latest, read) {
            kolum_app::written(latest, read);
        }
        if let Some(d) = self.detail.as_mut().filter(|d| d.latest.key == key) {
            // The issue read whole, as an opening read is.
            if let Some(read) = read.filter(|read| kolum_app::supersedes(read, &d.latest)) {
                d.latest = read.clone();
            }
            self.effects.push(Effect::Send(Command::LoadIssue(key.clone())));
        }
        self.show();
        self.say_done(format!("{key} saved"));
    }

    /// The provider refused a write, or never answered: it is no longer
    /// shown, a sync says what came of it, and the text of an `e` is kept
    /// as a draft, for the next `e`.
    fn write_failed(&mut self, op: u64, key: IssueKey, error: kolum_domain::DomainError) {
        self.pending.refused(op);
        self.doing.remove(&op);
        self.sync_soon();
        self.show();
        let draft = match self.saving.remove(&op) {
            Some(draft) => {
                self.keep_draft(key.clone(), draft);
                "; yours kept as a draft for `e`"
            }
            None => "",
        };
        self.say_failed(format!("{key}: {error}; undone{draft}"));
    }

    /// A draft of the issue, `from` and the text, over one kept already:
    /// what either typed survives.
    fn keep_draft(&mut self, key: IssueKey, draft: (String, String)) {
        let draft = match self.drafts.remove(&key) {
            Some(kept) => merge_drafts(&kept, &draft),
            None => draft,
        };
        self.drafts.insert(key, draft);
    }

    /// Jira's automations act on a change now: sync once they have.
    fn sync_soon(&mut self) {
        let soon = Instant::now() + AFTER_WRITE;
        self.sync_due = Some(self.sync_due.map_or(soon, |due| due.min(soon)));
    }

    /// What is on screen: the provider's latest board and open issue, with
    /// the writes in flight on top. [`App::show_board`] and
    /// [`App::show_detail`] are the one place each is written.
    fn show(&mut self) {
        self.show_board();
        self.show_detail();
    }

    fn show_board(&mut self) {
        if let Some(latest) = &self.latest {
            self.board.set_snapshot(self.pending.over(latest));
        }
    }

    fn show_detail(&mut self) {
        if let Some(d) = &mut self.detail {
            d.show(&self.pending);
        }
    }

    /// `c`: a new issue in the board's project, of the highlighted card's
    /// type (a Task when there is none).
    fn create(&mut self) {
        if !self.can_write() {
            return;
        }
        let selected = self.board.selected();
        let project = self
            .board
            .snapshot()
            .and_then(|s| s.board.project.as_ref().map(|p| p.key.clone()))
            .or_else(|| selected.and_then(|i| i.key.project()).map(String::from));
        let Some(project) = project else {
            return self.say("No project to create the issue in", Level::Warn);
        };
        let task =
            kolum_domain::IssueType { name: "Task".into(), kind: kolum_domain::IssueKind::Task };
        let kind = selected.map_or(task, |i| i.kind.clone());
        let text = format!(
            "# \n\n{MARKER} a new {} in {project}: the first `# ` line is the title, the rest the description, in Markdown. No title cancels. -->\n",
            kind.name
        );
        self.effects.push(Effect::Edit { purpose: EditPurpose::Create { project, kind }, text });
    }

    /// `E`'s picker: the status, then every field the provider lets set,
    /// each with its value; the description alone when it cannot say.
    fn open_field_picker(
        &mut self,
        key: IssueKey,
        result: kolum_domain::Result<Vec<kolum_domain::EditableField>>,
    ) {
        let fields = match result {
            Ok(fields) => fields,
            Err(kolum_domain::DomainError::Unsupported(_)) => vec![kolum_domain::EditableField {
                id: kolum_domain::FieldId::new(kolum_domain::FieldId::DESCRIPTION),
                provider_id: kolum_domain::FieldId::new(kolum_domain::FieldId::DESCRIPTION),
                name: "Description".into(),
                kind: kolum_domain::FieldKind::RichText,
                required: false,
                on_issue: true,
            }],
            Err(e) => return self.say(format!("Reading the fields of {key}: {e}"), Level::Error),
        };
        let Some(issue) = self.full_issue(&key) else { return };
        let plain = |s: String| kolum_domain::RichText {
            blocks: vec![kolum_domain::rich_text::Block::Paragraph(vec![
                kolum_domain::rich_text::Inline::text(s),
            ])],
            ..Default::default()
        };
        let mut rows =
            vec![(FieldEntry::Status, "Status".to_string(), plain(issue.status.name.clone()))];
        rows.extend(fields.into_iter().map(|f| {
            let shown = match issue.value(&f.id) {
                Some(kolum_domain::FieldValue::RichText(text)) => text,
                Some(value) => plain(value.to_input()),
                None => plain("None".into()),
            };
            (FieldEntry::Field(f.clone()), f.name, shown)
        }));
        let source = sources::FieldChoice { key, fields: rows };
        self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
    }

    /// The board's sprints for the sprint field `E` picked, and `None` to
    /// take the issue out of its sprint.
    fn open_sprint_picker(&mut self, result: kolum_domain::Result<Vec<kolum_domain::Sprint>>) {
        let Some((key, field)) = self.sprint_for.take() else { return };
        let sprints = match result {
            Ok(sprints) => sprints,
            Err(e) => return self.say(format!("The board's sprints: {e}"), Level::Error),
        };
        let mut choices: Vec<Option<kolum_domain::Sprint>> =
            sprints.into_iter().map(Some).collect();
        choices.push(None);
        let source = sources::SprintChoice { key, field, sprints: choices };
        self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
    }

    /// The editor a field's kind calls for.
    fn edit_field(&mut self, key: IssueKey, entry: FieldEntry) {
        let field = match entry {
            FieldEntry::Status => return self.ask_transitions(vec![key], None),
            FieldEntry::Field(field) => field,
        };
        match field.kind.choices() {
            Some(options) => self.open_option_picker(key, field, options),
            None => self.edit_typed_field(key, field),
        }
    }

    /// A field not picked among values: in `$EDITOR`, by a person, a
    /// sprint, or on one line.
    fn edit_typed_field(&mut self, key: IssueKey, field: kolum_domain::EditableField) {
        match &field.kind {
            kolum_domain::FieldKind::RichText => self.edit(EditPurpose::Field { key, field }),
            kolum_domain::FieldKind::User
                if field.id.as_str() == kolum_domain::FieldId::ASSIGNEE =>
            {
                self.open_user_picker(vec![key], None)
            }
            kolum_domain::FieldKind::User => self.open_user_picker(vec![key], Some(field)),
            kolum_domain::FieldKind::Sprint => self.ask_sprints(key, field),
            _ => self.ask_field_line(key, field),
        }
    }

    /// The field's options, and none when it may be emptied.
    fn open_option_picker(
        &mut self,
        key: IssueKey,
        field: kolum_domain::EditableField,
        options: Vec<kolum_domain::FieldValue>,
    ) {
        let options = kolum_app::field_choices(&field, options);
        let source = sources::OptionChoice { key, field, options };
        self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
    }

    /// The board's sprints, for the sprint picker of `field`.
    fn ask_sprints(&mut self, key: IssueKey, field: kolum_domain::EditableField) {
        if self.on_filter() {
            return self.say("A filter has no sprints: open the issue's board", Level::Warn);
        }
        let Some(board) = self.board.snapshot().map(|s| s.board.id.clone()) else {
            return;
        };
        self.effects.push(Effect::Send(Command::Sprints(board)));
        self.sprint_for = Some((key, field));
    }

    /// The bottom line, holding what the field holds now.
    fn ask_field_line(&mut self, key: IssueKey, field: kolum_domain::EditableField) {
        let mut input = Input::default();
        let current = self.full_issue(&key).and_then(|i| i.value(&field.id));
        input.set(&current.map(|v| v.to_input()).unwrap_or_default());
        self.prompt = Some(Prompt::new(PromptKind::Field, input, vec![]));
        self.field_prompt = Some((key, field));
    }

    /// The bottom line's value for the field it was opened for.
    fn confirm_field(&mut self, text: &str) {
        let Some((key, field)) = self.field_prompt.take() else { return };
        match field.kind.parse(text) {
            Ok(value) => {
                let issue = field.kind == kolum_domain::FieldKind::Issue;
                let value = value.map(|v| if issue { self.as_board_issue(v) } else { v });
                self.set_field(key, &field, value)
            }
            Err(e) => self.say(e, Level::Warn),
        }
    }

    /// An issue typed by its key, whole when the board has it, so it shows
    /// at once; the key alone otherwise, which the read-back fills.
    fn as_board_issue(&self, value: kolum_domain::FieldValue) -> kolum_domain::FieldValue {
        let kolum_domain::FieldValue::Text(key) = &value else { return value };
        let key = IssueKey::parse(key.as_str());
        let issues = self.board.snapshot().into_iter().flat_map(|s| &s.issues);
        match issues.into_iter().find(|i| i.key == key) {
            Some(issue) => kolum_domain::FieldValue::Issue(issue.as_ref()),
            None => value,
        }
    }

    /// One field set to `value`, or emptied, unless it is required.
    fn set_field(
        &mut self,
        key: IssueKey,
        field: &kolum_domain::EditableField,
        value: Option<kolum_domain::FieldValue>,
    ) {
        match kolum_app::field_update(field, value) {
            Ok(update) => _ = self.save(key, update),
            Err(why) => self.say(why, Level::Warn),
        }
    }

    /// The issue whole, from its last full read brought up to the board's
    /// copy: see `kolum_app::in_full`.
    fn issue_in_full(&self, key: &IssueKey) -> Option<kolum_domain::Issue> {
        kolum_app::in_full(&self.read.get(key)?.issue, self.issue(key))
    }

    fn full_issue(&self, key: &IssueKey) -> Option<&kolum_domain::Issue> {
        let open = self.detail.as_ref().map(|d| d.issue()).filter(|i| &i.key == key);
        open.or_else(|| self.issue(key))
    }

    fn edit(&mut self, purpose: EditPurpose) {
        if let EditPurpose::Field { key, field } = &purpose {
            let Some(issue) = self.full_issue(key) else { return };
            let rich = rich_value(issue, &field.id);
            let name = &field.name;
            let flattened = if rich.lossy { LOSSY } else { "" };
            let text = format!(
                "{}\n\n{MARKER} {name} of {}, in Markdown above this line. {flattened}Empty or unchanged leaves it as it is. -->\n",
                rich.to_markdown().trim(),
                issue.key
            );
            self.effects.push(Effect::Edit { purpose, text });
            return;
        }
        let EditPurpose::Comment(key) = &purpose else { return };
        let Some(issue) = self.issue(key) else { return };
        let text = format!(
            "\n\n{MARKER} a comment on {}: {}. Markdown above this line; leave it empty to cancel. -->\n",
            issue.key, issue.title
        );
        self.effects.push(Effect::Edit { purpose, text });
    }

    /// `e`: the title and the description in `$EDITOR`, from the issue read
    /// whole, read first when no read is as new as the board's copy.
    fn describe(&mut self, key: IssueKey) {
        let saving = match &self.describe_after {
            Some((saving, AfterRead::Save { .. })) => Some(saving.clone()),
            _ => self.pending.saves_description(&key).then(|| key.clone()),
        };
        if let Some(saving) = saving {
            return self.say(format!("{saving} is still being saved: `e` once it is"), Level::Warn);
        }
        if let Some((from, text)) = self.drafts.remove(&key) {
            let text = format!(
                "{text}\n{MARKER} {key}: the draft not saved. The first `# ` line is the title, the rest the description, in Markdown. -->\n"
            );
            let purpose = EditPurpose::Describe { key, from };
            return self.effects.push(Effect::Edit { purpose, text });
        }
        match self.issue_in_full(&key) {
            Some(issue) => self.edit_description(&issue, None),
            None => self.read_then(key, AfterRead::Describe),
        }
    }

    fn read_then(&mut self, key: IssueKey, after: AfterRead) {
        self.say(reading(&key), Level::Info);
        self.effects.push(Effect::Send(Command::LoadIssue(key.clone())));
        self.describe_after = Some((key, after));
    }

    /// `$EDITOR` on the issue's title and description, or on `mine` in
    /// their place, theirs then shown below it.
    fn edit_description(&mut self, issue: &kolum_domain::Issue, mine: Option<&str>) {
        let from = titled(issue);
        let flattened = if issue.description_or_empty().lossy { LOSSY } else { "" };
        let key = issue.key.clone();
        let help = format!(
            "{MARKER} {key}: the first `# ` line is the title, the rest the description, in Markdown. {flattened}-->\n"
        );
        let text = match mine {
            None => format!("{from}\n{help}"),
            Some(mine) => format!("{mine}\n{help}\nAs it is now, changed meanwhile:\n\n{from}\n"),
        };
        self.effects.push(Effect::Edit { purpose: EditPurpose::Describe { key, from }, text });
    }

    /// What came back from `$EDITOR`.
    pub fn on_edited(&mut self, purpose: EditPurpose, result: Result<String, String>) {
        let text = match result {
            Ok(text) => text.split(MARKER).next().unwrap_or_default().trim().to_string(),
            Err(e) => return self.say(format!("$EDITOR: {e}"), Level::Error),
        };
        match purpose {
            EditPurpose::Comment(key) => self.comment(key, &text, None),
            EditPurpose::EditComment { key, id, from } => {
                self.edited_comment(key, id, &from, &text)
            }
            EditPurpose::Create { project, kind } => {
                self.send_new(kolum_app::new_issue(project, kind, &text))
            }
            EditPurpose::Field { key, field } => self.save_field(key, field, &text),
            EditPurpose::Describe { key, from } => self.save_description(key, from, text),
        }
    }

    /// One's own comment back from `$EDITOR`: emptied or unchanged, left
    /// as it was.
    fn edited_comment(&mut self, key: IssueKey, id: String, from: &str, text: &str) {
        if text.is_empty() || text == from {
            return self.say(format!("Your comment on {key} left as it was"), Level::Info);
        }
        self.comment(key, text, Some((id, text.to_string())))
    }

    /// A comment back from `$EDITOR`, new or `edit`; an empty one cancels.
    /// Its `@names` are found first, one after the other.
    fn comment(&mut self, key: IssueKey, text: &str, edit: Option<(String, String)>) {
        if text.is_empty() {
            return self.say("Nothing written: no comment", Level::Info);
        }
        let text = kolum_domain::RichText::from_markdown(text);
        let names = if self.mentions { kolum_app::mentioned(&text) } else { vec![] };
        let left = vec![];
        self.mentioning = Some(Mentioning { key, text, edit, names, left, choosing: false });
        self.next_mention();
    }

    /// The next name asked for, or, none left, the comment sent.
    fn next_mention(&mut self) {
        let Some(m) = &self.mentioning else { return };
        if let Some(name) = m.names.first() {
            return self.effects.push(Effect::Send(Command::FindUsers(name.clone())));
        }
        let Some(m) = self.mentioning.take() else { return };
        let left: Vec<String> = m.left.iter().map(|n| format!("@{n}")).collect();
        let left = if left.is_empty() {
            String::new()
        } else {
            format!(", {} left as text", left.join(", "))
        };
        let Some((id, written)) = m.edit else {
            self.say(format!("Commenting on {}…{left}", m.key), Level::Info);
            self.write(vec![kolum_app::comment_write(m.key, m.text)]);
            return;
        };
        self.say(format!("Editing your comment on {}…{left}", m.key), Level::Info);
        // As written, unless a mention changed it: Markdown read and written
        // again drops what RichText has no place for (HTML, task boxes).
        let as_written = m.text == kolum_domain::RichText::from_markdown(&written);
        let body = if as_written { written } else { m.text.to_markdown() };
        self.write(vec![kolum_app::comment_edit_write(m.key, id, body)]);
    }

    /// Whom the name being found may be: the one called so, or a choice.
    /// Or the people found for what the user picker has typed; an answer to
    /// anything else is stale.
    fn on_users(&mut self, name: String, result: Result<Vec<User>, kolum_domain::DomainError>) {
        let Some(m) = self.mentioning.as_mut().filter(|m| m.names.first() == Some(&name)) else {
            return self.found_users(&name, result);
        };
        match result.map(|users| kolum_app::whom(&name, users)) {
            Ok(kolum_app::Whom::Choose(users)) => {
                m.choosing = true;
                let source = sources::MentionChoice { name, users };
                self.open_picker(Box::new(Picker::new(source, self.waker.clone())));
            }
            Ok(kolum_app::Whom::Named(user)) => self.mentioned(Some(&user)),
            Ok(kolum_app::Whom::Nobody) => self.mentioned(None),
            Err(e) => {
                tracing::warn!("finding @{name}: {e}");
                self.mentioned(None)
            }
        }
    }

    fn found_users(&mut self, name: &str, result: kolum_domain::Result<Vec<User>>) {
        let Some(p) = self.picker.as_mut().filter(|p| p.finds_users() && p.query().trim() == name)
        else {
            return;
        };
        match result {
            Ok(users) => p.receive_users(users),
            Err(error) => {
                p.set_loading(false);
                self.say(format!("search failed: {error}"), Level::Error);
            }
        }
    }

    /// The name being found made a mention of `user`; with no one, left as
    /// written. Then the next.
    fn mentioned(&mut self, user: Option<&User>) {
        let Some(m) = self.mentioning.as_mut().filter(|m| !m.names.is_empty()) else { return };
        let name = m.names.remove(0);
        m.choosing = false;
        match user {
            Some(user) => kolum_app::mention(&mut m.text, &name, user),
            None => m.left.push(name),
        }
        self.next_mention();
    }

    /// A new issue back from `$EDITOR`; none without a title.
    fn send_new(&mut self, new: Option<kolum_domain::NewIssue>) {
        let Some(new) = new else {
            return self.say("No title: nothing created", Level::Info);
        };
        self.effects.push(Effect::Send(Command::Create(new)));
        self.say("Creating…", Level::Info);
    }

    /// An edit shown at once and sent; undone if the provider refuses it.
    /// The write's op.
    fn save(&mut self, key: IssueKey, update: kolum_domain::IssueUpdate) -> u64 {
        self.say(format!("Saving {key}…"), Level::Info);
        self.write(vec![kolum_app::update_write(key, update)])[0]
    }

    /// The title and the description back from `$EDITOR`. A description is
    /// written only over the one the editing began from: the issue is read
    /// right before, to know.
    fn save_description(&mut self, key: IssueKey, from: String, text: String) {
        let update = description_update(&from, &text);
        if update == kolum_domain::IssueUpdate::default() {
            return self.say("No change", Level::Info);
        }
        if update.description.is_none() {
            return self.save_typed(key, from, text);
        }
        self.read_then(key, AfterRead::Save { from, text });
    }

    /// The description saved, now the issue is read: one that moved since
    /// the editing began goes back to the editor, with the text.
    fn save_read(&mut self, key: IssueKey, from: String, text: String) {
        let Some(issue) = self.read.get(&key).map(|d| d.issue.clone()) else { return };
        if kolum_app::changed_since(&issue, &from) {
            self.edit_description(&issue, Some(&text));
            let why = format!("{key}: the description changed meanwhile; yours is in the editor");
            return self.say(why, Level::Warn);
        }
        self.save_typed(key, from, text);
    }

    /// What `e` saves: only what moved since `from`, which a refusal keeps.
    fn save_typed(&mut self, key: IssueKey, from: String, text: String) {
        let op = self.save(key, description_update(&from, &text));
        self.saving.insert(op, (from, text));
    }

    /// One rich text field back from `$EDITOR`: empty or unchanged leaves it.
    fn save_field(&mut self, key: IssueKey, field: kolum_domain::EditableField, text: &str) {
        if text.is_empty() {
            return self.say("Nothing written: the field stays as it is", Level::Info);
        }
        let Some(issue) = self.full_issue(&key) else { return };
        if text == rich_value(issue, &field.id).to_markdown().trim() {
            return self.say("No change", Level::Info);
        }
        let value = kolum_domain::FieldValue::RichText(kolum_domain::RichText::from_markdown(text));
        self.set_field(key, &field, Some(value));
    }

    /// The pictures of the open issue: its assignee's avatar, and its
    /// first image attachment.
    fn pictures(&self) -> [Option<String>; 2] {
        let Some(d) = &self.detail else { return [None, None] };
        let avatar = d.issue().assignee.as_ref().and_then(|a| a.avatar_url.clone());
        let shot = d.issue().attachments.iter().find(|a| a.is_image()).map(|a| a.url.clone());
        [avatar, shot]
    }

    /// Asks for the open issue's pictures, once per URL, when pictures can
    /// be drawn here.
    fn want_avatar(&mut self) {
        for url in self.pictures().into_iter().flatten() {
            self.want_picture(url);
        }
    }

    /// Fetched once, when this terminal can draw pictures at all.
    fn want_picture(&mut self, url: String) {
        if self.images.is_some() && !self.avatars.contains_key(&url) {
            self.avatars.insert(url.clone(), Avatar::Loading);
            self.effects.push(Effect::Send(Command::Image(url)));
        }
    }

    /// `gi`: the open issue's pictures, full screen, from the first.
    fn open_viewer(&mut self) {
        let Some(d) = &self.detail else { return };
        if self.images.is_none() {
            return self.say("Pictures are off in this terminal", Level::Warn);
        }
        let pictures: Vec<_> =
            d.issue().attachments.iter().filter(|a| a.is_image()).cloned().collect();
        if pictures.is_empty() {
            return self.say(format!("No pictures in {}", d.issue().key), Level::Info);
        }
        let url = pictures[0].url.clone();
        self.viewer = Some(Viewer { pictures, at: 0 });
        self.want_picture(url);
    }

    /// The keys mean what they do elsewhere, for the picture shown.
    fn viewer_action(&mut self, action: Action, n: i64) {
        let Some(v) = &mut self.viewer else { return };
        let delta = match action {
            Action::Left => -n,
            Action::Right => n,
            Action::OpenBrowser => {
                let url = v.pictures[v.at].url.clone();
                return self.effects.push(Effect::Open(url));
            }
            Action::CopyUrl => {
                let url = v.pictures[v.at].url.clone();
                return self.copy(url);
            }
            _ => return,
        };
        v.at = (v.at as i64 + delta).clamp(0, v.pictures.len() as i64 - 1) as usize;
        let url = v.pictures[v.at].url.clone();
        self.want_picture(url);
    }

    /// The picture `gi` shows, scaled to the screen, under its name.
    fn draw_viewer(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let Some(v) = &self.viewer else { return };
        let file = &v.pictures[v.at];
        let title = format!(
            "{} · {} · {}/{}",
            file.name,
            detail::size(file.size),
            v.at + 1,
            v.pictures.len()
        );
        let block = popup(&title, theme)
            .title_bottom(Line::from(" h/l · o browser · yu URL · q back ").right_aligned());
        let inner = block.inner(area);
        let url = file.url.clone();
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let note = match self.avatars.get_mut(&url) {
            Some(Avatar::Ready(protocol)) => {
                let image =
                    ratatui_image::StatefulImage::<ratatui_image::protocol::StatefulProtocol>::new(
                    )
                    .resize(ratatui_image::Resize::Scale(None));
                return frame.render_stateful_widget(image, inner, protocol.as_mut());
            }
            Some(Avatar::Failed) => "This picture could not be drawn",
            _ => "Loading…",
        };
        let line = Line::styled(note, Style::new().fg(theme.muted)).centered();
        frame.render_widget(line, Rect { y: inner.y + inner.height / 2, height: 1, ..inner });
    }

    /// The view on screen, as it is: to come back to it. An issue a step
    /// is still opening is where that step is.
    fn here(&self) -> jumps::View {
        if let Some((spot, Some(_))) = &self.opening {
            return jumps::View::Issue(spot.clone());
        }
        match &self.detail {
            Some(d) => jumps::View::Issue(jumps::Spot {
                key: d.issue().key.clone(),
                scroll: d.scroll,
                tab: d.tab,
            }),
            None => jumps::View::Board(jumps::BoardSpot {
                id: self.latest.as_ref().map(|s| s.board.id.clone()),
                filter: self.board.filter().to_string(),
                card: self.selected_issue().cloned(),
            }),
        }
    }

    /// The board asked for last, or else the one shown: the one a step
    /// to a board compares with, to know whether to ask for it.
    fn board_id(&self) -> Option<&kolum_domain::BoardId> {
        self.board_asked.as_ref().or(self.latest.as_ref().map(|s| &s.board.id))
    }

    /// The view on screen is left: a step back to it.
    fn leave(&mut self) {
        self.jumps.leave(self.here());
    }

    fn close_detail(&mut self) {
        self.leave();
        self.detail = None;
    }

    /// `<C-o>` and `<C-i>`: the view left `n` steps before the one on
    /// screen, or after.
    fn jump(&mut self, back: bool, n: u32) {
        let here = self.here();
        let view = if back { self.jumps.back(here, n) } else { self.jumps.forward(here, n) };
        match view {
            Some(jumps::View::Issue(spot)) => self.go_to(spot, Some(back)),
            Some(jumps::View::Board(spot)) => self.board_at(spot),
            None if back => self.say("Nothing left before", Level::Info),
            None => self.say("Nothing left after", Level::Info),
        }
    }

    /// The board as it was left: that board, filtered, on that card. One
    /// that is not the board shown is asked for, and its card highlighted
    /// when it arrives.
    fn board_at(&mut self, spot: jumps::BoardSpot) {
        self.detail = None;
        if let Some((step, _)) = self.opening.take() {
            self.said_done(&opening(&step.key));
        }
        if spot.filter != self.board.filter() {
            self.board.set_filter(spot.filter);
            self.board.clamp();
            self.save_filter();
        }
        match (spot.id, spot.card) {
            (Some(id), card) if self.board_id() != Some(&id) => {
                self.load_board(id.clone());
                self.card_after = card.map(|card| (id, card));
            }
            (_, Some(card)) => self.board.select(&card),
            (_, None) => {}
        }
    }

    /// An issue opened afresh, the view on screen left for it.
    fn open_detail(&mut self, key: IssueKey) {
        self.leave();
        self.go_to(jumps::Spot::top(key), None);
    }

    /// Opens at once from its last full read, brought up to the board's
    /// copy, or from the board's copy; one neither read nor on the board
    /// (a remote search hit) opens when it has been read. `jump` is the
    /// way of the step that asked for it, if one did.
    fn go_to(&mut self, spot: jumps::Spot, jump: Option<bool>) {
        let key = spot.key.clone();
        let board = self.latest.as_ref().and_then(|s| s.issues.iter().find(|i| i.key == key));
        let view = match (self.read.get(&key), board) {
            (Some(read), board) => {
                let mut read = read.clone();
                if let Some(issue) = board.filter(|i| kolum_app::supersedes(i, &read.issue)) {
                    kolum_app::refresh(&mut std::sync::Arc::make_mut(&mut read).issue, issue);
                }
                let mut view = DetailView::new(read.issue.clone());
                view.loaded = Some(read);
                Some(view)
            }
            (None, Some(issue)) => Some(DetailView::new(issue.clone())),
            (None, None) => None,
        };
        match view {
            Some(view) => {
                self.opening = None;
                self.show_view(view, &spot);
            }
            None => {
                self.say(opening(&key), Level::Info);
                self.opening = Some((spot, jump));
            }
        }
        self.effects.push(Effect::Send(Command::LoadIssue(key)));
    }
    /// `gp`: the issue's parent, an epic most often.
    fn open_parent(&mut self, issue: &kolum_domain::Issue) {
        match &issue.parent {
            Some(parent) => self.open_detail(parent.key.clone()),
            None => self.say(format!("{} has no parent", issue.key), Level::Info),
        }
    }

    fn open_picker(&mut self, picker: Box<dyn AnyPicker>) {
        self.close_picker();
        self.picker = Some(picker);
        self.history_pos = None;
    }

    /// The board's issues, each as read whole when it has been: the board's
    /// copy has no description on Jira Cloud.
    /// Or, `linking`, the other end of a link: among them, or, remote, any.
    fn open_issue_picker(&mut self, linking: Option<sources::Linking>) {
        let board = self.board_issues();
        let issues =
            board.iter().map(|i| self.issue_in_full(&i.key).unwrap_or_else(|| i.clone())).collect();
        let me = self.me.as_ref().map(|u| u.id.clone());
        self.open_picker(Box::new(Picker::new(
            sources::IssueSource { issues, me, remote: None, linking },
            self.waker.clone(),
        )));
    }

    /// The built-in themes, then the theme files.
    fn theme_names(&self) -> Vec<String> {
        let mut names: Vec<String> = theme::BUILTIN.iter().map(|s| s.to_string()).collect();
        if let Some(dir) = &self.themes_dir
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            let mut files: Vec<String> = entries
                .filter_map(|e| e.ok()?.path().file_stem()?.to_str().map(String::from))
                .filter(|n| !names.contains(n))
                .collect();
            files.sort();
            names.extend(files);
        }
        names
    }

    fn open_theme_picker(&mut self) {
        let names = self.theme_names();
        self.open_picker(Box::new(Picker::new(sources::ThemeSource { names }, self.waker.clone())));
    }

    /// Keeps the picker for `picker_resume`, and undoes a theme preview
    /// that was not confirmed.
    fn close_picker(&mut self) {
        if let Some(p) = self.picker.take() {
            self.last_picker = Some(p);
        }
        self.undo_theme_preview();
    }

    fn undo_theme_preview(&mut self) {
        if let Some((name, theme)) = self.theme_before_preview.take() {
            self.theme_name = name;
            self.theme = theme;
        }
    }

    fn picker_action(&mut self, action: Action, n: i64) {
        let Some(p) = &mut self.picker else { return };
        match action {
            Action::Down => p.move_by(n),
            Action::Up => p.move_by(-n),
            Action::Top => p.move_to(Some(0)),
            Action::Bottom => p.move_to(None),
            Action::InsertMode => p.set_insert(true),
            Action::NormalMode => p.set_insert(false),
            Action::ToggleMark => p.toggle_mark(),
            Action::PreviewDown => p.scroll_preview(5 * n as i32),
            Action::PreviewUp => p.scroll_preview(-5 * n as i32),
            Action::HistoryPrev | Action::HistoryNext => self.recall(action == Action::HistoryPrev),
            Action::ToggleSource => self.toggle_source(),
            action => self.act_in_picker(action),
        }
    }

    /// An action on the picker's choice, or its marks: the query that
    /// found them goes to the history.
    fn act_in_picker(&mut self, action: Action) {
        let Some(p) = &mut self.picker else { return };
        let query = p.query().to_string();
        match p.act(action) {
            Some(pick) => {
                if !query.is_empty() && self.history.last() != Some(&query) {
                    self.history.push(query);
                }
                self.pick(pick);
            }
            None if action == Action::Confirm => {}
            None => self.unavailable(action),
        }
    }

    /// Local or remote. Going remote searches straight away, with what is
    /// already typed.
    fn toggle_source(&mut self) {
        let Some(p) = &mut self.picker else { return };
        match p.toggle_remote() {
            Some(true) => self.search_due = Some(self.now),
            Some(false) => self.search_due = None,
            None => self.say("This picker has no remote search", Level::Warn),
        }
    }

    fn search(&mut self) {
        self.search_due = None;
        let Some(p) = self.picker.as_mut().filter(|p| p.is_remote()) else { return };
        if p.finds_users() {
            let name = p.query().trim().to_string();
            p.set_loading(!name.is_empty());
            if !name.is_empty() {
                self.effects.push(Effect::Send(Command::FindUsers(name)));
            }
            return;
        }
        self.search_id += 1;
        p.set_loading(true);
        let mut query = kolum_app::parse_query(p.query());
        if let Some(snapshot) = self.board.snapshot() {
            query = snapshot.qualify(query);
        }
        self.effects.push(Effect::Send(Command::Search { id: self.search_id, query }));
    }

    /// Steps through past queries, newest first.
    fn recall(&mut self, older: bool) {
        let len = self.history.len();
        let pos = match (self.history_pos, older) {
            (None, true) if len > 0 => Some(len - 1),
            (Some(i), true) => Some(i.saturating_sub(1)),
            (Some(i), false) if i + 1 < len => Some(i + 1),
            _ => None,
        };
        self.history_pos = pos;
        let query = pos.map(|i| self.history[i].clone()).unwrap_or_default();
        if let Some(p) = &mut self.picker {
            p.set_query(&query);
            if p.is_remote() {
                p.set_loading(true);
                self.search_due = Some(self.now + self.remote_debounce);
            }
        }
    }

    fn pick(&mut self, pick: Pick) {
        // Confirmed: closing the picker keeps the theme it previewed.
        if let Pick::Theme(_) = pick {
            self.theme_before_preview = None;
        }
        self.close_picker();
        self.picked(pick);
    }

    /// A flat routing: each choice to the one handler that does it, once
    /// the picker is closed.
    fn picked(&mut self, pick: Pick) {
        match pick {
            Pick::OpenIssue(key) => self.open_picked(key),
            Pick::Copy(text) => self.copy(text),
            Pick::OpenUrl(url) => self.effects.push(Effect::Open(url)),
            Pick::Theme(name) => self.set_theme(&name),
            Pick::OnIssues(action, keys) => self.issue_action(action, keys),
            Pick::Transition { keys, transition } => self.transition(keys, transition),
            Pick::Act(choice) => {
                let keys = choice.on.iter().map(|(key, _)| key.clone()).collect();
                self.offered(kolum_app::chosen(choice), &Asked { keys, kind: None, typed: false });
            }
            Pick::Assign { keys, user } => self.assign(keys, user),
            Pick::Mention(user) => self.mentioned(Some(&user)),
            Pick::People(tokens) => self.show_people(&tokens),
            Pick::Board(id) => self.switch_board(id),
            Pick::EditField { key, entry } => self.edit_field(key, entry),
            Pick::SetField { key, field, value } => self.set_field(key, &field, value),
            Pick::Run(action) => self.dispatch(action, None),
            Pick::Relation { key, kind, outward } => {
                self.open_issue_picker(Some((key, kind, outward)))
            }
            Pick::Link { key, link, other } => {
                self.say(format!("{key} {} {}", link.relation(), link.other), Level::Info);
                self.write(vec![kolum_app::link_write(key, link, other)]);
            }
            // Only a hover asks for it: see `preview_hovered`.
            Pick::Read(_) => {}
            Pick::Unlink { key, id, other } => {
                self.say(format!("{key}: the link to {other} removed"), Level::Info);
                self.write(vec![kolum_app::unlink_write(key, id)]);
            }
            Pick::EditComment { key, comment } => self.edit_comment(key, &comment),
        }
    }

    fn open_picked(&mut self, key: IssueKey) {
        self.board.select(&key);
        self.open_detail(key);
    }

    fn copy(&mut self, text: String) {
        self.say(format!("Copied {text}"), Level::Info);
        self.effects.push(Effect::Copy(text));
    }

    fn switch_board(&mut self, id: kolum_domain::BoardId) {
        self.close_detail();
        self.load_board(id);
    }

    fn load_theme(&self, name: &str) -> Result<Theme, String> {
        let (mut theme, _) = Theme::load(name, self.themes_dir.as_deref())?;
        theme.apply(&self.theme_overrides, "[theme.overrides]");
        Ok(theme)
    }

    fn set_theme(&mut self, name: &str) {
        match self.load_theme(name) {
            Ok(theme) => {
                self.theme = theme;
                self.theme_name = name.to_string();
                self.say(format!("Theme {name}"), Level::Info);
            }
            Err(e) => self.say(e, Level::Error),
        }
    }

    /// The highlighted theme shows at once; a linked issue not at hand is read.
    fn preview_hovered(&mut self) {
        match self.picker.as_ref().and_then(|p| p.hovered()) {
            Some(Pick::Theme(name)) => self.preview_theme(name),
            Some(Pick::Read(key)) if self.previewed.insert(key.clone()) => {
                self.effects.push(Effect::Send(Command::LoadIssue(key)));
            }
            _ => {}
        }
    }

    /// Until confirmed: closing puts the theme from before back.
    fn preview_theme(&mut self, name: String) {
        if name == self.theme_name {
            return;
        }
        if let Ok(theme) = self.load_theme(&name) {
            let before = std::mem::replace(&mut self.theme, theme);
            let old_name = std::mem::replace(&mut self.theme_name, name);
            self.theme_before_preview.get_or_insert((old_name, before));
        }
    }

    fn prompt_action(&mut self, action: Action) {
        let Some(prompt) = &mut self.prompt else { return };
        match action {
            Action::Down => self.walk_proposals(1),
            Action::Up => self.walk_proposals(-1),
            Action::AcceptProposal => prompt.retype(),
            Action::HideProposals => prompt.hidden = true,
            Action::Confirm => self.confirm_prompt(),
            _ => {}
        }
    }

    /// A theme proposed for `:theme` shows at once.
    fn walk_proposals(&mut self, step: isize) {
        if let Some(name) = self.prompt.as_mut().and_then(|p| p.walk(step)) {
            self.preview_theme(name);
        }
    }

    fn confirm_prompt(&mut self) {
        let Some(prompt) = self.prompt.take() else { return };
        self.undo_theme_preview();
        match prompt.kind {
            PromptKind::Command => self.run_command(prompt.input.text().trim()),
            PromptKind::Field => self.confirm_field(prompt.input.text()),
            PromptKind::Filter if self.filters_board() => self.save_filter(),
            PromptKind::Filter => {}
        }
    }

    /// The `:` line.
    fn run_command(&mut self, line: &str) {
        let (name, arg) = line.split_once(' ').map_or((line, ""), |(n, a)| (n, a.trim()));
        let name = ALIASES.iter().find(|(alias, _)| *alias == name).map_or(name, |(_, full)| full);
        match name {
            "" => {}
            "theme" => self.theme_line(arg),
            "board" => self.board_line(arg),
            "jql" => self.jql(arg),
            _ => self.run_action(name),
        }
    }

    /// `:theme name`, or the theme picker.
    fn theme_line(&mut self, arg: &str) {
        match arg {
            "" => self.open_theme_picker(),
            name => self.set_theme(name),
        }
    }

    /// `:board id`, or the board picker.
    fn board_line(&mut self, arg: &str) {
        match arg {
            "" => self.dispatch(Action::PickerBoards, None),
            id => self.switch_board(kolum_domain::BoardId::new(id)),
        }
    }

    /// The remote picker, searching `arg` as JQL when there is one.
    fn jql(&mut self, arg: &str) {
        self.dispatch(Action::PickerRemote, None);
        if let Some(p) = self.picker.as_mut().filter(|_| !arg.is_empty()) {
            p.set_query(&format!("!{arg}"));
        }
    }

    /// Any action, by the name its key binding gives it.
    fn run_action(&mut self, name: &str) {
        match Action::from_name(name) {
            Some(action) => self.dispatch(action, None),
            None => self.say(format!("Not a command: {name}"), Level::Error),
        }
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let theme = self.theme.clone();
        let area = frame.area();
        frame.render_widget(Block::new().style(Style::new().bg(theme.bg).fg(theme.fg)), area);
        let [main, status] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
        let me = self.me.as_ref().map(|u| &u.id);
        let [avatar_url, shot_url] = self.pictures();
        let none = String::new();
        let (a, s) = (avatar_url.as_ref().unwrap_or(&none), shot_url.as_ref().unwrap_or(&none));
        // Two pictures from one map: both borrowed at once, by distinct keys.
        let [avatar, shot] = if a == s {
            [self.avatars.get_mut(a), None]
        } else {
            self.avatars.get_disjoint_mut([a, s])
        };
        let pictures = detail::Pictures { avatar: ready(avatar), shot: ready(shot) };
        match &mut self.detail {
            Some(d) => {
                let shown = detail::Shown {
                    fields: self.ui.detail_fields.as_deref(),
                    sections: self.ui.detail_sections.as_deref(),
                    layout: self.layouts.get(&kolum_app::layout_key(d.issue())),
                };
                d.draw(frame, main, &theme, shown, me, pictures)
            }
            None => {
                let [head, rule, body] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(0),
                ])
                .areas(main);
                let (header, lit) = self.board_header(&theme);
                frame.render_widget(Paragraph::new(header), head);
                frame.render_widget(Paragraph::new(logo(&theme)).right_aligned(), head);
                frame.render_widget(glyph::rule("━", rule.width as usize, lit, &theme), rule);
                let ctx = DrawCtx {
                    theme: &theme,
                    fields: &self.ui.card_fields,
                    me,
                    status: self.on_filter(),
                };
                self.board.draw(frame, body, &ctx);
            }
        }
        self.draw_viewer(frame, main, &theme);
        if let Some(p) = &mut self.picker {
            p.draw(frame, centered(main, 90, 85), &theme, self.picker_layout);
        }
        if let Some(scroll) = self.help {
            let area = centered(main, 80, 90);
            let title = match self.help_filter.as_str() {
                "" => "Keys  (/ to search, j/k to scroll, q to close)".to_string(),
                filter => format!("Keys matching “{filter}”  (Esc to clear)"),
            };
            let block = popup(&title, &theme);
            self.help_page.set(block.inner(area).height);
            let lines = help::lines(&self.keymap, &theme, &self.help_filter);
            frame.render_widget(Clear, area);
            frame.render_widget(Paragraph::new(lines).block(block).scroll((scroll, 0)), area);
        }
        if !self.problems.is_empty() {
            let area = centered(main, 70, 60);
            let mut lines: Vec<Line> = self
                .problems
                .iter()
                .map(|p| {
                    Line::from(vec![
                        Span::styled("• ", Style::new().fg(theme.warn)),
                        Span::raw(p.clone()),
                    ])
                })
                .collect();
            lines.extend([
                Line::default(),
                Line::from(Span::styled("Press any key", Style::new().fg(theme.muted))),
            ]);
            frame.render_widget(Clear, area);
            let block = popup("Config problems", &theme);
            frame
                .render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), area);
        }
        self.draw_which_key(frame, main, &theme);
        let lead_x = self.draw_status(frame, status, &theme);
        self.draw_proposals(frame, main, lead_x, &theme);
        if let Some(asked) = &self.confirming {
            let (yes, no) = (self.answer(Action::Confirm), self.answer(Action::Close));
            asked.draw(frame, main, &theme, &yes, &no);
        }
    }

    /// The first key bound to this answer to the box, if any.
    fn answer(&self, action: Action) -> String {
        let rows = self.keymap.help_rows(Context::Confirm);
        let keys = rows.into_iter().find(|(_, a)| *a == action).map(|(keys, _)| keys);
        keys.and_then(|k| k.split(' ').next().map(String::from)).unwrap_or_default()
    }

    /// gh-dash's tab row: the board and its size, then the swimlanes as
    /// tabs `s` steps through, then what narrows or delays it.
    /// Also the cells of the active tab, for the rule under it.
    fn board_header(&self, theme: &Theme) -> (Line<'static>, std::ops::Range<usize>) {
        let mut spans = vec![];
        let mut lit = 0..0;
        if let Some(s) = self.board.snapshot() {
            spans.push(Span::styled(
                format!(" {} ", s.board.name),
                Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
            ));
            let cut = if s.issues.len() >= s.board.most_issues() { "first " } else { "" };
            spans.push(Span::styled(
                format!("{:?} · {cut}{} issues ", s.board.kind, s.issues.len()),
                Style::new().fg(theme.muted),
            ));
            spans.push(Span::styled("│", Style::new().fg(theme.border)));
            let labels = Swimlanes::ALL.map(Swimlanes::label);
            let active = Swimlanes::ALL
                .iter()
                .position(|&l| l == self.board.swimlanes())
                .unwrap_or_default();
            let at = Line::from(spans.clone()).width();
            let (tabs, tab) = glyph::tabs(&labels, active, theme);
            spans.extend(tabs);
            lit = at + tab.start..at + tab.end;
            spans.push(Span::styled("│", Style::new().fg(theme.border)));
            if self.board_cached {
                spans.push(Span::styled("  cached, syncing…", Style::new().fg(theme.warn)));
            }
        }
        if !self.board.filter().is_empty() {
            spans.push(Span::styled(
                format!("   /{}", self.board.filter()),
                Style::new().fg(theme.match_highlight),
            ));
        }
        (Line::from(spans), lit)
    }

    /// The status line's badge.
    fn mode(&self, theme: &Theme) -> (&'static str, ratatui::style::Color) {
        match self.focus() {
            Focus::Prompt => ("COMMAND", theme.mode_command),
            Focus::Picker if self.picker.as_ref().is_some_and(|p| p.is_insert()) => {
                ("INSERT", theme.ok)
            }
            Focus::Board if self.board.visual.is_some() => ("VISUAL", theme.mode_visual),
            _ => ("NORMAL", theme.accent),
        }
    }

    /// Returns the column where the `:` or `/` line starts.
    fn draw_status(&self, frame: &mut Frame, area: Rect, theme: &Theme) -> u16 {
        let (mode, color) = self.mode(theme);
        let mut left = vec![
            Span::styled(
                format!(" {mode} "),
                Style::new().bg(color).fg(theme.badge_fg).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ];
        let lead_x = area.x + Line::from(left.clone()).width() as u16;
        if let Some(prompt) = &self.prompt {
            let lead = match (prompt.kind, &self.field_prompt) {
                (PromptKind::Command, _) => ":".to_string(),
                (PromptKind::Field, Some((_, field))) => format!("{}: ", field.name),
                _ => "/".to_string(),
            };
            let text = prompt.input.text();
            let typed: String = text.chars().take(prompt.input.cursor()).collect();
            let x = lead_x + (width(&lead) + width(&typed)) as u16;
            left.push(Span::raw(format!("{lead}{text}")));
            frame.set_cursor_position((x, area.y));
        } else if let Some((text, level)) = &self.message {
            let color = match level {
                Level::Info => theme.fg,
                Level::Warn => theme.warn,
                Level::Error => theme.error,
            };
            left.push(Span::styled(text.clone(), Style::new().fg(color)));
        }
        let count = self.detail.as_ref().and_then(|d| d.search_count());
        let count = count.map(|(at, of)| format!("  {at}/{of}")).unwrap_or_default();
        let right = Line::from(vec![
            Span::styled(self.resolver.typed(), Style::new().fg(theme.match_highlight)),
            Span::styled(count, Style::new().fg(theme.match_highlight)),
            Span::styled("  ? help ", Style::new().fg(theme.muted)),
        ]);
        let bar = Style::new().bg(theme.selection);
        frame.render_widget(Paragraph::new(Line::from(left)).style(bar), area);
        frame.render_widget(Paragraph::new(right).right_aligned(), area);
        lead_x
    }

    /// The `:` line's proposals, just above it, from its first column.
    fn draw_proposals(&self, frame: &mut Frame, area: Rect, lead_x: u16, theme: &Theme) {
        let Some(prompt) = self.prompt.as_ref().filter(|p| !p.hidden) else { return };
        let (_, list) = prompt.proposals();
        if list.is_empty() {
            return;
        }
        let name_width = list.iter().map(|p| width(p.text.trim_end())).max().unwrap_or_default();
        let lines: Vec<Line> = list
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let name = p.text.trim_end();
                let pad = " ".repeat(name_width - width(name));
                let line = Line::from(vec![
                    Span::styled(format!(" {name}{pad}"), Style::new().fg(theme.accent)),
                    Span::styled(format!("  {} ", p.about), Style::new().fg(theme.muted)),
                ]);
                if prompt.chosen == Some(i) {
                    line.style(Style::new().bg(theme.selection))
                } else {
                    line
                }
            })
            .collect();
        let width =
            (lines.iter().map(Line::width).max().unwrap_or_default() as u16 + 2).min(area.width);
        let height = (lines.len() as u16 + 2).min(area.height);
        let rows = height.saturating_sub(2) as usize;
        let scroll = prompt.chosen.map_or(0, |i| (i + 1).saturating_sub(rows)) as u16;
        let x = lead_x.saturating_sub(1).min(area.right().saturating_sub(width));
        let rect = Rect { x, y: area.bottom() - height, width, height };
        let block = glyph::panel("", false, theme);
        frame.render_widget(Clear, rect);
        frame.render_widget(Paragraph::new(lines).block(block).scroll((scroll, 0)), rect);
    }

    /// After a prefix like `g` or `<leader>`, what can follow.
    fn draw_which_key(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let (contexts, text) = self.contexts();
        let layers =
            Layers { tables: contexts.iter().map(|&c| self.keymap.table(c)).collect(), text };
        let next = self.resolver.continuations(&layers);
        if next.is_empty() {
            return;
        }
        let lines: Vec<Line> = next
            .iter()
            .map(|(keys, action)| {
                Line::from(vec![
                    Span::styled(format!(" {keys:<8}"), Style::new().fg(theme.match_highlight)),
                    Span::raw(action.description()),
                ])
            })
            .collect();
        let width =
            (lines.iter().map(Line::width).max().unwrap_or_default() as u16 + 3).min(area.width);
        let height = (lines.len() as u16 + 2).min(area.height);
        let rect = Rect { x: area.right() - width, y: area.bottom() - height, width, height };
        frame.render_widget(Clear, rect);
        let title = format!("{} …", self.resolver.typed());
        frame.render_widget(Paragraph::new(lines).block(popup(&title, theme)), rect);
    }
}

/// Vim's short names for the commands that are actions.
const ALIASES: [(&str, &str); 5] =
    [("q", "quit"), ("q!", "quit"), ("qa", "quit"), ("h", "help"), ("e", "refresh")];

/// The issue a paste names: a link the provider reads, or a key alone.
/// `text` is on one line.
fn pasted(text: &str, issue_at: &dyn Fn(&str) -> Option<IssueKey>) -> Result<IssueKey, String> {
    let short = text::truncate(text, 80);
    if text.starts_with("https://") || text.starts_with("http://") {
        return issue_at(text).ok_or_else(|| format!("Not an issue of this site: {short}"));
    }
    IssueKey::typed(text).ok_or_else(|| format!("No issue in what was pasted: {short}"))
}

/// How far a scrolling action moves, `n` times, with half a page of
/// `half` lines; none for any other action.
fn scroll_step(action: Action, n: i64, half: i64) -> Option<i64> {
    Some(match action {
        Action::Down => n,
        Action::Up => -n,
        Action::HalfPageDown => half * n,
        Action::HalfPageUp => -half * n,
        Action::Top => i64::from(i16::MIN),
        Action::Bottom => i64::from(u16::MAX),
        _ => return None,
    })
}

/// A rich text field's text, empty when it has none yet.
fn rich_value(issue: &kolum_domain::Issue, id: &kolum_domain::FieldId) -> kolum_domain::RichText {
    match issue.value(id) {
        Some(kolum_domain::FieldValue::RichText(text)) => text,
        _ => kolum_domain::RichText::default(),
    }
}

const REFRESHING: &str = "Refreshing…";

const LOSSY: &str = "Jira holds things here that Markdown cannot keep (images, colours, expands): saving rewrites the field without them. ";

fn reading(key: &IssueKey) -> String {
    format!("Reading {key}…")
}

fn opening(key: &IssueKey) -> String {
    format!("Opening {key}…")
}

/// gh-dash's logo, on the right of the tab row: the name on a pill of
/// the selection, and the version.
fn logo(theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            " KOLUM ",
            Style::new().fg(theme.accent).bg(theme.selection).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {} ", env!("CARGO_PKG_VERSION")), Style::new().fg(theme.muted)),
    ])
}

fn popup(title: &str, theme: &Theme) -> Block<'static> {
    glyph::panel(title, true, theme)
}

fn centered(area: Rect, width_pct: u16, height_pct: u16) -> Rect {
    let [row] =
        Layout::vertical([Constraint::Percentage(height_pct)]).flex(Flex::Center).areas(area);
    let [cell] =
        Layout::horizontal([Constraint::Percentage(width_pct)]).flex(Flex::Center).areas(row);
    cell
}
