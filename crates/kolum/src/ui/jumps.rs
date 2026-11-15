//! Vim's jump list: each view left, the board or an issue, as it was
//! left, to go back to it with `<C-o>` and forward again with `<C-i>`.

use super::detail::Tab;
use kolum_domain::{BoardId, IssueKey};
use std::collections::VecDeque;

/// A view as it was left.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Board(BoardSpot),
    Issue(Spot),
}

impl View {
    /// One board, or one issue, wherever in it.
    fn same(&self, other: &View) -> bool {
        match (self, other) {
            (View::Board(a), View::Board(b)) => a.id == b.id,
            (View::Issue(a), View::Issue(b)) => a.key == b.key,
            _ => false,
        }
    }
}

/// Where the board was left: which one, filtered how, on which card.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardSpot {
    /// None before any board has arrived.
    pub id: Option<BoardId>,
    pub filter: String,
    pub card: Option<IssueKey>,
}

/// Where an issue was left: how far down, on which activity tab.
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    pub key: IssueKey,
    pub scroll: u16,
    pub tab: Tab,
}

impl Spot {
    /// An issue opened afresh: at its top, on its comments.
    pub fn top(key: IssueKey) -> Self {
        Spot { key, scroll: 0, tab: Tab::Comments }
    }
}

/// How many steps each way are kept; the oldest goes past that.
const CAP: usize = 100;

/// For the session only.
#[derive(Debug, Default)]
pub struct Jumps {
    back: Stack,
    forward: Stack,
}

/// The newest last.
type Stack = VecDeque<View>;

impl Jumps {
    /// A view left for another: the way forward is dropped.
    pub fn leave(&mut self, view: View) {
        push(&mut self.back, view);
        self.forward.clear();
    }

    /// `n` steps back from `here`, the view on screen, or as many as
    /// there are; those passed become the steps forward.
    pub fn back(&mut self, here: View, n: u32) -> Option<View> {
        walk(&mut self.back, &mut self.forward, here, n)
    }

    /// `n` steps forward again from `here`, which become steps back.
    pub fn forward(&mut self, here: View, n: u32) -> Option<View> {
        walk(&mut self.forward, &mut self.back, here, n)
    }
}

fn walk(from: &mut Stack, to: &mut Stack, here: View, n: u32) -> Option<View> {
    let mut at = step(from, to, here)?;
    for _ in 1..n {
        match step(from, to, at.clone()) {
            Some(next) => at = next,
            None => break,
        }
    }
    Some(at)
}

/// The next view of `from` that is not `here`, which goes to `to`.
fn step(from: &mut Stack, to: &mut Stack, here: View) -> Option<View> {
    from.retain(|v| !v.same(&here));
    let next = from.pop_back()?;
    push(to, here);
    Some(next)
}

/// As vim does, a view is kept once, where it was last left.
fn push(stack: &mut Stack, view: View) {
    stack.retain(|v| !v.same(&view));
    stack.push_back(view);
    if stack.len() > CAP {
        stack.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(key: &str, scroll: u16) -> View {
        View::Issue(Spot { scroll, ..Spot::top(IssueKey::parse(key)) })
    }

    fn board(id: &str, filter: &str) -> View {
        let id = Some(BoardId::new(id));
        View::Board(BoardSpot { id, filter: filter.into(), card: None })
    }

    #[test]
    fn back_and_forward_walk_the_views_left_in_order() {
        let mut jumps = Jumps::default();
        jumps.leave(board("1", "@me"));
        jumps.leave(at("A-1", 3));
        jumps.leave(board("2", ""));
        assert_eq!(
            jumps.back(at("A-2", 5), 1),
            Some(board("2", "")),
            "the board it was opened from"
        );
        assert_eq!(jumps.back(board("2", "bug"), 1), Some(at("A-1", 3)));
        assert_eq!(jumps.back(at("A-1", 3), 1), Some(board("1", "@me")), "as it was left");
        assert_eq!(jumps.back(board("1", ""), 1), None, "nothing older");
        assert_eq!(jumps.forward(board("1", ""), 1), Some(at("A-1", 3)));
        assert_eq!(jumps.forward(at("A-1", 4), 1), Some(board("2", "bug")), "as it was left");
        assert_eq!(jumps.back(board("2", "bug"), 1), Some(at("A-1", 4)));
        jumps.leave(at("A-1", 4));
        assert_eq!(jumps.forward(board("1", ""), 1), None, "leaving drops the way forward");
    }

    #[test]
    fn one_view_twice_in_a_row_is_one_step() {
        let mut jumps = Jumps::default();
        jumps.leave(at("A-1", 1));
        jumps.leave(at("A-2", 1));
        jumps.leave(at("A-2", 9));
        jumps.leave(board("1", "a"));
        jumps.leave(board("1", "b"));
        assert_eq!(jumps.back(at("A-3", 0), 1), Some(board("1", "b")));
        assert_eq!(jumps.back(board("1", "b"), 1), Some(at("A-2", 9)));
        assert_eq!(jumps.back(at("A-2", 9), 1), Some(at("A-1", 1)));
        jumps.leave(at("A-3", 0));
        assert_eq!(jumps.back(at("A-3", 2), 1), None, "the view on screen is no step");
    }

    #[test]
    fn a_view_left_again_is_kept_once_where_it_was_last_left() {
        let mut jumps = Jumps::default();
        jumps.leave(board("1", "a"));
        jumps.leave(at("A-1", 0));
        jumps.leave(board("1", "b"));
        jumps.leave(at("A-2", 0));
        assert_eq!(jumps.back(board("1", "c"), 1), Some(at("A-2", 0)), "the board on screen");
        assert_eq!(jumps.back(at("A-2", 0), 1), Some(at("A-1", 0)));
        assert_eq!(jumps.back(at("A-1", 0), 1), None);
        assert_eq!(jumps.forward(at("A-1", 0), 2), Some(board("1", "c")), "as it was left");
    }

    #[test]
    fn a_count_takes_as_many_steps_as_there_are() {
        let mut jumps = Jumps::default();
        for n in 1..=4 {
            jumps.leave(at(&format!("A-{n}"), 0));
        }
        assert_eq!(jumps.back(at("A-5", 0), 3), Some(at("A-2", 0)));
        assert_eq!(jumps.forward(at("A-2", 0), 9), Some(at("A-5", 0)), "the last there is");
        assert_eq!(jumps.back(at("A-5", 0), 2), Some(at("A-3", 0)));
    }

    #[test]
    fn the_oldest_goes_past_a_hundred() {
        let mut jumps = Jumps::default();
        for n in 0..=CAP {
            jumps.leave(at(&format!("A-{n}"), 0));
        }
        let mut here = board("1", "");
        let mut seen = 0;
        while let Some(view) = jumps.back(here, 1) {
            seen += 1;
            assert_ne!(view, at("A-0", 0));
            here = view;
        }
        assert_eq!(seen, CAP);
    }
}
