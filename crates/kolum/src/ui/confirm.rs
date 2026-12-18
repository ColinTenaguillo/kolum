//! The box a deletion opens: what goes, and the key that says yes.

use super::glyph;
use super::text::{plural, truncate, wrap};
use crate::theme::Theme;
use kolum_app::Choice;
use kolum_domain::IssueKey;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Clear, Paragraph};
use std::time::{Duration, Instant};

/// What was typed before the box was seen is no answer to it.
const DEAF: Duration = Duration::from_millis(500);
/// How many keys are named; the others are counted.
const NAMED: usize = 5;
const COLS: u16 = 60;

pub(super) struct Confirming {
    pub choice: Choice,
    /// The title of the issue, when it is alone.
    title: Option<String>,
    opened: Instant,
}

/// The first keys, and how many more.
fn named(keys: &[&IssueKey]) -> String {
    let first: Vec<&str> = keys.iter().take(NAMED).map(|k| k.as_str()).collect();
    let more = keys.len().saturating_sub(NAMED);
    let more = if more > 0 { format!(" and {more} more") } else { String::new() };
    format!("{}{more}", first.join(", "))
}

impl Confirming {
    pub fn new(choice: Choice, title: Option<String>, now: Instant) -> Self {
        Confirming { choice, title, opened: now }
    }

    pub fn listens(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.opened) >= DEAF
    }

    /// The question, and the lines under it, none wider than `cols`; `yes`
    /// and `no` are the keys that answer, empty for one that has none.
    pub fn text(&self, cols: usize, yes: &str, no: &str) -> (String, Vec<String>) {
        let subtasks = self.choice.subtasks();
        let mut lines: Vec<String> = self.title.iter().map(|t| truncate(t, cols)).collect();
        let question = match &self.choice.on[..] {
            [(key, _)] => {
                match subtasks.len() {
                    0 => {}
                    1 => lines.push("Its sub-task goes with it:".into()),
                    n => lines.push(format!("Its {n} sub-tasks go with it:")),
                }
                let keys: Vec<&IssueKey> = subtasks.iter().collect();
                lines.extend(wrap(&named(&keys), cols, usize::MAX));
                format!("Delete {key}?")
            }
            on => {
                let keys: Vec<&IssueKey> = on
                    .iter()
                    .flat_map(|(key, action)| std::iter::once(key).chain(action.subtasks()))
                    .collect();
                lines.extend(wrap(&named(&keys), cols, usize::MAX));
                let along = match subtasks.len() {
                    0 => String::new(),
                    n => format!(" and {}", plural(n, "sub-task")),
                };
                format!("Delete {}{along}?", plural(on.len(), "issue"))
            }
        };
        lines.push("This cannot be undone.".into());
        let answers = [(yes, "delete"), (no, "keep")];
        let answers = answers.iter().filter(|(key, _)| !key.is_empty());
        let answers: Vec<String> = answers.map(|(key, what)| format!("{key} {what}")).collect();
        lines.push(answers.join(" · "));
        (question, lines)
    }

    /// In the middle of `area`, as high as what it says.
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme, yes: &str, no: &str) {
        let width = area.width.min(COLS);
        // The border and a space on each side.
        let (question, lines) = self.text(usize::from(width.saturating_sub(4)), yes, no);
        let height = (lines.len() as u16 + 2).min(area.height);
        let rect = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        let lines: Vec<Line> = lines.into_iter().map(|l| Line::from(format!(" {l}"))).collect();
        frame.render_widget(Clear, rect);
        let block = glyph::panel(&question, true, theme);
        frame.render_widget(Paragraph::new(lines).block(block), rect);
    }
}

#[cfg(test)]
mod tests {
    use super::super::text::width;
    use super::*;
    use kolum_domain::IssueAction;

    const TITLE: &str = "Login fails after the session expires";

    fn asking(issues: &[(&str, &[&str])], title: Option<&str>) -> Confirming {
        let keys = |keys: &[&str]| keys.iter().map(|k| IssueKey::parse(*k)).collect();
        let delete = |(key, subtasks): &(&str, &[&str])| {
            (IssueKey::parse(*key), IssueAction::Delete { subtasks: keys(subtasks) })
        };
        let choice = Choice { on: issues.iter().map(delete).collect(), of: issues.len() };
        Confirming::new(choice, title.map(String::from), Instant::now())
    }

    fn one(key: &str, subtasks: &[&str]) -> Confirming {
        asking(&[(key, subtasks)], Some(TITLE))
    }

    #[test]
    fn it_names_the_issue_and_the_subtasks_that_go() {
        let asked = one("ACME-12", &["ACME-13", "ACME-14", "ACME-15"]);
        let (question, lines) = asked.text(60, "y", "n");
        assert_eq!(question, "Delete ACME-12?");
        let wanted = [
            TITLE,
            "Its 3 sub-tasks go with it:",
            "ACME-13, ACME-14, ACME-15",
            "This cannot be undone.",
            "y delete · n keep",
        ];
        assert_eq!(lines, wanted);
        // Told as they are once rebound, or with no key left.
        assert_eq!(asked.text(60, "D", "").1.last().unwrap(), "D delete");
    }

    #[test]
    fn one_subtask_is_told_in_the_singular() {
        let (_, lines) = one("ACME-12", &["ACME-13"]).text(60, "y", "n");
        assert_eq!(lines[1..3], ["Its sub-task goes with it:", "ACME-13"]);
        let (_, lines) = one("ACME-12", &[]).text(60, "y", "n");
        assert_eq!(lines, [TITLE, "This cannot be undone.", "y delete · n keep"]);
    }

    #[test]
    fn a_range_counts_everything_that_goes() {
        let issues: [(&str, &[&str]); 7] = [
            ("P-1", &["P-11", "P-12"]),
            ("P-2", &["P-21"]),
            ("P-3", &["P-31"]),
            ("P-4", &[]),
            ("P-5", &[]),
            ("P-6", &[]),
            ("P-7", &[]),
        ];
        let (question, lines) = asking(&issues, None).text(60, "y", "n");
        assert_eq!(question, "Delete 7 issues and 4 sub-tasks?");
        assert_eq!(lines[0], "P-1, P-11, P-12, P-2, P-21 and 6 more");
        assert_eq!(lines[1..], ["This cannot be undone.", "y delete · n keep"]);
        let (question, lines) = asking(&issues[3..], None).text(60, "y", "n");
        assert_eq!(
            (question.as_str(), lines[0].as_str()),
            ("Delete 4 issues?", "P-4, P-5, P-6, P-7")
        );
        assert_eq!(
            asking(&issues[1..4], None).text(60, "y", "n").0,
            "Delete 3 issues and 2 sub-tasks?"
        );
        assert_eq!(
            asking(&issues[2..4], None).text(60, "y", "n").0,
            "Delete 2 issues and 1 sub-task?"
        );
    }

    #[test]
    fn long_keys_wrap_and_are_never_cut() {
        let keys: Vec<String> = (12..17).map(|n| format!("python-language-server#{n}")).collect();
        let issues: Vec<(&str, &[&str])> = keys.iter().map(|k| (k.as_str(), &[][..])).collect();
        let (_, lines) = asking(&issues, None).text(40, "y", "n");
        assert!(lines.iter().all(|l| width(l) <= 40), "{lines:?}");
        for key in &keys {
            assert!(lines.iter().any(|l| l.contains(key.as_str())), "{key} in {lines:?}");
        }
    }

    #[test]
    fn it_listens_after_half_a_second() {
        let asked = one("P-1", &[]);
        let ms = Duration::from_millis;
        assert!(!asked.listens(asked.opened) && !asked.listens(asked.opened + ms(499)));
        assert!(asked.listens(asked.opened + ms(500)));
    }
}
