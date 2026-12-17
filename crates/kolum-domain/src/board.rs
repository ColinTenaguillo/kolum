use crate::ids::{BoardId, StatusId};
use serde::{Deserialize, Serialize};

/// A space that holds boards: a Jira project, a GitHub repository or org.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub key: String,
    pub name: String,
}

/// How many of a filter's issues are loaded: a saved search may match a
/// whole site, where a board is kept to what a team works on.
pub const FILTER_MAX: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoardKind {
    Kanban,
    Scrum,
    /// A saved search, its issues in one list in the order of its query.
    Filter,
    Other,
}

/// A board as a list of boards shows it, before its configuration is read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardSummary {
    pub id: BoardId,
    pub name: String,
    pub kind: BoardKind,
    pub project: Option<Project>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Board {
    pub id: BoardId,
    pub name: String,
    pub kind: BoardKind,
    pub project: Option<Project>,
    /// In display order, left to right.
    pub columns: Vec<Column>,
}

/// A column groups one or more statuses: "In Progress" can hold both
/// "In Progress" and "Blocked". A status in no column is not on the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub statuses: Vec<StatusId>,
    pub wip_limit: Option<u32>,
}

impl Board {
    /// A saved search as a board: one column, for every status.
    pub fn of_filter(id: BoardId, name: String) -> Self {
        let list = Column { name: "Issues".into(), statuses: vec![], wip_limit: None };
        Board { id, name, kind: BoardKind::Filter, project: None, columns: vec![list] }
    }

    /// The most issues loaded of it.
    pub fn most_issues(&self) -> usize {
        if self.kind == BoardKind::Filter { FILTER_MAX } else { usize::MAX }
    }

    /// The column a status lands in, if the board shows it at all.
    pub fn column_of(&self, status: &StatusId) -> Option<usize> {
        if self.kind == BoardKind::Filter {
            return Some(0);
        }
        self.columns.iter().position(|c| c.statuses.contains(status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(kind: BoardKind) -> Board {
        let column = |name: &str, statuses: &[&str]| Column {
            name: name.into(),
            statuses: statuses.iter().map(|s| StatusId::new(*s)).collect(),
            wip_limit: None,
        };
        Board {
            id: BoardId::new("1"),
            name: "b".into(),
            kind,
            project: None,
            columns: vec![column("To Do", &["1"]), column("Doing", &["2", "3"])],
        }
    }

    #[test]
    fn a_status_lands_in_the_column_that_holds_it_or_in_none() {
        let kanban = board(BoardKind::Kanban);
        assert_eq!(kanban.column_of(&StatusId::new("3")), Some(1));
        assert_eq!(kanban.column_of(&StatusId::new("9")), None);
    }

    #[test]
    fn a_filter_shows_every_status_in_its_one_list() {
        let filter = Board::of_filter(BoardId::new("f"), "Mine".into());
        assert_eq!(filter.columns.len(), 1);
        assert_eq!(filter.column_of(&StatusId::new("9")), Some(0));
        assert_eq!(filter.most_issues(), FILTER_MAX);
        assert_eq!(board(BoardKind::Scrum).most_issues(), usize::MAX);
    }
}
