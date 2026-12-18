//! What can be done to an issue as a whole, beyond editing it: the actions
//! a provider may offer on it, each with its undo where there is one.

use crate::ids::IssueKey;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueAction {
    Watch,
    Unwatch,
    Vote,
    Unvote,
    /// With its reason where the tracker keeps one.
    Close(Option<CloseReason>),
    Reopen,
    Lock,
    Unlock,
    Pin,
    Unpin,
    /// With the sub-tasks that go with it, as for `Delete`.
    Archive {
        subtasks: Vec<IssueKey>,
    },
    Unarchive,
    /// The sub-tasks named are the ones the user is shown: what a provider
    /// would delete along without naming it must not be offered.
    Delete {
        subtasks: Vec<IssueKey>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Completed,
    NotPlanned,
}

/// An action and its undo: what one key stands for. Declared in the order
/// of the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActionKind {
    Watch,
    Vote,
    Close,
    Lock,
    Pin,
    Archive,
    Delete,
}

impl IssueAction {
    pub fn kind(&self) -> ActionKind {
        use IssueAction::*;
        match self {
            Watch | Unwatch => ActionKind::Watch,
            Vote | Unvote => ActionKind::Vote,
            Close(_) | Reopen => ActionKind::Close,
            Lock | Unlock => ActionKind::Lock,
            Pin | Unpin => ActionKind::Pin,
            Archive { .. } | Unarchive => ActionKind::Archive,
            Delete { .. } => ActionKind::Delete,
        }
    }

    /// Nothing brings back what it does: asked for twice.
    pub fn is_irreversible(&self) -> bool {
        matches!(self, IssueAction::Delete { .. })
    }

    /// The sub-tasks that go with the issue; none for any other action.
    pub fn subtasks(&self) -> &[IssueKey] {
        match self {
            IssueAction::Archive { subtasks } | IssueAction::Delete { subtasks } => subtasks,
            _ => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_action_and_its_undo_are_of_one_kind() {
        use IssueAction::*;
        let pairs = [
            (Watch, Unwatch, ActionKind::Watch),
            (Vote, Unvote, ActionKind::Vote),
            (Close(Some(CloseReason::NotPlanned)), Reopen, ActionKind::Close),
            (Lock, Unlock, ActionKind::Lock),
            (Pin, Unpin, ActionKind::Pin),
            (Archive { subtasks: vec![] }, Unarchive, ActionKind::Archive),
        ];
        for (action, undo, kind) in pairs {
            assert_eq!((action.kind(), undo.kind()), (kind, kind));
            assert!(!action.is_irreversible() && !undo.is_irreversible());
        }
    }

    #[test]
    fn only_a_deletion_cannot_be_undone_and_it_says_what_goes_along() {
        let delete = IssueAction::Delete { subtasks: vec![IssueKey::parse("PROJ-2")] };
        assert_eq!(delete.kind(), ActionKind::Delete);
        assert!(delete.is_irreversible());
        assert_eq!(delete.subtasks(), [IssueKey::parse("PROJ-2")]);
        let archive = IssueAction::Archive { subtasks: vec![IssueKey::parse("PROJ-3")] };
        assert_eq!(archive.subtasks(), [IssueKey::parse("PROJ-3")]);
        assert!(IssueAction::Close(None).subtasks().is_empty());
    }
}
