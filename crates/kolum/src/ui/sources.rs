//! The pickers the app opens. Each is a few lines over [`PickerSource`].

use super::glyph;
use super::picker::{Pick, PickerSource};
use super::rich;
use crate::keymap::{Action, Keymap};
use crate::theme::Theme;
use kolum_app::{Choice, parse_query};
use kolum_domain::{CloseReason, Filter, Issue, IssueAction, Query, UserId};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};

/// Local (`None`) or remote, nothing found yet; whether now remote.
fn toggle<T>(found: &mut Option<Vec<T>>) -> bool {
    *found = match found {
        Some(_) => None,
        None => Some(vec![]),
    };
    found.is_some()
}

/// The board's issues, matched locally; or, in remote mode, whatever the
/// provider's search last answered, in its order.
pub struct IssueSource {
    pub issues: Vec<Issue>,
    pub me: Option<UserId>,
    pub remote: Option<Vec<Issue>>,
    /// Picking the other end of a link from this issue, not one to open.
    pub linking: Option<Linking>,
}

/// A link being made: from this issue, of this kind, outward or not.
pub type Linking = (kolum_domain::IssueKey, kolum_domain::LinkType, bool);

fn filter_of(query: &str) -> Filter {
    match parse_query(query) {
        Query::Filter(f) => f,
        // A native query means nothing locally: everything stays a
        // candidate, and the text after `!` is matched as typed.
        Query::Native(text) => Filter { text: Some(text), ..Filter::default() },
    }
}

impl IssueSource {
    /// The issue opens, or becomes the other end of the link being made.
    fn confirm(&self, issue: &Issue) -> Pick {
        let Some((key, kind, outward)) = &self.linking else {
            return Pick::OpenIssue(issue.key.clone());
        };
        let link = kolum_domain::NewLink {
            kind: kind.clone(),
            outward: *outward,
            other: issue.key.clone(),
        };
        Pick::Link { key: key.clone(), link, other: issue.as_ref() }
    }
}

impl PickerSource for IssueSource {
    type Item = Issue;

    fn title(&self) -> String {
        match &self.linking {
            Some((key, kind, outward)) => format!("{key} {} …", kind.phrase(*outward)),
            None => "Issues".into(),
        }
    }

    /// An issue is no other end of its own link.
    fn candidates(&self, query: &str) -> Vec<Issue> {
        let linked = self.linking.as_ref().map(|(key, ..)| key);
        let other = |i: &&Issue| Some(&i.key) != linked;
        if let Some(found) = &self.remote {
            return found.iter().filter(other).cloned().collect();
        }
        let filter = filter_of(query);
        let me = self.me.clone().unwrap_or_else(|| UserId::new(""));
        self.issues
            .iter()
            .filter(|i| filter.matches_fields(i, &me))
            .filter(other)
            .cloned()
            .collect()
    }

    fn scope(&self, query: &str) -> String {
        match self.remote {
            Some(_) => "remote".into(),
            None => format!("{:?}", Filter { text: None, ..filter_of(query) }),
        }
    }

    /// Remote results come ranked by the provider and already match.
    fn pattern(&self, query: &str) -> String {
        match self.remote {
            Some(_) => String::new(),
            None => filter_of(query).text.unwrap_or_default(),
        }
    }

    fn toggle_remote(&mut self) -> Option<bool> {
        Some(toggle(&mut self.remote))
    }

    fn receive(&mut self, issues: Vec<Issue>) {
        if self.remote.is_some() {
            self.remote = Some(issues);
        }
    }

    fn haystack(&self, issue: &Issue) -> String {
        format!("{} {}", issue.key, issue.title)
    }

    fn preview(&self, issue: &Issue, theme: &Theme, cols: u16) -> Option<Text<'static>> {
        Some(issue_preview(issue, theme, cols))
    }

    fn act(&self, issues: &[Issue], action: Action) -> Option<Pick> {
        let first = issues.first()?;
        Some(match action {
            Action::Confirm => self.confirm(first),
            Action::OpenBrowser => Pick::OpenUrl(first.url.clone()?),
            Action::CopyKey => {
                Pick::Copy(issues.iter().map(|i| i.key.to_string()).collect::<Vec<_>>().join(" "))
            }
            Action::Transition | Action::Assign => {
                Pick::OnIssues(action, issues.iter().map(|i| i.key.clone()).collect())
            }
            _ => return None,
        })
    }
}

fn issue_preview(issue: &Issue, theme: &Theme, cols: u16) -> Text<'static> {
    // The issue view's header, small: the key and the title on a band
    // of the selection, then the status pill and who has it.
    let muted = Style::new().fg(theme.muted);
    let band = |mut spans: Vec<Span<'static>>| {
        let used: usize = spans.iter().map(|s| super::text::width(&s.content)).sum();
        spans.push(Span::raw(" ".repeat((cols as usize).saturating_sub(used))));
        Line::from(spans).style(Style::new().bg(theme.selection))
    };
    let mut head = vec![
        Span::styled(format!(" {}", issue.key), muted),
        Span::styled(" · ", muted),
        glyph::kind_span(issue, theme),
        Span::styled(format!(" {}", issue.kind.name), muted),
    ];
    if let Some(p) = &issue.priority {
        head.extend([
            Span::styled(" · ", muted),
            glyph::priority_span(p, theme),
            Span::styled(format!(" {}", p.name), muted),
        ]);
    }
    let title = super::text::truncate(&issue.title, (cols as usize).saturating_sub(2));
    let assignee = issue.assignee.as_ref().map_or("Unassigned".into(), |u| u.display_name.clone());
    let mut status = vec![Span::raw(" ")];
    status.extend(glyph::status_badge(issue, theme));
    status.extend([
        Span::styled(" ⋅ ", muted),
        Span::styled(assignee, Style::new().add_modifier(Modifier::BOLD)),
    ]);
    let mut lines = vec![
        band(head),
        band(vec![
            Span::raw(" "),
            Span::styled(title, Style::new().fg(theme.fg).add_modifier(Modifier::BOLD)),
        ]),
        Line::default(),
        Line::from(status),
        Line::default(),
    ];
    lines.extend(rich::lines(issue.description_or_empty(), theme, cols));
    Text::from(lines)
}

/// Every action, with the keys it has now.
pub struct CommandSource {
    pub rows: Vec<(Action, Option<String>)>,
}

impl CommandSource {
    pub fn new(keymap: &Keymap) -> Self {
        CommandSource { rows: Action::ALL.iter().map(|&a| (a, keymap.keys_for(a))).collect() }
    }
}

impl PickerSource for CommandSource {
    type Item = (Action, Option<String>);

    fn title(&self) -> String {
        "Commands".into()
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.rows.clone()
    }

    fn haystack(&self, (action, keys): &Self::Item) -> String {
        let keys = keys.as_deref().unwrap_or("");
        format!("{:<40} {:<22} {keys}", action.description(), action.name())
    }

    fn act(&self, items: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm).then(|| Pick::Run(items[0].0))
    }
}

/// Theme names; highlighting one shows it at once.
pub struct ThemeSource {
    pub names: Vec<String>,
}

impl PickerSource for ThemeSource {
    type Item = String;

    fn title(&self) -> String {
        "Themes".into()
    }

    fn candidates(&self, _query: &str) -> Vec<String> {
        self.names.clone()
    }

    fn haystack(&self, name: &String) -> String {
        name.clone()
    }

    fn act(&self, names: &[String], action: Action) -> Option<Pick> {
        (action == Action::Confirm).then(|| Pick::Theme(names[0].clone()))
    }

    fn hover(&self, name: &String) -> Option<Pick> {
        Some(Pick::Theme(name.clone()))
    }
}

/// The provider's boards.
pub struct BoardChoice {
    pub boards: Vec<kolum_domain::BoardSummary>,
}

impl PickerSource for BoardChoice {
    type Item = kolum_domain::BoardSummary;

    fn title(&self) -> String {
        "Boards".into()
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.boards.clone()
    }

    fn haystack(&self, b: &Self::Item) -> String {
        let project = b.project.as_ref().map(|p| format!("  {}", p.key)).unwrap_or_default();
        format!("{}{project}  {:?} #{}", b.name, b.kind, b.id)
    }

    fn act(&self, boards: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm).then(|| Pick::Board(boards[0].id.clone()))
    }
}

/// The transitions open to the issues in `keys`.
pub struct TransitionChoice {
    pub keys: Vec<kolum_domain::IssueKey>,
    pub transitions: Vec<kolum_domain::Transition>,
}

impl PickerSource for TransitionChoice {
    type Item = kolum_domain::Transition;

    fn title(&self) -> String {
        titled("Move", &self.keys)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.transitions.clone()
    }

    fn haystack(&self, t: &Self::Item) -> String {
        if t.name == t.to.name { t.name.clone() } else { format!("{} → {}", t.name, t.to.name) }
    }

    fn act(&self, ts: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm)
            .then(|| Pick::Transition { keys: self.keys.clone(), transition: ts[0].clone() })
    }
}

/// What can be done to the issues in `keys`, as a whole.
pub struct ActionChoice {
    pub keys: Vec<kolum_domain::IssueKey>,
    pub choices: Vec<Choice>,
}

/// The action, how many of the issues it is open on, when not all, and
/// what goes along.
pub fn choice_name(choice: &Choice) -> String {
    let some =
        (choice.on.len() < choice.of).then(|| format!("{} of {}", choice.on.len(), choice.of));
    let along = match choice.subtasks().len() {
        0 => None,
        n => Some(format!("with {}", super::text::plural(n, "sub-task"))),
    };
    let more: Vec<String> = some.into_iter().chain(along).collect();
    let more = if more.is_empty() { "".into() } else { format!(" ({})", more.join(", ")) };
    format!("{}{more}", action_name(choice.action()))
}

impl PickerSource for ActionChoice {
    type Item = Choice;

    fn title(&self) -> String {
        titled("Actions", &self.keys)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.choices.clone()
    }

    fn haystack(&self, choice: &Self::Item) -> String {
        choice_name(choice)
    }

    fn act(&self, choices: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm).then(|| Pick::Act(choices[0].clone()))
    }
}

pub fn action_name(action: &IssueAction) -> &'static str {
    match action {
        IssueAction::Watch => "Watch",
        IssueAction::Unwatch => "Stop watching",
        IssueAction::Vote => "Vote",
        IssueAction::Unvote => "Take the vote back",
        IssueAction::Close(None) => "Close",
        IssueAction::Close(Some(CloseReason::Completed)) => "Close as completed",
        IssueAction::Close(Some(CloseReason::NotPlanned)) => "Close as not planned",
        IssueAction::Reopen => "Reopen",
        IssueAction::Lock => "Lock the conversation",
        IssueAction::Unlock => "Unlock the conversation",
        IssueAction::Pin => "Pin",
        IssueAction::Unpin => "Unpin",
        IssueAction::Archive { .. } => "Archive",
        IssueAction::Unarchive => "Unarchive",
        IssueAction::Delete { .. } => "Delete…",
    }
}

/// Who to assign the issues in `keys` to: `None` unassigns.
/// Whom to assign, or to put in a user field: those on the board; and,
/// remote, whomever the provider found for what is typed.
pub struct UserChoice {
    pub keys: Vec<kolum_domain::IssueKey>,
    pub users: Vec<Option<kolum_domain::User>>,
    /// A user field to set instead of the assignee.
    pub field: Option<kolum_domain::EditableField>,
    pub found: Option<Vec<kolum_domain::User>>,
}

impl PickerSource for UserChoice {
    type Item = Option<kolum_domain::User>;

    fn title(&self) -> String {
        match &self.field {
            Some(field) => format!("{} of {}", field.name, self.keys[0]),
            None => titled("Assign", &self.keys),
        }
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        let known = |u: &kolum_domain::User| self.users.iter().flatten().any(|k| k.id == u.id);
        let found = self.found.iter().flatten().filter(|u| !known(u)).cloned().map(Some);
        self.users.iter().cloned().chain(found).collect()
    }

    fn toggle_remote(&mut self) -> Option<bool> {
        Some(toggle(&mut self.found))
    }

    fn finds_users(&self) -> bool {
        true
    }

    fn receive_users(&mut self, users: Vec<kolum_domain::User>) {
        if self.found.is_some() {
            self.found = Some(users);
        }
    }

    fn haystack(&self, user: &Self::Item) -> String {
        user.as_ref()
            .map_or("Unassigned".into(), |u| format!("{} ({})", u.display_name, u.initials()))
    }

    fn act(&self, users: &[Self::Item], action: Action) -> Option<Pick> {
        if action != Action::Confirm {
            return None;
        }
        let user = users[0].clone();
        Some(match &self.field {
            Some(field) => Pick::SetField {
                key: self.keys[0].clone(),
                field: field.clone(),
                value: user.map(kolum_domain::FieldValue::User),
            },
            None => Pick::Assign { keys: self.keys.clone(), user },
        })
    }
}

/// Whom a comment's `@name` is, among those it may be. Esc leaves it as
/// written.
pub struct MentionChoice {
    pub name: String,
    pub users: Vec<kolum_domain::User>,
}

impl PickerSource for MentionChoice {
    type Item = kolum_domain::User;

    fn title(&self) -> String {
        format!("Who is @{}? Esc leaves it as text", self.name)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.users.clone()
    }

    fn haystack(&self, user: &Self::Item) -> String {
        format!("{} ({})", user.display_name, user.initials())
    }

    fn act(&self, users: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm).then(|| Pick::Mention(users[0].clone()))
    }
}

/// The fields of an issue, each with what it holds now: the one picked
/// opens the editor its kind calls for.
pub struct FieldChoice {
    pub key: kolum_domain::IssueKey,
    pub fields: Vec<(super::FieldEntry, String, kolum_domain::RichText)>,
}

impl PickerSource for FieldChoice {
    type Item = (super::FieldEntry, String, kolum_domain::RichText);

    fn title(&self) -> String {
        titled("Edit", std::slice::from_ref(&self.key))
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.fields.clone()
    }

    fn haystack(&self, (_, name, _): &Self::Item) -> String {
        name.clone()
    }

    fn preview(
        &self,
        (_, _, text): &Self::Item,
        theme: &Theme,
        cols: u16,
    ) -> Option<Text<'static>> {
        Some(Text::from(rich::lines(text, theme, cols)))
    }

    fn act(&self, fields: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm)
            .then(|| Pick::EditField { key: self.key.clone(), entry: fields[0].0.clone() })
    }
}

/// The board's sprints for a sprint field; `None` takes the issue out.
pub struct SprintChoice {
    pub key: kolum_domain::IssueKey,
    pub field: kolum_domain::EditableField,
    pub sprints: Vec<Option<kolum_domain::Sprint>>,
}

impl PickerSource for SprintChoice {
    type Item = Option<kolum_domain::Sprint>;

    fn title(&self) -> String {
        format!("{} of {}", self.field.name, self.key)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.sprints.clone()
    }

    fn haystack(&self, sprint: &Self::Item) -> String {
        sprint.as_ref().map_or("None".into(), |s| s.name.clone())
    }

    fn act(&self, sprints: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm).then(|| Pick::SetField {
            key: self.key.clone(),
            field: self.field.clone(),
            value: sprints[0].clone().map(kolum_domain::FieldValue::Sprint),
        })
    }
}

/// The values a choice field allows (a priority with its rank), and
/// `None` to empty it when it may be empty. Tab marks several for a field
/// that takes many.
pub struct OptionChoice {
    pub key: kolum_domain::IssueKey,
    pub field: kolum_domain::EditableField,
    pub options: Vec<Option<kolum_domain::FieldValue>>,
}

impl PickerSource for OptionChoice {
    type Item = Option<kolum_domain::FieldValue>;

    fn title(&self) -> String {
        format!("{} of {}", self.field.name, self.key)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.options.clone()
    }

    fn haystack(&self, option: &Self::Item) -> String {
        option.as_ref().map_or_else(|| "None".into(), |v| v.to_input())
    }

    fn act(&self, chosen: &[Self::Item], action: Action) -> Option<Pick> {
        use kolum_domain::{FieldKind, FieldValue};
        if action != Action::Confirm {
            return None;
        }
        let picked: Vec<&FieldValue> = chosen.iter().flatten().collect();
        let many = matches!(self.field.kind, FieldKind::Choice { many: true, .. });
        let value = match picked.first() {
            None => None,
            Some(_) if many => {
                Some(FieldValue::Options(picked.iter().map(|v| v.to_input()).collect()))
            }
            Some(&one) => Some(one.clone()),
        };
        Some(Pick::SetField { key: self.key.clone(), field: self.field.clone(), value })
    }
}

/// "Move ACME-1, ACME-2": what a picker does, to which issues.
/// The kinds of link for an issue, each way round that reads differently.
pub struct RelationChoice {
    pub key: kolum_domain::IssueKey,
    pub relations: Vec<(kolum_domain::LinkType, bool)>,
}

impl RelationChoice {
    pub fn new(key: kolum_domain::IssueKey, kinds: Vec<kolum_domain::LinkType>) -> Self {
        let both = |k: kolum_domain::LinkType| {
            let inward = (k.inward != k.outward).then(|| (k.clone(), false));
            std::iter::once((k, true)).chain(inward)
        };
        RelationChoice { key, relations: kinds.into_iter().flat_map(both).collect() }
    }
}

impl PickerSource for RelationChoice {
    type Item = (kolum_domain::LinkType, bool);

    fn title(&self) -> String {
        format!("Link {}", self.key)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.relations.clone()
    }

    fn haystack(&self, (kind, outward): &Self::Item) -> String {
        kind.phrase(*outward).to_string()
    }

    fn act(&self, items: &[Self::Item], action: Action) -> Option<Pick> {
        let (kind, outward) = items.first()?.clone();
        (action == Action::Confirm).then(|| Pick::Relation { key: self.key.clone(), kind, outward })
    }
}

/// An issue's links, and its children when they are to open: Enter opens
/// the one picked, or removes its link.
pub struct LinkChoice {
    pub key: kolum_domain::IssueKey,
    pub links: Vec<kolum_domain::IssueLink>,
    /// The linked issues at hand, to preview; one read on hover joins them.
    pub issues: Vec<Issue>,
    pub remove: bool,
}

impl PickerSource for LinkChoice {
    type Item = kolum_domain::IssueLink;

    fn title(&self) -> String {
        let verb = if self.remove { "Remove a link of" } else { "Linked to" };
        format!("{verb} {}", self.key)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.links.clone()
    }

    fn haystack(&self, link: &Self::Item) -> String {
        format!("{:<14} {} {}", link.relation, link.issue.key, link.issue.title)
    }

    fn preview(&self, link: &Self::Item, theme: &Theme, cols: u16) -> Option<Text<'static>> {
        Some(match self.issues.iter().find(|i| i.key == link.issue.key) {
            Some(issue) => issue_preview(issue, theme, cols),
            None => super::detail::ref_line(&link.issue, "", theme).into(),
        })
    }

    /// One not at hand is read, to preview it in full.
    fn hover(&self, link: &Self::Item) -> Option<Pick> {
        let known = self.issues.iter().any(|i| i.key == link.issue.key);
        (!known).then(|| Pick::Read(link.issue.key.clone()))
    }

    fn learn(&mut self, issue: Issue) {
        self.issues.retain(|i| i.key != issue.key);
        self.issues.push(issue);
    }

    fn act(&self, links: &[Self::Item], action: Action) -> Option<Pick> {
        let link = links.first().filter(|_| action == Action::Confirm)?;
        let other = link.issue.key.clone();
        Some(match self.remove {
            true => Pick::Unlink { key: self.key.clone(), id: link.id.clone()?, other },
            false => Pick::OpenIssue(other),
        })
    }
}

/// What an issue points at outside the tracker: Enter opens the one
/// picked in the browser.
pub struct ExternalChoice {
    pub key: kolum_domain::IssueKey,
    pub links: Vec<kolum_domain::ExternalLink>,
}

impl PickerSource for ExternalChoice {
    type Item = kolum_domain::ExternalLink;

    fn title(&self) -> String {
        format!("Development of {}", self.key)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.links.clone()
    }

    fn haystack(&self, link: &Self::Item) -> String {
        let source = link.source.as_deref().unwrap_or_default();
        format!("{:<14} {} {source}", super::detail::external_kind(link.kind), link.title)
    }

    fn act(&self, links: &[Self::Item], action: Action) -> Option<Pick> {
        let link =
            links.first().filter(|_| matches!(action, Action::Confirm | Action::OpenBrowser))?;
        Some(Pick::OpenUrl(link.url.clone()))
    }
}

/// One's own comments on an issue, newest first, to edit one.
pub struct OwnComments {
    pub key: kolum_domain::IssueKey,
    pub comments: Vec<kolum_domain::Comment>,
}

impl PickerSource for OwnComments {
    type Item = kolum_domain::Comment;

    fn title(&self) -> String {
        format!("Edit a comment of yours on {}", self.key)
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.comments.clone()
    }

    fn haystack(&self, c: &Self::Item) -> String {
        let text = c.body.plain_text().split_whitespace().collect::<Vec<_>>().join(" ");
        format!("{}  {text}", super::glyph::datetime(c.created))
    }

    fn act(&self, comments: &[Self::Item], action: Action) -> Option<Pick> {
        let comment = comments.first().filter(|_| action == Action::Confirm)?.clone();
        Some(Pick::EditComment { key: self.key.clone(), comment })
    }
}

fn titled(verb: &str, keys: &[kolum_domain::IssueKey]) -> String {
    let keys: Vec<&str> = keys.iter().map(|k| k.as_str()).collect();
    format!("{verb} {}", keys.join(", "))
}

/// People to show the cards of: everyone, me, the board's assignees by
/// name, no one. Each row is an `@` token for the board filter and what
/// it shows.
pub struct PeopleChoice {
    pub people: Vec<(String, String)>,
}

impl PickerSource for PeopleChoice {
    type Item = (String, String);

    fn title(&self) -> String {
        "Show the cards of (Tab marks several)".into()
    }

    fn candidates(&self, _query: &str) -> Vec<Self::Item> {
        self.people.clone()
    }

    fn haystack(&self, (_, label): &Self::Item) -> String {
        label.clone()
    }

    fn act(&self, people: &[Self::Item], action: Action) -> Option<Pick> {
        (action == Action::Confirm)
            .then(|| Pick::People(people.iter().map(|(token, _)| token.clone()).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kolum_domain::{EditableField, FieldId, FieldKind, FieldValue, IssueKey, Priority};

    /// What confirming the row holding `option` sets the field to.
    fn pick(kind: FieldKind, options: Vec<FieldValue>, option: usize) -> Option<FieldValue> {
        let field = EditableField {
            id: FieldId::new("f"),
            provider_id: FieldId::new("f"),
            name: "Field".into(),
            kind,
            required: false,
            on_issue: true,
        };
        let options: Vec<Option<FieldValue>> = options.into_iter().map(Some).collect();
        let row = options[option].clone();
        let source = OptionChoice { key: IssueKey::parse("ACME-1"), field, options };
        let picked = source.act(&[row], Action::Confirm);
        let Some(Pick::SetField { value, .. }) = picked else { panic!("{picked:?}") };
        value
    }

    #[test]
    fn a_choice_says_how_many_and_what_goes_along() {
        let label = |action: &IssueAction, on: usize, of: usize| {
            let one = (IssueKey::parse("P-1"), action.clone());
            let mut on = vec![one; on];
            // The sub-tasks are the first issue's.
            for (_, action) in &mut on[1..] {
                *action = IssueAction::Archive { subtasks: vec![] };
            }
            let source = ActionChoice { keys: vec![], choices: vec![] };
            source.haystack(&Choice { on, of })
        };
        let archive = |n: u64| IssueAction::Archive {
            subtasks: (0..n).map(|n| IssueKey::new("P", "-", n)).collect(),
        };
        assert_eq!(label(&archive(0), 1, 1), "Archive");
        assert_eq!(label(&archive(3), 1, 1), "Archive (with 3 sub-tasks)");
        assert_eq!(label(&archive(1), 3, 5), "Archive (3 of 5, with 1 sub-task)");
        assert_eq!(label(&IssueAction::Watch, 3, 5), "Watch (3 of 5)");
        assert_eq!(label(&IssueAction::Delete { subtasks: vec![] }, 1, 1), "Delete…");
    }

    /// An option is set as the provider spells it, spaces and all.
    #[test]
    fn an_option_is_picked_as_it_is() {
        let kind = FieldKind::Choice { options: vec!["Mobile ".into()], many: false };
        let mobile = FieldValue::Text("Mobile ".into());
        assert_eq!(pick(kind, vec![mobile.clone()], 0), Some(mobile));
    }

    /// The priority on the row picked, rank and all, even beside one whose
    /// name differs only in case.
    #[test]
    fn a_priority_is_the_one_on_the_row_picked() {
        let named = |rank, name: &str| FieldValue::Priority(Priority { rank, name: name.into() });
        let (loud, high) = (named(0, "HIGH"), named(1, "High"));
        let kind = FieldKind::Priority(vec![]);
        assert_eq!(pick(kind, vec![loud, high.clone()], 1), Some(high));
    }

    async fn acme(key: &str) -> Issue {
        use kolum_domain::IssueReader;
        kolum_provider_fake::FakeProvider::new().issue(&IssueKey::parse(key)).await.unwrap()
    }

    fn preview_of(source: &LinkChoice, link: &kolum_domain::IssueLink) -> String {
        let text = source.preview(link, &crate::ui::test_support::theme(), 60).unwrap();
        text.lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n")
    }

    /// A linked issue at hand previews as in the issue picker, its
    /// description and all; one out of reach, by what the link says of it.
    #[tokio::test]
    async fn a_link_previews_the_issue_it_leads_to() {
        let (near, far) = (acme("ACME-2").await, acme("ACME-3").await);
        let link = |i: &Issue| kolum_domain::IssueLink {
            id: None,
            relation: "blocks".into(),
            issue: i.as_ref(),
        };
        let source = LinkChoice {
            key: IssueKey::parse("ACME-1"),
            links: vec![link(&near), link(&far)],
            issues: vec![near.clone()],
            remove: false,
        };
        let description = near.description_or_empty().plain_text();
        let first = description.lines().find(|l| !l.trim().is_empty()).unwrap();
        assert!(preview_of(&source, &link(&near)).contains(first.trim()));
        let shown = preview_of(&source, &link(&far));
        assert!(shown.contains(far.key.as_str()) && shown.contains(&far.title), "{shown}");
    }
}
