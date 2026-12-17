//! The board: columns of cards, navigated with hjkl.

use super::glyph;
use super::text::{truncate, width, wrap};
use crate::config::{CardField, Swimlanes};
use crate::theme::Theme;
use kolum_app::{BoardSnapshot, parse_query};
use kolum_domain::{Filter, Query};
use kolum_domain::{Issue, IssueKey, UserId};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::cell::{Cell, OnceCell};

/// The tallest card: two lines of title, the epic, the labels, the key
/// line, and a blank one. A card with no labels has no labels line.
const CARD_HEIGHT: u16 = 6;
const MIN_COLUMN_WIDTH: u16 = 28;

#[derive(Debug, Default)]
pub struct BoardView {
    snapshot: Option<BoardSnapshot>,
    /// Index into the board's columns (not the visible ones).
    pub column: usize,
    /// The highlighted card of each column.
    cursor: Vec<usize>,
    /// The live `/` filter: cards whose key, title or labels contain it.
    filter: String,
    pub hide_empty: bool,
    swimlanes: Swimlanes,
    /// Who `@me` in the filter is.
    me: Option<UserId>,
    /// Every column's cards after the filter, as places in the snapshot's
    /// issues: made once from the snapshot, the filter, the swimlanes and
    /// `me`, and emptied by each of their setters, the only way to change
    /// them.
    shown: OnceCell<Vec<Vec<usize>>>,
    /// Cards per column on screen at the last draw, for half-page moves.
    page: Cell<usize>,
    /// The first visible column on screen at the last draw: the columns
    /// slide only when the highlight would leave the screen.
    first: Cell<usize>,
    /// Visual mode: where the range started, in the current column.
    pub visual: Option<usize>,
}

/// The `/` filter, read as the picker reads a query: `@me`, `@name`,
/// `#bug`, `s:`, `l:`, `e:`, `sp:` constrain, and every other word must
/// appear in the key, the title or a label.
struct BoardFilter {
    fields: Filter,
    words: Vec<String>,
}

/// What a prefix looks like before its value is typed: ignored, so the
/// board does not empty itself mid-word.
const BARE_PREFIXES: &[&str] = &["@", "#", "s:", "l:", "e:", "sp:", "!"];

impl BoardFilter {
    fn parse(input: &str) -> Self {
        let fields = match parse_query(input) {
            Query::Filter(f) => f,
            // A raw provider query means nothing on the board: its words
            // are text.
            Query::Native(text) => Filter { text: Some(text), ..Filter::default() },
        };
        let words = fields
            .text
            .iter()
            .flat_map(|t| t.split_whitespace())
            .filter(|w| !BARE_PREFIXES.contains(w))
            .map(str::to_lowercase)
            .collect();
        BoardFilter { fields: Filter { text: None, ..fields }, words }
    }

    fn matches(&self, issue: &Issue, me: &UserId) -> bool {
        let found = |w: &String| {
            issue.key.as_str().to_lowercase().contains(w)
                || issue.title.to_lowercase().contains(w)
                || issue.labels.iter().any(|l| l.to_lowercase().contains(w))
        };
        self.fields.matches_fields(issue, me) && self.words.iter().all(found)
    }
}
impl BoardView {
    /// A fresh snapshot keeps the highlight on the same issue when it is
    /// still there: a refresh must not throw the user back to the top. Of
    /// the same board, each column keeps its own on the same card, or on
    /// the same row when the card left: a change shown at once, or a sync,
    /// leaves the other columns alone.
    pub fn set_snapshot(&mut self, snapshot: BoardSnapshot) {
        let keep = self.selected().map(|i| i.key.clone());
        let same = self.snapshot.as_ref().is_some_and(|s| s.board.id == snapshot.board.id);
        let held = if same { self.highlighted() } else { vec![] };
        if !same {
            self.cursor.clear();
        }
        self.cursor.resize(snapshot.board.columns.len(), 0);
        self.snapshot = Some(snapshot);
        self.shown.take();
        self.highlight(&held);
        match keep {
            Some(key) => self.select(&key),
            None => self.column = self.visible().first().copied().unwrap_or(0),
        }
        self.clamp();
    }

    /// The card highlighted in each column.
    fn highlighted(&self) -> Vec<Option<IssueKey>> {
        (self.columns().zip(&self.cursor))
            .map(|(col, &at)| col.get(at).map(|i| i.key.clone()))
            .collect()
    }

    /// Each column's highlight on its card, where the card still is.
    fn highlight(&mut self, held: &[Option<IssueKey>]) {
        let found: Vec<Option<usize>> = (self.columns().zip(held))
            .map(|(col, key)| key.as_ref().and_then(|k| col.iter().position(|i| &i.key == k)))
            .collect();
        for (cursor, at) in self.cursor.iter_mut().zip(found) {
            *cursor = at.unwrap_or(*cursor);
        }
    }

    /// Whether the issue is on the board, filtered out or not.
    pub fn has(&self, key: &IssueKey) -> bool {
        self.snapshot.as_ref().is_some_and(|s| s.issues.iter().any(|i| &i.key == key))
    }

    pub fn snapshot(&self) -> Option<&BoardSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.shown.take();
    }

    pub fn swimlanes(&self) -> Swimlanes {
        self.swimlanes
    }

    pub fn set_swimlanes(&mut self, swimlanes: Swimlanes) {
        self.swimlanes = swimlanes;
        self.shown.take();
    }

    pub fn set_me(&mut self, me: UserId) {
        self.me = Some(me);
        self.shown.take();
    }

    /// Every column's cards after the filter, as places in the snapshot's
    /// issues.
    fn shown(&self) -> &[Vec<usize>] {
        match &self.snapshot {
            Some(snapshot) => self.shown.get_or_init(|| self.make_shown(snapshot)),
            None => &[],
        }
    }

    fn make_shown(&self, snapshot: &BoardSnapshot) -> Vec<Vec<usize>> {
        let filter = BoardFilter::parse(&self.filter);
        let me = self.me.clone().unwrap_or_else(|| UserId::new(""));
        let lane_key = |&n: &usize| lane(self.swimlanes, &snapshot.issues[n]).map(|(key, _)| key);
        let mut columns = snapshot.columns();
        for col in &mut columns {
            col.retain(|&n| filter.matches(&snapshot.issues[n], &me));
            // Stable: within a lane, the provider's order stands.
            col.sort_by_cached_key(lane_key);
        }
        columns
    }

    /// Column `c`'s cards after the filter; none past the last column.
    fn column_cards(&self, c: usize) -> Cards<'_> {
        let issues = self.snapshot.as_ref().map_or(&[][..], |s| &s.issues);
        Cards { issues, places: self.shown().get(c).map_or(&[], Vec::as_slice) }
    }

    /// Every column's cards after the filter, left to right.
    fn columns(&self) -> impl Iterator<Item = Cards<'_>> {
        (0..self.shown().len()).map(|c| self.column_cards(c))
    }

    /// The columns on screen. Hiding empty ones never hides them all.
    pub fn visible(&self) -> Vec<usize> {
        let shown = self.shown();
        let all: Vec<usize> = (0..shown.len()).collect();
        if !self.hide_empty {
            return all;
        }
        let some: Vec<usize> = all.iter().copied().filter(|&c| !shown[c].is_empty()).collect();
        if some.is_empty() { all } else { some }
    }

    pub fn selected(&self) -> Option<&Issue> {
        self.column_cards(self.column).get(*self.cursor.get(self.column)?)
    }

    pub fn select(&mut self, key: &IssueKey) {
        let found = (self.columns().enumerate())
            .find_map(|(c, col)| col.iter().position(|i| &i.key == key).map(|row| (c, row)));
        if let Some((c, row)) = found {
            self.column = c;
            self.cursor[c] = row;
        }
    }

    /// After anything that changes what is shown: the column must be a
    /// visible one and the cursor inside it. When a filter empties the
    /// current column, the highlight moves to the nearest column that
    /// still has a card, as vim's `/` jumps to a match.
    pub fn clamp(&mut self) {
        let visible = self.visible();
        let lens: Vec<usize> = self.shown().iter().map(Vec::len).collect();
        let with_cards: Vec<usize> = visible.iter().copied().filter(|&c| lens[c] > 0).collect();
        let candidates = if with_cards.is_empty() { &visible } else { &with_cards };
        if !candidates.contains(&self.column) {
            let nearest = candidates.iter().min_by_key(|&&c| c.abs_diff(self.column));
            self.column = nearest.copied().unwrap_or(0);
        }
        for (c, len) in lens.into_iter().enumerate() {
            if let Some(cur) = self.cursor.get_mut(c) {
                *cur = (*cur).min(len.saturating_sub(1));
            }
        }
    }

    /// The range belongs to its column: leaving the column ends it.
    pub fn move_column(&mut self, delta: i64) {
        self.visual = None;
        let visible = self.visible();
        if let Some(pos) = visible.iter().position(|&c| c == self.column) {
            let to = (pos as i64 + delta).clamp(0, visible.len() as i64 - 1) as usize;
            self.column = visible[to];
        }
    }

    /// The first or the last column; the range ends, as it does for
    /// [`BoardView::move_column`].
    pub fn column_edge(&mut self, last: bool) {
        self.visual = None;
        let visible = self.visible();
        let edge = if last { visible.last() } else { visible.first() };
        self.column = edge.copied().unwrap_or(0);
    }

    pub fn move_card(&mut self, delta: i64) {
        let last = self.column_cards(self.column).len().saturating_sub(1) as i64;
        if let Some(cur) = self.cursor.get_mut(self.column) {
            *cur = (*cur as i64 + delta).clamp(0, last) as usize;
        }
    }

    /// `index` from the top; `None` is the last card.
    pub fn card_at(&mut self, index: Option<usize>) {
        let len = self.column_cards(self.column).len();
        if let Some(cur) = self.cursor.get_mut(self.column) {
            *cur = index.unwrap_or(usize::MAX).min(len.saturating_sub(1));
        }
    }

    /// The visual range, first and last row, in the current column.
    pub fn range(&self) -> Option<(usize, usize)> {
        let anchor = self.visual?;
        let cursor = self.cursor_row();
        Some((anchor.min(cursor), anchor.max(cursor)))
    }

    /// What an action acts on: the visual range, or the highlighted card.
    pub fn targets(&self) -> Vec<IssueKey> {
        let col = self.column_cards(self.column);
        match self.range() {
            Some((a, b)) => col.iter().skip(a).take(b + 1 - a).map(|i| i.key.clone()).collect(),
            None => self.selected().map(|i| i.key.clone()).into_iter().collect(),
        }
    }

    /// The targets, as [`BoardView::targets`]; the range ends with them.
    pub fn take_targets(&mut self) -> Vec<IssueKey> {
        let keys = self.targets();
        self.visual = None;
        keys
    }

    /// Visual mode on, from the highlighted card if there is one; or off.
    pub fn toggle_visual(&mut self) {
        self.visual = match self.visual {
            Some(_) => None,
            None => self.selected().map(|_| self.cursor_row()),
        };
    }

    /// The card `delta` places below (or above) the highlighted one in its
    /// column, as far as that goes without leaving its swimlane. `Err`
    /// says why there is none: the edge of the column, or of the lane.
    pub fn neighbour(&self, delta: i64) -> Result<IssueKey, &'static str> {
        let column = self.column_cards(self.column);
        let from = self.cursor_row();
        let here = column.get(from).ok_or("No card here")?;
        let lane_of = |i: &Issue| lane(self.swimlanes, i).map(|(key, _)| key);
        let mut to = from;
        for _ in 0..delta.unsigned_abs() {
            let next = if delta.is_positive() { to + 1 } else { to.wrapping_sub(1) };
            match column.get(next) {
                Some(card) if lane_of(card) == lane_of(here) => to = next,
                beyond if to == from => {
                    return Err(at_the_end(delta.is_positive(), beyond.is_some()));
                }
                _ => break,
            }
        }
        Ok(column[to].key.clone())
    }

    /// The highlighted row; the top before the board arrives.
    pub fn cursor_row(&self) -> usize {
        self.cursor.get(self.column).copied().unwrap_or_default()
    }

    /// A column's cards as drawn: a heading where a new lane starts.
    fn items(&self, cards: Cards, ctx: &DrawCtx, cols: usize) -> Vec<Item> {
        let mut items = vec![];
        let mut current: Option<String> = None;
        for (row, issue) in cards.iter().enumerate() {
            if let Some((_, label)) = lane(self.swimlanes, issue)
                && current.as_ref() != Some(&label)
            {
                items.push(Item::Lane(label.clone()));
                current = Some(label);
            }
            let height = CARD_HEIGHT - u16::from(labels(issue, ctx, cols).spans.is_empty());
            items.push(Item::Card(row, height));
        }
        items
    }

    pub fn half_page(&self) -> i64 {
        (self.page.get() / 2).max(1) as i64
    }

    /// `n` and `N`: the next or previous card in reading order (down each
    /// column, then on to the next), wrapping around.
    pub fn step_match(&mut self, delta: i64) {
        let shown = self.shown();
        let order: Vec<(usize, usize)> = self
            .visible()
            .into_iter()
            .flat_map(|c| (0..shown[c].len()).map(move |r| (c, r)))
            .collect();
        if order.is_empty() {
            return;
        }
        let here = (self.column, self.cursor_row());
        let pos = order.iter().position(|&p| p == here).unwrap_or_default() as i64;
        let (c, r) = order[(pos + delta).rem_euclid(order.len() as i64) as usize];
        self.column = c;
        self.cursor[c] = r;
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, ctx: &DrawCtx) {
        let Some(snapshot) = &self.snapshot else {
            let loading =
                Paragraph::new("Loading the board…").style(Style::new().fg(ctx.theme.muted));
            frame.render_widget(
                loading.centered(),
                Rect { y: area.y + area.height / 2, height: 1, ..area },
            );
            return;
        };
        let visible = self.visible();
        let fit = (area.width / MIN_COLUMN_WIDTH).max(1) as usize;
        let shown = visible.len().min(fit);
        let pos = visible.iter().position(|&c| c == self.column).unwrap_or_default();
        // Scroll sideways like a list: only as far as it takes to show the
        // selection, and never past the last column.
        let lowest = (pos + 1).saturating_sub(shown);
        let first = self.first.get().max(lowest).min(pos).min(visible.len().saturating_sub(shown));
        self.first.set(first);
        let width = area.width / shown.max(1) as u16;
        for (slot, &c) in visible.iter().skip(first).take(shown).enumerate() {
            let x = area.x + slot as u16 * width;
            let w = if slot + 1 == shown { area.right() - x } else { width };
            let rect = Rect { x, y: area.y, width: w, height: area.height };
            let column = &snapshot.board.columns[c];
            let cards = self.column_cards(c);
            self.draw_column(frame, rect, &column.name, column.wip_limit, cards, c, ctx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_column(
        &self,
        frame: &mut Frame,
        area: Rect,
        name: &str,
        wip: Option<u32>,
        cards: Cards,
        c: usize,
        ctx: &DrawCtx,
    ) {
        let theme = ctx.theme;
        let focused = c == self.column;
        // gh-dash's table: a header over a rule; no box, a gap between
        // columns.
        let area = Rect { width: area.width.saturating_sub(1), ..area };
        draw_head(frame, area, name, (cards.len(), wip), focused, theme);
        let inner = Rect { y: area.y + 2, height: area.height.saturating_sub(3), ..area };
        // Counted at the tallest, so a half page never skips past the screen.
        self.page.set((inner.height / CARD_HEIGHT) as usize);
        let last_card = self.draw_items(frame, inner, cards, c, ctx);
        let below = cards.len().saturating_sub(last_card.map_or(0, |r| r + 1));
        if below > 0 && inner.height > 0 {
            let more =
                Line::from(Span::styled(format!(" ↓ {below} more "), Style::new().fg(theme.muted)));
            let bottom = Rect { y: area.bottom() - 1, height: 1, ..inner };
            frame.render_widget(Paragraph::new(more).right_aligned(), bottom);
        }
        if cards.is_empty() {
            let empty = Paragraph::new("No cards").style(Style::new().fg(theme.muted)).centered();
            frame.render_widget(empty, Rect { height: 1, y: inner.y + 1, ..inner });
        }
    }

    /// The lanes and cards that fit, from the one that keeps the cursor
    /// in sight; the row of the last card drawn.
    fn draw_items(
        &self,
        frame: &mut Frame,
        inner: Rect,
        cards: Cards,
        c: usize,
        ctx: &DrawCtx,
    ) -> Option<usize> {
        let focused = c == self.column;
        let cursor = self.cursor.get(c).copied().unwrap_or_default();
        let items = self.items(cards, ctx, (inner.width as usize).saturating_sub(1));
        let start = first_shown(&items, cursor, inner.height);
        let range = self.range().filter(|_| focused);
        let mut y = inner.y;
        let mut last_card = None;
        for item in &items[start..] {
            let height = item.height();
            if y + height > inner.bottom() {
                break;
            }
            let rect = Rect { y, height, ..inner };
            match item {
                Item::Lane(label) => lane_rule(frame, rect, label, ctx.theme),
                &Item::Card(row, _) => {
                    let marked = range.is_some_and(|(a, b)| (a..=b).contains(&row));
                    card(frame, rect, &cards[row], focused && row == cursor, marked, ctx);
                    last_card = Some(row);
                }
            }
            y += height;
        }
        last_card
    }
}

/// One row of a column: a card, or the heading of the swimlane after it.
/// One column's cards after the filter, top to bottom: places in the
/// snapshot's issues, read where they are rather than copied out.
#[derive(Clone, Copy)]
struct Cards<'a> {
    issues: &'a [Issue],
    places: &'a [usize],
}

impl<'a> Cards<'a> {
    fn len(self) -> usize {
        self.places.len()
    }

    fn is_empty(self) -> bool {
        self.places.is_empty()
    }

    fn get(self, row: usize) -> Option<&'a Issue> {
        self.places.get(row).map(|&n| &self.issues[n])
    }

    fn iter(self) -> impl Iterator<Item = &'a Issue> {
        self.places.iter().map(move |&n| &self.issues[n])
    }
}

impl std::ops::Index<usize> for Cards<'_> {
    type Output = Issue;

    fn index(&self, row: usize) -> &Issue {
        &self.issues[self.places[row]]
    }
}

enum Item {
    Lane(String),
    /// Its row, and its height.
    Card(usize, u16),
}

impl Item {
    fn height(&self) -> u16 {
        match self {
            Item::Lane(_) => 1,
            &Item::Card(_, height) => height,
        }
    }
}

/// The first row to draw so that `cursor`'s card is on screen: as far
/// down as needed and no further, the lane heading above it included.
fn first_shown(items: &[Item], cursor: usize, height: u16) -> usize {
    let Some(at) = items.iter().position(|i| matches!(i, Item::Card(r, _) if *r == cursor)) else {
        return 0;
    };
    let mut used = 0;
    let mut start = at + 1;
    while start > 0 && used + items[start - 1].height() <= height {
        start -= 1;
        used += items[start].height();
    }
    start.min(at)
}

/// The lane an issue belongs to, as a sort key and a heading. Issues with
/// no value go last, in a lane of their own.
fn lane(mode: Swimlanes, issue: &Issue) -> Option<((bool, String), String)> {
    let (value, none): (Option<(String, String)>, &str) = match mode {
        Swimlanes::None => return None,
        Swimlanes::Epic => (
            issue.parent.as_ref().map(|p| (p.title.to_lowercase(), format!("◆ {}", p.title))),
            "No epic",
        ),
        Swimlanes::Assignee => (
            issue
                .assignee
                .as_ref()
                .map(|u| (u.display_name.to_lowercase(), u.display_name.clone())),
            "Unassigned",
        ),
        Swimlanes::Priority => (
            issue.priority.as_ref().map(|p| (format!("{:010} {}", p.rank, p.name), p.name.clone())),
            "No priority",
        ),
    };
    Some(match value {
        Some((key, label)) => ((false, key), label),
        None => ((true, String::new()), none.to_string()),
    })
}

/// What drawing needs from the app beyond the view itself.
pub struct DrawCtx<'a> {
    pub theme: &'a Theme,
    pub fields: &'a [CardField],
    pub me: Option<&'a UserId>,
    /// Each card says its status: in a filter's list no column does.
    pub status: bool,
}

fn card(frame: &mut Frame, area: Rect, issue: &Issue, selected: bool, marked: bool, ctx: &DrawCtx) {
    let theme = ctx.theme;
    // The stripe says the priority; the cursor's is thicker, as its border was.
    let stripe = Span::styled(
        if selected { "┃" } else { "▍" },
        Style::new().fg(match &issue.priority {
            _ if selected => theme.border_focus,
            Some(p) if ctx.fields.contains(&CardField::Priority) => theme.priority(p),
            _ => theme.border,
        }),
    );
    let cols = (area.width as usize).saturating_sub(1);
    let title_style = Style::new().fg(theme.fg).add_modifier(Modifier::BOLD);
    let mut title = wrap(&issue.title, cols, 2);
    title.resize(2, String::new());
    let mut lines: Vec<Line> = title
        .into_iter()
        .map(|t| Line::from(vec![stripe.clone(), Span::styled(t, title_style)]))
        .collect();
    let labels = Some(labels(issue, ctx, cols)).filter(|l| !l.spans.is_empty());
    for mut line in
        [Some(epic(issue, ctx, cols)), labels, Some(meta(issue, ctx, cols))].into_iter().flatten()
    {
        line.spans.insert(0, stripe.clone());
        lines.push(line);
    }
    let style =
        if selected || marked { Style::new().bg(theme.selection) } else { Style::default() };
    frame.render_widget(
        Paragraph::new(lines).style(style),
        Rect { height: area.height - 1, ..area },
    );
}

/// The epic on a line of its own, under the title. Empty when there is
/// none, so every card's lines stay where the eye expects them.
fn epic(issue: &Issue, ctx: &DrawCtx, cols: usize) -> Line<'static> {
    match &issue.parent {
        Some(epic) if ctx.fields.contains(&CardField::Epic) => Line::from(Span::styled(
            truncate(&format!("◆ {}", epic.title), cols),
            Style::new().fg(ctx.theme.type_epic),
        )),
        _ => Line::default(),
    }
}

/// The labels on a line of their own, under the epic; those that do not
/// fit are left off rather than cut.
fn labels(issue: &Issue, ctx: &DrawCtx, cols: usize) -> Line<'static> {
    let mut spans = vec![];
    let mut used = 0;
    if ctx.fields.contains(&CardField::Labels) {
        for pill in issue.labels.iter().map(|l| glyph::label_badge(l, ctx.theme)) {
            let w: usize = pill.iter().map(|s| width(&s.content)).sum();
            if used + w <= cols {
                used += w + 1;
                spans.extend(pill);
                spans.push(Span::raw(" "));
            }
        }
    }
    Line::from(spans)
}

/// The type, key and priority on the left, the estimate and the assignee
/// on the right.
fn meta(issue: &Issue, ctx: &DrawCtx, cols: usize) -> Line<'static> {
    let theme = ctx.theme;
    let show = |f: CardField| ctx.fields.contains(&f);
    let mut left = vec![];
    if show(CardField::Type) {
        left.extend([glyph::kind_span(issue, theme), Span::raw(" ")]);
    }
    if show(CardField::Key) {
        left.push(Span::styled(format!("{} ", issue.key), Style::new().fg(theme.muted)));
    }
    if show(CardField::Priority)
        && let Some(p) = &issue.priority
    {
        left.push(glyph::priority_span(p, theme));
    }
    if ctx.status {
        left.push(Span::raw(" "));
        left.extend(glyph::status_badge(issue, theme));
    }
    right_aligned(left, estimate_and_assignee(issue, ctx), cols)
}

/// The right end of a card's key line.
fn estimate_and_assignee(issue: &Issue, ctx: &DrawCtx) -> Vec<Span<'static>> {
    let theme = ctx.theme;
    let show = |f: CardField| ctx.fields.contains(&f);
    let mut right = vec![];
    if show(CardField::Estimate)
        && let Some(e) = &issue.estimate
    {
        right.push(Span::styled(format!("{} ", glyph::estimate(e)), Style::new().fg(theme.muted)));
    }
    if show(CardField::Assignee) {
        let mine = ctx.me.is_some_and(|me| issue.is_assigned_to(me));
        match &issue.assignee {
            Some(a) => right.push(Span::styled(
                a.initials(),
                Style::new()
                    .fg(if mine { theme.accent } else { theme.fg })
                    .add_modifier(Modifier::BOLD),
            )),
            None => right.push(Span::styled("--", Style::new().fg(theme.muted))),
        }
        if mine {
            right.push(Span::styled("★", Style::new().fg(theme.warn)));
        }
    }
    right
}

fn right_aligned(
    mut left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    cols: usize,
) -> Line<'static> {
    let used: usize = left.iter().chain(&right).map(|s| width(&s.content)).sum();
    left.push(Span::raw(" ".repeat(cols.saturating_sub(used))));
    left.extend(right);
    Line::from(left)
}

/// The column's name and its count, over a rule; the count in red past
/// the column's limit.
fn draw_head(
    frame: &mut Frame,
    area: Rect,
    name: &str,
    (count, wip): (usize, Option<u32>),
    focused: bool,
    theme: &Theme,
) {
    let over = wip.is_some_and(|w| count as u32 > w);
    let count_text = match wip {
        Some(w) => format!(" {count}/{w} "),
        None => format!(" {count} "),
    };
    let count_style = Style::new().fg(if over { theme.error } else { theme.muted });
    let head_style = Style::new()
        .fg(if focused { theme.accent } else { theme.muted })
        .add_modifier(Modifier::BOLD);
    let head = Line::from(vec![
        Span::styled(format!(" {} ", name.to_uppercase()), head_style),
        Span::styled(count_text, count_style),
    ]);
    frame.render_widget(Paragraph::new(head), Rect { height: 1, ..area });
    let rule = Style::new().fg(if focused { theme.border_focus } else { theme.border });
    let rule = Span::styled("─".repeat(area.width as usize), rule);
    frame.render_widget(Paragraph::new(rule), Rect { y: area.y + 1, height: 1, ..area });
}

/// A lane's label on a rule across the column.
fn lane_rule(frame: &mut Frame, rect: Rect, label: &str, theme: &Theme) {
    let text = truncate(&format!("── {label} "), rect.width as usize);
    let rule = "─".repeat((rect.width as usize).saturating_sub(width(&text)));
    let line = Line::from(Span::styled(format!("{text}{rule}"), Style::new().fg(theme.muted)));
    frame.render_widget(Paragraph::new(line), rect);
}

/// Why a card moves no further: the end of its column, or of its lane
/// when another lane follows.
fn at_the_end(down: bool, lane: bool) -> &'static str {
    match (down, lane) {
        (true, true) => "Already at the bottom of its lane",
        (false, true) => "Already at the top of its lane",
        (true, false) => "Already at the bottom",
        (false, false) => "Already at the top",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::{find, render, theme};

    #[test]
    fn a_card_that_moves_no_further_says_which_end_it_is_at() {
        assert_eq!(at_the_end(true, true), "Already at the bottom of its lane");
        assert_eq!(at_the_end(false, true), "Already at the top of its lane");
        assert_eq!(at_the_end(true, false), "Already at the bottom");
        assert_eq!(at_the_end(false, false), "Already at the top");
    }
    use kolum_domain::Priority;

    async fn board() -> BoardView {
        let fake = kolum_provider_fake::FakeProvider::new();
        let mut view = BoardView::default();
        view.set_snapshot(kolum_app::load_board(&fake, None).await.unwrap());
        view
    }

    /// Every column's cards after the filter.
    fn cards(view: &BoardView) -> Vec<Vec<&Issue>> {
        view.columns().map(|col| col.iter().collect()).collect()
    }

    /// The lanes of each column, top to bottom.
    fn lanes(view: &BoardView) -> Vec<Vec<String>> {
        let lanes_of = |col: &Vec<&Issue>| {
            let mut labels: Vec<String> =
                col.iter().filter_map(|i| lane(view.swimlanes, i).map(|(_, l)| l)).collect();
            labels.dedup();
            labels
        };
        cards(view).iter().map(lanes_of).collect()
    }

    /// The keys of each column, as shown.
    fn shown(view: &BoardView) -> Vec<Vec<String>> {
        cards(view).iter().map(|c| c.iter().map(|i| i.key.to_string()).collect()).collect()
    }

    /// The cards were read, then each of what they are made of changes:
    /// the change shows at once.
    #[tokio::test]
    async fn a_change_after_a_read_shows_at_once() {
        let mut view = board().await;
        let snapshot = view.snapshot().unwrap().clone();
        let all = shown(&view);
        let first = snapshot.issues[0].key.to_string();
        view.set_filter(first.clone());
        assert_eq!(shown(&view).concat(), std::slice::from_ref(&first), "filter");

        view.set_filter("@me".into());
        assert_eq!(shown(&view).concat(), Vec::<String>::new(), "@me is no one yet");
        let owner = snapshot.issues.iter().find_map(|i| i.assignee.clone()).unwrap().id;
        view.set_me(owner.clone());
        let mut mine = shown(&view).concat();
        mine.sort();
        let mut theirs: Vec<String> = (snapshot.issues.iter())
            .filter(|i| i.is_assigned_to(&owner))
            .map(|i| i.key.to_string())
            .collect();
        theirs.sort();
        assert_eq!(mine, theirs, "me");

        view.set_filter(String::new());
        assert_eq!(shown(&view), all, "no filter");
        view.set_swimlanes(Swimlanes::Priority);
        assert_ne!(shown(&view), all, "swimlanes");

        view.set_swimlanes(Swimlanes::None);
        let mut fewer = snapshot.clone();
        fewer.issues.remove(0);
        view.set_snapshot(fewer);
        assert!(!shown(&view).concat().contains(&first), "snapshot");
    }

    const ALL_FIELDS: [CardField; 7] = [
        CardField::Type,
        CardField::Key,
        CardField::Priority,
        CardField::Labels,
        CardField::Epic,
        CardField::Estimate,
        CardField::Assignee,
    ];

    /// The board drawn on a `width` by `height` screen.
    fn drawn(view: &BoardView, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let theme = theme();
        let ctx = DrawCtx { theme: &theme, fields: &ALL_FIELDS, me: None, status: false };
        render(width, height, |f| view.draw(f, f.area(), &ctx))
    }

    /// The board with only the issues `keep` keeps.
    fn only(view: &mut BoardView, keep: impl Fn(&Issue) -> bool) {
        let mut snapshot = view.snapshot().unwrap().clone();
        snapshot.issues.retain(|i| keep(i));
        view.set_snapshot(snapshot);
    }

    #[tokio::test]
    async fn the_highlight_and_a_marked_range_have_the_selection_background_and_a_gap_under() {
        let mut view = board().await;
        let first = shown(&view)[0][0].clone();
        let second = shown(&view)[0][1].clone();
        view.toggle_visual();
        view.move_card(1);
        let screen = drawn(&view, 150, 40);
        let selection = theme().selection;
        let (x, y) = find(&screen, &first).unwrap();
        assert_eq!(screen[(x, y)].bg, selection, "marked, not under the cursor");
        let (x2, y2) = find(&screen, &second).unwrap();
        assert_eq!(screen[(x2, y2)].bg, selection, "under the cursor");
        assert_ne!(screen[(x2, y2 + 1)].bg, selection, "the row under a card is a gap");
        view.visual = None;
        let screen = drawn(&view, 150, 40);
        assert_ne!(screen[(x, y)].bg, selection, "out of the range again");
    }

    #[tokio::test]
    async fn the_focused_columns_heading_is_in_the_accent() {
        let mut view = board().await;
        view.move_column(1);
        let names: Vec<String> = (view.snapshot().unwrap().board.columns.iter())
            .map(|c| c.name.to_uppercase())
            .collect();
        let screen = drawn(&view, 150, 40);
        let fg = |name: &str| screen[find(&screen, name).unwrap()].fg;
        assert_eq!(fg(&names[1]), theme().accent);
        assert_eq!(fg(&names[0]), theme().muted);
    }

    /// A count at the limit is fine; past it, red.
    #[tokio::test]
    async fn a_column_over_its_limit_shows_its_count_in_red() {
        let mut view = board().await;
        let count = shown(&view)[0].len() as u32;
        let count_fg = |view: &mut BoardView, limit: u32| {
            let mut snapshot = view.snapshot().unwrap().clone();
            snapshot.board.columns[0].wip_limit = Some(limit);
            view.set_snapshot(snapshot);
            let screen = drawn(view, 150, 40);
            screen[find(&screen, &format!(" {count}/{limit} ")).unwrap()].fg
        };
        assert_eq!(count_fg(&mut view, count), theme().muted);
        assert_eq!(count_fg(&mut view, count - 1), theme().error);
    }

    #[tokio::test]
    async fn what_does_not_fit_is_counted_under_the_column() {
        let mut view = board().await;
        let first_two: Vec<String> = shown(&view)[0][..2].to_vec();
        only(&mut view, |i| first_two.contains(&i.key.to_string()));
        let screen = drawn(&view, 150, 9);
        assert!(find(&screen, "↓ 1 more").is_some(), "one card fits, one does not");
        let screen = drawn(&view, 150, 4);
        assert!(find(&screen, "↓ 2 more").is_some(), "one row: none fits");
    }

    #[tokio::test]
    async fn an_empty_column_says_so_under_its_rule() {
        let mut view = board().await;
        only(&mut view, |_| false);
        let screen = drawn(&view, 150, 40);
        assert_eq!(find(&screen, "No cards").map(|(_, y)| y), Some(3));
    }

    #[tokio::test]
    async fn a_screen_narrower_than_a_column_still_shows_one_and_no_column_draws_nothing() {
        let view = board().await;
        let name = view.snapshot().unwrap().board.columns[0].name.to_uppercase();
        assert!(find(&drawn(&view, 20, 20), &name[..3]).is_some());
        let mut empty = view.snapshot().unwrap().clone();
        empty.board.columns.clear();
        empty.issues.clear();
        let mut bare = BoardView::default();
        bare.set_snapshot(empty);
        drawn(&bare, 80, 20);
    }

    /// A card's height counts its labels only when they fit beside the
    /// stripe, as the card draws them: the next card starts right under.
    #[tokio::test]
    async fn the_next_card_starts_where_the_last_one_ended() {
        let mut view = board().await;
        let keys: Vec<String> = shown(&view)[0][..2].to_vec();
        let mut snapshot = view.snapshot().unwrap().clone();
        snapshot.issues.retain(|i| keys.contains(&i.key.to_string()));
        let width: u16 = 40;
        // Its badge as wide as the column: one cell too many for a card.
        let label = "x".repeat(width as usize - 3);
        for issue in &mut snapshot.issues {
            issue.labels = if issue.key.as_str() == keys[0] { vec![label.clone()] } else { vec![] };
        }
        view.set_snapshot(snapshot);
        let screen = drawn(&view, width, 30);
        let (_, top) = find(&screen, &keys[0]).unwrap();
        let (_, next) = find(&screen, &keys[1]).unwrap();
        assert_eq!(next - top, CARD_HEIGHT - 1, "no label line, no blank line");
    }

    #[test]
    fn the_first_row_drawn_keeps_the_cursors_card_and_as_many_above_as_fit() {
        let items = [Item::Lane("a".into()), Item::Card(0, 6), Item::Card(1, 6), Item::Card(2, 5)];
        assert_eq!(first_shown(&items, 2, 11), 2, "two cards fill it exactly");
        assert_eq!(first_shown(&items, 2, 10), 3, "one short: the cursor's card alone");
        assert_eq!(first_shown(&items, 0, 40), 0, "all fit: the lane heading too");
        assert_eq!(first_shown(&items, 9, 40), 0, "no such card");
    }

    #[tokio::test]
    async fn labels_that_do_not_fit_are_left_off() {
        let theme = theme();
        let ctx = DrawCtx { theme: &theme, fields: &ALL_FIELDS, me: None, status: false };
        let mut issue = board().await.snapshot().unwrap().issues[0].clone();
        issue.labels = vec!["ab".into(), "cde".into()];
        let badge = |l: &str| -> usize {
            glyph::label_badge(l, &theme).iter().map(|s| width(&s.content)).sum()
        };
        let (a, b) = (badge("ab"), badge("cde"));
        let shown = |cols| labels(&issue, &ctx, cols).spans.len() / 4;
        assert_eq!(shown(a - 1), 0);
        assert_eq!(shown(a), 1, "exactly its width");
        assert_eq!(shown(a + b), 1, "a space between them");
        assert_eq!(shown(a + 1 + b), 2);
    }

    #[tokio::test]
    async fn a_filter_that_shortens_a_column_keeps_the_highlight_on_its_last_card() {
        let mut view = board().await;
        view.card_at(None);
        let column = shown(&view)[0].clone();
        let keep = column[0].clone();
        view.set_filter(keep.clone());
        view.clamp();
        assert_eq!(view.selected().map(|i| i.key.to_string()), Some(keep));
    }

    #[tokio::test]
    async fn moving_past_the_last_card_stays_on_it_and_half_a_page_is_one_card_at_least() {
        let mut view = board().await;
        assert_eq!(BoardView::default().half_page(), 1, "before any draw");
        let last = shown(&view)[0].last().unwrap().clone();
        view.move_card(99);
        assert_eq!(view.selected().map(|i| i.key.to_string()), Some(last.clone()));
        view.move_card(1);
        assert_eq!(view.selected().map(|i| i.key.to_string()), Some(last));
        drawn(&view, 150, 7);
        assert_eq!(view.half_page(), 1, "a page of no whole card");
    }

    #[tokio::test]
    async fn the_board_knows_its_issues() {
        let view = board().await;
        let first = view.snapshot().unwrap().issues[0].key.clone();
        assert!(view.has(&first));
        assert!(!view.has(&IssueKey::parse("NOPE-1")));
    }

    /// A refresh keeps each column's row when its card left; another
    /// board starts every column at its top.
    #[tokio::test]
    async fn a_refresh_keeps_each_columns_row_and_another_board_starts_at_the_top() {
        let mut view = board().await;
        view.card_at(Some(1));
        let gone = shown(&view)[0][1].clone();
        view.move_column(1);
        let mut snapshot = view.snapshot().unwrap().clone();
        snapshot.issues.retain(|i| i.key.as_str() != gone);
        view.set_snapshot(snapshot.clone());
        assert_eq!(view.cursor[0], 1, "the same row, on the card that took its place");
        snapshot.board.id = kolum_domain::BoardId::new("other");
        view.set_snapshot(snapshot);
        assert_eq!(view.cursor[0], 0);
    }

    /// A board with no column shown puts the highlight on the first slot;
    /// so do `0` and `$` there.
    #[tokio::test]
    async fn a_board_with_no_column_holds_the_highlight_at_the_first() {
        let mut view = board().await;
        view.move_column(2);
        let mut bare = view.snapshot().unwrap().clone();
        bare.board.columns.clear();
        bare.issues.clear();
        view.set_snapshot(bare);
        assert_eq!(view.column, 0);
        view.column = 3;
        view.column_edge(true);
        assert_eq!(view.column, 0);
    }

    /// A refresh that leaves no card under the highlight keeps a visual
    /// range as it was: only leaving the column or acting ends it.
    #[tokio::test]
    async fn a_refresh_keeps_a_visual_range() {
        let mut view = board().await;
        view.toggle_visual();
        let mut empty = view.snapshot().unwrap().clone();
        empty.issues.clear();
        view.set_snapshot(empty);
        assert_eq!(view.visual, Some(0));
    }

    #[tokio::test]
    async fn n_goes_down_the_column_first() {
        let mut view = board().await;
        let column = shown(&view)[0].clone();
        view.step_match(1);
        assert_eq!(view.selected().map(|i| i.key.to_string()), Some(column[1].clone()));
    }

    /// Lanes by priority go by its rank, the most urgent first, whatever
    /// its name; the cards with none last.
    #[tokio::test]
    async fn priority_lanes_go_by_rank_not_by_name() {
        let mut view = board().await;
        let mut snapshot = view.snapshot().unwrap().clone();
        let named = |rank, name: &str| Some(Priority { rank, name: name.into() });
        for (n, issue) in snapshot.issues.iter_mut().enumerate() {
            issue.priority = [named(1, "Alpha"), named(0, "Zulu"), None][n % 3].clone();
        }
        view.set_snapshot(snapshot);
        view.set_swimlanes(Swimlanes::Priority);
        let order = ["Zulu", "Alpha", "No priority"];
        for column in lanes(&view) {
            let at: Vec<usize> =
                column.iter().map(|l| order.iter().position(|o| o == l).unwrap()).collect();
            assert!(at.is_sorted(), "{column:?}");
        }
        assert!(lanes(&view).iter().any(|c| c.len() == 3), "all three somewhere");
    }
}
