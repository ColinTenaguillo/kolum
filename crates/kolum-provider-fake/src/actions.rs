//! What the demo lets one do to an issue as a whole. What is open differs
//! from card to card, so the menu has something to show.

use crate::{FakeProvider, State, user};
use async_trait::async_trait;
use kolum_domain::*;
use std::collections::{BTreeSet, HashSet};
use time::OffsetDateTime;

/// What is in force on an issue that the issue itself does not say: voted
/// for, closed, locked, pinned, archived.
pub(crate) type Marks = BTreeSet<ActionKind>;

/// How many issues are being asked for their actions, and the most there were.
#[derive(Default)]
pub(crate) struct Reading {
    now: usize,
    most: usize,
}

impl State {
    /// The issues a board or a search lists: archived, one is only found by
    /// its key. As on Jira, such a copy does not say who watches.
    pub(crate) fn listed(&self) -> impl Iterator<Item = Issue> + '_ {
        let archived =
            |key| self.marks.get(key).is_some_and(|m: &Marks| m.contains(&ActionKind::Archive));
        let listed = self.issues.iter().filter(move |i| !archived(&i.key));
        listed.map(|i| Issue { watched: None, ..i.clone() })
    }

    fn open_on(&self, key: &IssueKey) -> Result<Vec<IssueAction>> {
        use IssueAction::*;
        let issue = self.issues.iter().find(|i| &i.key == key);
        let issue = issue.ok_or_else(|| DomainError::NotFound(key.to_string()))?;
        let in_force = |kind| self.marks.get(key).is_some_and(|m| m.contains(&kind));
        if in_force(ActionKind::Archive) {
            return Ok(vec![Unarchive]);
        }
        let either = |kind, undo, action| if in_force(kind) { undo } else { action };
        let subtasks: Vec<IssueKey> = issue.subtasks.iter().map(|s| s.key.clone()).collect();
        let mut open = vec![if issue.watched == Some(true) { Unwatch } else { Watch }];
        if issue.reporter.as_ref().is_none_or(|r| r.id != user(0).id) {
            open.push(either(ActionKind::Vote, Unvote, Vote));
        }
        open.extend(match in_force(ActionKind::Close) {
            true => vec![Reopen],
            false => [CloseReason::Completed, CloseReason::NotPlanned].map(Some).map(Close).into(),
        });
        if issue.kind.kind == IssueKind::Bug {
            open.push(either(ActionKind::Lock, Unlock, Lock));
            open.push(either(ActionKind::Pin, Unpin, Pin));
        }
        open.push(Archive { subtasks: subtasks.clone() });
        if issue.status.id.as_str() != "done" {
            open.push(Delete { subtasks });
        }
        Ok(open)
    }

    /// The issue, and the sub-tasks that go where it goes.
    fn family(&self, key: &IssueKey) -> HashSet<IssueKey> {
        let issue = self.issues.iter().filter(|i| &i.key == key);
        let subtasks = issue.flat_map(|i| i.subtasks.iter().map(|s| s.key.clone()));
        subtasks.chain([key.clone()]).collect()
    }

    fn put_in_force(&mut self, keys: HashSet<IssueKey>, kind: ActionKind, on: bool) {
        for key in keys {
            let marks = self.marks.entry(key).or_default();
            if on {
                marks.insert(kind)
            } else {
                marks.remove(&kind)
            };
        }
    }

    fn delete(&mut self, gone: &HashSet<IssueKey>) {
        self.issues.retain(|i| !gone.contains(&i.key));
        for issue in &mut self.issues {
            issue.links.retain(|l| !gone.contains(&l.issue.key));
            issue.subtasks.retain(|s| !gone.contains(&s.key));
            issue.parent.take_if(|p| gone.contains(&p.key));
        }
        self.comments.retain(|key, _| !gone.contains(key));
        self.activity.retain(|key, _| !gone.contains(key));
    }
}

impl FakeProvider {
    /// Makes `child` a sub-task of `parent`: the demo's data has none.
    pub fn add_subtask(&self, parent: &IssueKey, child: &IssueKey) {
        let mut state = self.state();
        let named = |key| state.issues.iter().find(|i| &i.key == key).map(Issue::as_ref);
        let (above, below) = (named(parent), named(child));
        for issue in &mut state.issues {
            if &issue.key == parent {
                issue.subtasks.extend(below.clone());
            } else if &issue.key == child {
                issue.parent = above.clone();
            }
        }
    }

    /// The most issues that were being asked for their actions at once.
    pub fn most_actions_read_at_once(&self) -> usize {
        self.reading.lock().unwrap_or_else(|e| e.into_inner()).most
    }

    fn reading(&self, change: impl FnOnce(&mut Reading)) {
        change(&mut self.reading.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

#[async_trait]
impl IssueActions for FakeProvider {
    async fn actions(&self, key: &IssueKey) -> Result<Vec<IssueAction>> {
        self.reading(|r| {
            r.now += 1;
            r.most = r.most.max(r.now);
        });
        // As a request does: the others asked meanwhile get their turn.
        tokio::task::yield_now().await;
        self.reading(|r| r.now -= 1);
        self.state().open_on(key)
    }

    /// Only what is open: a tracker refuses the rest as well. Nothing but
    /// coming back from the archive stamps the issue as updated, so a sync
    /// reports nothing else, as on Jira.
    async fn act(&self, key: &IssueKey, action: &IssueAction) -> Result<()> {
        use IssueAction::*;
        let mut state = self.state();
        if !state.open_on(key)?.contains(action) {
            return Err(DomainError::Conflict(format!("{action:?} is not open on {key}")));
        }
        let undo = matches!(action, Unwatch | Unvote | Reopen | Unlock | Unpin | Unarchive);
        match action.kind() {
            ActionKind::Watch => {
                for issue in state.issues.iter_mut().filter(|i| &i.key == key) {
                    issue.watched = Some(!undo);
                }
            }
            ActionKind::Delete => {
                let gone = state.family(key);
                state.delete(&gone);
            }
            ActionKind::Archive => {
                let family = state.family(key);
                if undo {
                    for issue in state.issues.iter_mut().filter(|i| family.contains(&i.key)) {
                        issue.updated = OffsetDateTime::now_utc();
                    }
                }
                state.put_in_force(family, ActionKind::Archive, !undo);
            }
            kind => state.put_in_force([key.clone()].into(), kind, !undo),
        }
        Ok(())
    }
}
