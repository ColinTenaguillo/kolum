//! What can be done to one issue or a range of them as a whole: the
//! choices to offer, the ones to confirm first, and the writes they are.

use crate::write::{Change, Outgoing, Write};
use kolum_domain::{ActionKind, IssueAction, IssueKey, IssueUpdate};

/// One thing that can be done, and the issues it is open on.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// Each issue with its own action: the sub-tasks that go differ.
    pub on: Vec<(IssueKey, IssueAction)>,
    /// How many issues were asked, those that go with their parent left out.
    pub of: usize,
}

impl Choice {
    /// The first issue's; the others' differ by their sub-tasks alone.
    pub fn action(&self) -> &IssueAction {
        &self.on[0].1
    }

    /// All that go along.
    pub fn subtasks(&self) -> Vec<IssueKey> {
        going_along(&self.on)
    }
}

fn going_along(on: &[(IssueKey, IssueAction)]) -> Vec<IssueKey> {
    on.iter().flat_map(|(_, action)| action.subtasks()).cloned().collect()
}

/// What a key or the menu leads to, once each issue said what is open on it.
#[derive(Debug, Clone, PartialEq)]
pub enum ActionOffer {
    /// It is open on none of them.
    Nothing,
    /// The one way to do what was asked: done without asking.
    Take(Choice),
    /// Nothing brings back what it does: the user says yes first.
    Confirm(Choice),
    /// The user picks.
    Choose(Vec<Choice>),
}

/// Two issues' actions that make one choice, whatever goes along.
fn same(a: &IssueAction, b: &IssueAction) -> bool {
    match (a, b) {
        (IssueAction::Close(a), IssueAction::Close(b)) => a == b,
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// The actions open on the issues `read`: those of one `kind`, for its key,
/// a lone one taken at once; or all of them, for the menu, which always asks.
pub fn offer_actions(
    read: &[(IssueKey, Vec<IssueAction>)],
    kind: Option<ActionKind>,
) -> ActionOffer {
    let mut alike: Vec<Vec<(IssueKey, IssueAction)>> = vec![];
    for (key, open) in read {
        for action in open.iter().filter(|a| kind.is_none_or(|kind| a.kind() == kind)) {
            let one = (key.clone(), action.clone());
            match alike.iter_mut().find(|on| same(&on[0].1, action)) {
                Some(on) => on.push(one),
                None => alike.push(vec![one]),
            }
        }
    }
    alike.sort_by_key(|on| on[0].1.kind());
    let choice = |mut on: Vec<(IssueKey, IssueAction)>| {
        let along = going_along(&on);
        on.retain(|(key, _)| !along.contains(key));
        Choice { on, of: read.iter().filter(|(key, _)| !along.contains(key)).count() }
    };
    let mut choices: Vec<Choice> = alike.into_iter().map(choice).collect();
    match (kind, choices.len()) {
        (_, 0) => ActionOffer::Nothing,
        (Some(_), 1) => chosen(choices.remove(0)),
        _ => ActionOffer::Choose(choices),
    }
}

/// One choice picked: done, or confirmed first when it cannot be undone.
pub fn chosen(choice: Choice) -> ActionOffer {
    match choice.action().is_irreversible() {
        true => ActionOffer::Confirm(choice),
        false => ActionOffer::Take(choice),
    }
}

/// The choice on each of its issues.
pub fn action_writes(choice: &Choice) -> Vec<Outgoing> {
    let write = |(key, action): &(IssueKey, IssueAction)| {
        let change = match action {
            IssueAction::Watch => Change::Watched(true),
            IssueAction::Unwatch => Change::Watched(false),
            IssueAction::Archive { subtasks } => Change::Archived { subtasks: subtasks.clone() },
            IssueAction::Delete { subtasks } => Change::Deleted { subtasks: subtasks.clone() },
            // Nothing the card says.
            _ => Change::Update(IssueUpdate::default()),
        };
        (key.clone(), change, Write::Act(action.clone()))
    };
    choice.on.iter().map(write).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kolum_domain::CloseReason;

    fn k(key: &str) -> IssueKey {
        IssueKey::parse(key)
    }

    fn delete(subtasks: &[&str]) -> IssueAction {
        IssueAction::Delete { subtasks: subtasks.iter().map(|s| k(s)).collect() }
    }

    fn archive(subtasks: &[&str]) -> IssueAction {
        IssueAction::Archive { subtasks: subtasks.iter().map(|s| k(s)).collect() }
    }

    #[test]
    fn a_named_action_is_taken_when_it_is_the_only_one_and_the_menu_always_asks() {
        let read = [(k("P-1"), vec![IssueAction::Watch, IssueAction::Pin])];
        let watch = Choice { on: vec![(k("P-1"), IssueAction::Watch)], of: 1 };
        assert_eq!(offer_actions(&read, Some(ActionKind::Watch)), ActionOffer::Take(watch));
        assert_eq!(offer_actions(&read, Some(ActionKind::Vote)), ActionOffer::Nothing);
        let one = [(k("P-1"), vec![IssueAction::Unarchive])];
        assert!(matches!(offer_actions(&one, None), ActionOffer::Choose(c) if c.len() == 1));
        assert_eq!(offer_actions(&[(k("P-1"), vec![])], None), ActionOffer::Nothing);
    }

    #[test]
    fn a_deletion_is_confirmed_by_its_key_and_from_the_menu() {
        let read = [(k("P-1"), vec![IssueAction::Watch, delete(&[])])];
        let ActionOffer::Confirm(asked) = offer_actions(&read, Some(ActionKind::Delete)) else {
            panic!()
        };
        let ActionOffer::Choose(menu) = offer_actions(&read, None) else { panic!() };
        assert_eq!(chosen(menu[1].clone()), ActionOffer::Confirm(asked));
        assert!(matches!(chosen(menu[0].clone()), ActionOffer::Take(_)));
    }

    #[test]
    fn a_range_counts_the_issues_each_choice_is_open_on() {
        let closing = |r| IssueAction::Close(Some(r));
        let (completed, not_planned) =
            (closing(CloseReason::Completed), closing(CloseReason::NotPlanned));
        let read = [
            (k("P-1"), vec![IssueAction::Watch, completed.clone(), not_planned.clone()]),
            (k("P-2"), vec![IssueAction::Unwatch]),
            (k("P-3"), vec![IssueAction::Watch]),
        ];
        let ActionOffer::Choose(menu) = offer_actions(&read, None) else { panic!() };
        let counts: Vec<_> = menu.iter().map(|c| (c.action().clone(), c.on.len(), c.of)).collect();
        let wanted = [
            (IssueAction::Watch, 2, 3),
            (IssueAction::Unwatch, 1, 3),
            (completed, 1, 3),
            (not_planned, 1, 3),
        ];
        assert_eq!(counts, wanted, "by kind, the two reasons apart");
        let ActionOffer::Choose(both) = offer_actions(&read, Some(ActionKind::Watch)) else {
            panic!()
        };
        assert_eq!(both, menu[..2], "its key asks which when both are open");
    }

    #[test]
    fn a_subtask_selected_with_its_parent_goes_with_it_once() {
        let read = [
            (k("P-2"), vec![IssueAction::Watch, delete(&[])]),
            (k("P-1"), vec![IssueAction::Watch, delete(&["P-2", "P-3"])]),
        ];
        let ActionOffer::Confirm(c) = offer_actions(&read, Some(ActionKind::Delete)) else {
            panic!()
        };
        assert_eq!((c.on.len(), c.of, c.subtasks()), (1, 1, vec![k("P-2"), k("P-3")]));
        let writes = action_writes(&c);
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].2, Write::Act(delete(&["P-2", "P-3"])));
        let ActionOffer::Take(watch) = offer_actions(&read, Some(ActionKind::Watch)) else {
            panic!()
        };
        assert_eq!((watch.on.len(), watch.of), (2, 2), "each is watched on its own");
    }

    /// One of the sub-tasks may not be open to it by itself: it still goes.
    #[test]
    fn an_archived_parent_takes_its_subtasks_too() {
        let read = [
            (k("P-1"), vec![archive(&["P-2", "P-3"])]),
            (k("P-2"), vec![archive(&[])]),
            (k("P-3"), vec![]),
            (k("P-4"), vec![]),
        ];
        let ActionOffer::Take(c) = offer_actions(&read, Some(ActionKind::Archive)) else {
            panic!()
        };
        assert_eq!(c.on, [(k("P-1"), archive(&["P-2", "P-3"]))]);
        assert_eq!(c.of, 2, "P-1, and P-4 that cannot be");
    }

    /// What shows at once: who watches, and a card that goes. The card says
    /// nothing of the others.
    #[test]
    fn each_action_is_the_change_it_shows() {
        let change = |action: IssueAction| {
            let mut writes = action_writes(&Choice { on: vec![(k("P-1"), action.clone())], of: 1 });
            let (key, change, write) = writes.remove(0);
            assert_eq!((key, write), (k("P-1"), Write::Act(action)));
            change
        };
        assert_eq!(change(IssueAction::Watch), Change::Watched(true));
        assert_eq!(change(IssueAction::Unwatch), Change::Watched(false));
        let subtasks = vec![k("P-2")];
        assert_eq!(change(archive(&["P-2"])), Change::Archived { subtasks: subtasks.clone() });
        assert_eq!(change(delete(&["P-2"])), Change::Deleted { subtasks });
        assert_eq!(change(IssueAction::Pin), Change::Update(IssueUpdate::default()));
    }
}
