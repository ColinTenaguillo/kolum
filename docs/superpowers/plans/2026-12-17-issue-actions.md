# Issue Actions Implementation Plan

> Executed task by task, in order; steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Watch, vote, close, lock, pin, archive and delete an issue from kolum, each offered only where the tracker allows it.

**Architecture:** The domain names the actions and a new port, `IssueActions`, says which are open on an issue and does one, as `transitions` and `transition` do for statuses. `kolum-app` narrows and groups the answers (`offer_actions`), sends an action as one more `Write`, and is the one place that decides what must be confirmed. The TUI draws the menu and the confirmation box; each adapter maps the port in an `actions.rs` of its own.

**Tech Stack:** Rust 2024 (1.88), tokio, ratatui, insta, GitHub GraphQL, Jira REST v3.

**Spec:** `docs/superpowers/specs/2026-12-17-issue-actions-design.md`

## Global Constraints

- Crate boundaries as in CONTRIBUTING: no tracker's word above its adapter; no `match` on the provider's name outside its adapter.
- No new dependency in any `Cargo.toml`.
- An action that cannot be undone is confirmed, and that rule lives in `kolum-app`, not in the TUI.
- Nothing is inherited from `global` in the `confirm` context; `y` confirms; `n`, `Enter`, `q`, `Esc` do not.
- Every public item has a doc comment in the repository's style: why, not what.
- A shortcut with a known limit is commented `shortcut: <limit>, <when to upgrade>`.
- Commits, comments and docs in English. Commit subject: the changelog line, Conventional Commits, 70 to 110 characters, saying what changes for the reader. The body says why and how it was proved.
- Before each commit: `cargo test --locked`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo fmt --check`. Then, on the files of the task, before committing: `crapper --changed --threshold 10` (no function the task wrote or changed above it), `dryer --changed --threshold 0.8` (nothing new), `mutator --changed` (no survivor on the lines changed). `.metrics/` is not committed.
- Local commits only. Nothing is pushed without being asked for.

## Review Focus

1. **`w`, `j`, `w` typed faster than the tracker answers:** both cards are watched, the first is not lost. (Task 6)
2. **An issue just watched, then a sync from a board copy that does not say or that was kept from before:** its header goes on saying `watching`. (Task 3, Task 6)
3. **A sync already on its way, or a lagging index, when a deletion is taken:** the board that lands after shows the card nowhere, and its text is not written back to disk. (Task 4, Task 7)
4. **One deletion of a range refused:** the others go, that card alone comes back, and the status line names it. (Task 7)
5. **The confirmation on a small terminal (40 × 10), or with long keys (`python-language-server#12`):** the question, every key listed and "This cannot be undone." stay readable. (Task 7)

## File Structure

| File | Responsibility |
|---|---|
| `crates/kolum-domain/src/action.rs` (new) | `IssueAction`, `CloseReason`, `ActionKind` |
| `crates/kolum-domain/src/ports.rs` | the `IssueActions` port, `Capability::Actions` |
| `crates/kolum-provider-fake/src/actions.rs` (new) | every action in memory |
| `crates/kolum-app/src/actions.rs` (new) | `Choice`, `ActionOffer`: narrowing, grouping, what is confirmed, the writes |
| `crates/kolum-app/src/write.rs` | `Write::Act`, three `Change`s, how they settle |
| `crates/kolum-app/src/{store,writer}.rs`, `crates/kolum/src/cache.rs` | forgetting a deleted issue on disk |
| `crates/kolum-app/src/{service,issue_store}.rs` | `Command::Actions`, the second look before a deletion, `Event::Deleted` |
| `crates/kolum/src/ui/confirm.rs` (new) | the confirmation box: its text, its first half second, its drawing |
| `crates/kolum/src/ui/{mod,sources,picker,detail}.rs`, `crates/kolum/src/keymap/` | keys, menu, header |
| `crates/kolum-provider-jira/src/actions.rs`, `crates/kolum-provider-github/src/actions.rs` (new) | the port on each tracker |

---

### Task 1: The domain names the actions

**Files:**
- Create: `crates/kolum-domain/src/action.rs`
- Modify: `crates/kolum-domain/src/{lib,ports,issue,query}.rs`; every `Issue { .. }` literal and every `impl Provider` the compiler names (fake `issue()`, GitHub `issue_of`, Jira `map::issue`, test providers)
- Modify: `CONTRIBUTING.md` (glossary)
- Test: in `action.rs`, `ports.rs`, `crates/kolum/src/cache.rs`

**Interfaces:**
- Produces, exported from `kolum_domain`:

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueAction {
    Watch, Unwatch, Vote, Unvote, Close(Option<CloseReason>), Reopen, Lock, Unlock, Pin, Unpin,
    Archive { subtasks: Vec<IssueKey> }, Unarchive, Delete { subtasks: Vec<IssueKey> },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason { Completed, NotPlanned }
/// Declared in the order of the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActionKind { Watch, Vote, Close, Lock, Pin, Archive, Delete }
impl IssueAction {
    pub fn kind(&self) -> ActionKind;
    pub fn is_irreversible(&self) -> bool;
    /// The sub-tasks that go with the issue; none for any other action.
    pub fn subtasks(&self) -> &[IssueKey];
}
#[async_trait]
pub trait IssueActions: Send + Sync {
    async fn actions(&self, key: &IssueKey) -> Result<Vec<IssueAction>>;
    async fn act(&self, key: &IssueKey, action: &IssueAction) -> Result<()>;
}
```

- `Provider: BoardSource + IssueReader + IssueSearch + IssueWriter + IssueActions + UserDirectory`
- `Capability::Actions`; `Issue::watched: Option<bool>` with `#[serde(default)]`, last field

- [ ] **Step 1: Write the failing tests**

```rust
// action.rs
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
    assert!(IssueAction::Close(None).subtasks().is_empty());
}

// ports.rs, with `impl IssueActions for TwoPages {}`
#[test]
fn a_provider_with_no_actions_says_so() {
    let key = IssueKey::parse("PROJ-1");
    let none = DomainError::Unsupported(Capability::Actions);
    assert_eq!(now(TwoPages.actions(&key)), Err(none.clone()));
    assert_eq!(now(TwoPages.act(&key, &IssueAction::Watch)), Err(none));
}
```

In `cache.rs`, `an_issue_kept_before_watching_was_known_still_reads`: save an issue, remove `,"watched":null` from its file (assert the text was there), read it back with `issues()`: one issue, `watched == None`.

- [ ] **Step 2: Run them to see them fail** — `cargo test --locked -p kolum-domain`. Expected: does not compile, `IssueAction` not found.

- [ ] **Step 3: Implement.** Both port methods default to `Err(DomainError::Unsupported(Capability::Actions))`. Each provider gets an empty `impl IssueActions for … {}` and declares nothing yet; every `Issue` literal gets `watched: None`. `cache.rs`'s `VERSION` stays 4: the field has a default.

- [ ] **Step 4: Glossary.** In CONTRIBUTING, add `IssueActions` to the **Port** entry, and after **Action**: "**Issue action**: something done to an issue as a whole (watch, close, delete…). The provider says which are open on an issue; a key's **action** asks for one."

- [ ] **Step 5: Run everything** — `cargo test --locked`. Expected: PASS.

- [ ] **Step 6: Commit** — `feat(domain): name what can be done to an issue as a whole, and let a provider say which are open on it`

---

### Task 2: The demo provider does them all

**Files:**
- Create: `crates/kolum-provider-fake/src/actions.rs`
- Modify: `crates/kolum-provider-fake/src/lib.rs` (`State`, `board_issues`, `capabilities`)
- Test: in `actions.rs`

**Interfaces:**
- Consumes: Task 1.
- Produces: `impl IssueActions for FakeProvider`; `Capability::Actions` declared; test levers `pub fn add_subtask(&self, parent: &IssueKey, child: &IssueKey)` (the child joins the parent's `subtasks` and takes it as `parent`) and `pub fn most_actions_read_at_once(&self) -> usize`.

Rules, so that the menu differs from card to card, in this order (the `ActionKind` order):

| Action | Offered |
|---|---|
| Watch, Unwatch | always |
| Vote, Unvote | not on an issue reported by `me` (`user(0)`) |
| Close as completed, as not planned; Reopen | always |
| Lock, Unlock, Pin, Unpin | bugs only |
| Archive | always, with its sub-tasks |
| Delete | not in status `done`, with its sub-tasks |
| an archived issue | `Unarchive` alone |

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test]
async fn what_is_open_differs_from_card_to_card() {
    use IssueAction::*;
    let fake = FakeProvider::new();
    let closing = [Close(Some(CloseReason::Completed)), Close(Some(CloseReason::NotPlanned))];
    let [completed, not_planned] = closing;
    let (archive, delete) = (Archive { subtasks: vec![] }, Delete { subtasks: vec![] });
    let on = async |key: &str| fake.actions(&IssueKey::parse(key)).await.unwrap();
    let bug = [Watch, Vote, completed.clone(), not_planned.clone(), Lock, Pin, archive.clone(), delete.clone()];
    assert_eq!(on("ACME-5").await, bug);
    assert_eq!(on("ACME-9").await, [Watch, completed.clone(), not_planned.clone(), archive.clone(), delete], "mine: no vote");
    assert_eq!(on("ACME-8").await, [Watch, Vote, completed, not_planned, archive], "done: not deleted");
}
```

Also, each on a fresh provider:
- `each_action_done_offers_its_undo`: for each of Watch/Unwatch, Vote/Unvote, Close(Completed)/Reopen, Lock/Unlock, Pin/Unpin on ACME-5: after `act`, the undo is offered and the action is not; after the undo, the first list again.
- `an_archived_issue_leaves_the_board_and_comes_back`: archived, ACME-5 is in no page of `board_issues` and offers `[Unarchive]`; unarchived, `board_issues` since just before holds it.
- `a_deletion_takes_the_subtasks_along`: after `add_subtask(ACME-5, ACME-21)`, ACME-5 offers `Delete { subtasks: [ACME-21] }`; done, `issue` of both is `NotFound`, and deleting with `subtasks: vec![]` instead is refused with `Conflict`.
- `watching_shows_on_the_issue_and_not_on_the_boards_copy`: after Watch, `issue()` and `issues_in_full()` say `Some(true)`, `board_issues()` says `None`, and `updated` has not moved (as on Jira: an incremental sync never reports it).

- [ ] **Step 2: Run to see them fail** — `cargo test --locked -p kolum-provider-fake`. Expected: FAIL, `Unsupported(Actions)`.

- [ ] **Step 3: Implement.** `State` gains `marks: HashMap<IssueKey, Marks>` with `#[derive(Default)] struct Marks { voted, closed, locked, pinned, archived: bool }`; `watched` lives on the `Issue`, `Some(false)` at the start. An action not offered is `Err(Conflict)`. `Unarchive` goes through `with_issue`, which stamps `updated`; the others do not. Deleting also drops links to what went. `actions` counts itself in and out around a `tokio::task::yield_now().await` for `most_actions_read_at_once`.

- [ ] **Step 4: Run to see them pass**, then the whole suite: the snapshots must not move.

- [ ] **Step 5: Commit** — `feat(demo): let the demo's issues be watched, voted for, closed, locked, pinned, archived and deleted`

---

### Task 3: What to offer, what to confirm, what shows at once

**Files:**
- Create: `crates/kolum-app/src/actions.rs`
- Modify: `crates/kolum-app/src/write.rs` (`Write`, `Change`, `apply`, `change_board`, `refresh`, `Pending::written`), `crates/kolum-app/src/service.rs` (`send_write`), `crates/kolum-app/src/lib.rs`
- Test: in `actions.rs` and `write.rs`

**Interfaces:**
- Consumes: Task 1.
- Produces, exported from `kolum_app`:

```rust
/// One thing that can be done, and the issues it is open on.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// Each issue with its own action: the sub-tasks that go differ.
    pub on: Vec<(IssueKey, IssueAction)>,
    /// How many issues were asked, those that go with their parent left out.
    pub of: usize,
}
impl Choice {
    pub fn action(&self) -> &IssueAction;          // the first issue's
    pub fn subtasks(&self) -> Vec<IssueKey>;       // all that go along
}
#[derive(Debug, Clone, PartialEq)]
pub enum ActionOffer { Nothing, Take(Choice), Confirm(Choice), Choose(Vec<Choice>) }

pub fn offer_actions(read: &[(IssueKey, Vec<IssueAction>)], kind: Option<ActionKind>) -> ActionOffer;
/// One choice picked: done, or confirmed first when it cannot be undone.
pub fn chosen(choice: Choice) -> ActionOffer;
pub fn action_writes(choice: &Choice) -> Vec<Outgoing>;
```

- `Write::Act(IssueAction)`; `Change::{Watched(bool), Archived { subtasks: Vec<IssueKey> }, Deleted { subtasks: Vec<IssueKey> }}`

- [ ] **Step 1: Write the failing tests for the offer** (`actions.rs`; `k` is `IssueKey::parse`)

```rust
fn delete(subtasks: &[&str]) -> IssueAction {
    IssueAction::Delete { subtasks: subtasks.iter().map(|s| k(s)).collect() }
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
    let ActionOffer::Confirm(asked) = offer_actions(&read, Some(ActionKind::Delete)) else { panic!() };
    let ActionOffer::Choose(menu) = offer_actions(&read, None) else { panic!() };
    assert_eq!(chosen(menu[1].clone()), ActionOffer::Confirm(asked));
    assert!(matches!(chosen(menu[0].clone()), ActionOffer::Take(_)));
}

#[test]
fn a_range_counts_the_issues_each_choice_is_open_on() {
    let closing = |r| IssueAction::Close(Some(r));
    let read = [
        (k("P-1"), vec![IssueAction::Watch, closing(CloseReason::Completed), closing(CloseReason::NotPlanned)]),
        (k("P-2"), vec![IssueAction::Unwatch]),
        (k("P-3"), vec![IssueAction::Watch]),
    ];
    let ActionOffer::Choose(menu) = offer_actions(&read, None) else { panic!() };
    let counts: Vec<_> = menu.iter().map(|c| (c.action().clone(), c.on.len(), c.of)).collect();
    assert_eq!(counts, [
        (IssueAction::Watch, 2, 3), (IssueAction::Unwatch, 1, 3),
        (closing(CloseReason::Completed), 1, 3), (closing(CloseReason::NotPlanned), 1, 3),
    ], "by kind, the two reasons apart");
}

#[test]
fn a_subtask_selected_with_its_parent_goes_with_it_once() {
    let read = [(k("P-2"), vec![delete(&[])]), (k("P-1"), vec![delete(&["P-2", "P-3"])])];
    let ActionOffer::Confirm(c) = offer_actions(&read, Some(ActionKind::Delete)) else { panic!() };
    assert_eq!((c.on.len(), c.of, c.subtasks()), (1, 1, vec![k("P-2"), k("P-3")]));
    let writes = action_writes(&c);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].2, Write::Act(delete(&["P-2", "P-3"])));
}
```

Add `an_archived_parent_takes_its_subtasks_too`: the same folding for `Archive`.

- [ ] **Step 2: Write the failing tests for what shows** (`write.rs`, on the demo board)

- `what_is_deleted_or_archived_leaves_the_board_with_its_subtasks`: `Change::Deleted { subtasks: [ACME-21] }` on ACME-5, then the same with `Archived`: neither ACME-5 nor ACME-21 in `pending.over(&board)`; after `refused(op)` both are back, at their places.
- `a_deletion_taken_never_comes_back`: `begin`, `written(op, false, 3)`, then `landed(4)` and `landed(400)`: `over` a board that still holds the card hides it.
- `watched_and_archived_show_until_a_board_asked_for_after_lands`: for each, `written(op, true, 3)`; after `landed(3)` still shown, after `landed(4)` no more.
- `watching_shows_on_the_open_issue_at_once`: `pending.on(issue)` with `Watched(true)` says `Some(true)`.
- `a_copy_that_does_not_say_keeps_the_issue_watched` (Review Focus 2): `refresh(shown, fresh)` with `shown.watched == Some(true)`: kept when `fresh.watched` is `None`, replaced when it is `Some(false)`.

- [ ] **Step 3: Run to see them fail** — `cargo test --locked -p kolum-app`. Expected: does not compile.

- [ ] **Step 4: Implement.** Two actions are the same choice when their variants are the same, and for `Close` their reasons too; choices come in the order first met within `ActionKind`'s order. Watch and Unwatch map to `Change::Watched`, Archive and Delete to theirs, every other action to `Change::Update(IssueUpdate::default())` as `comment_write` does. In `Pending::written`, only a change the read back shows is dropped at once (not `Rank`, `Watched`, `Archived`); a `Deleted` is kept with `taken_after: Some(u64::MAX)`, which no board outlives. `send_write` gains `Write::Act(action) => provider.act(key, &action).await`.

- [ ] **Step 5: Run to see them pass** — `cargo test --locked -p kolum-app`.

- [ ] **Step 6: Commit** — `feat(app): group what can be done over a range of issues, and ask first for what cannot be undone`

---

### Task 4: A deleted issue leaves the disk

**Files:**
- Modify: `crates/kolum-app/src/store.rs` (both ports, `Memory`), `crates/kolum-app/src/writer.rs`, `crates/kolum/src/cache.rs`
- Test: in `writer.rs` and `cache.rs`

**Interfaces:**
- Produces:

```rust
// Store: these issues' cards leave every board kept.
fn forget(&self, keys: &[IssueKey]) -> std::io::Result<()>;
// IssueArchive: what is kept of these issues goes.
fn forget(&self, keys: &[IssueKey]) -> std::io::Result<()>;
// writer.rs
Job::Forget(Vec<IssueKey>)
```

Same name on both ports, so called as `Store::forget(storage, &keys)` and `IssueArchive::forget(storage, &keys)`.

- [ ] **Step 1: Write the failing tests**

- `cache.rs`, `a_forgotten_issue_leaves_its_file_and_every_board_kept`: the demo board saved under `None` and `Some("1")`, two issues and a layout saved; `forget` one of the two issues. No file of the directory contains its key as `"key":"ACME-5"`, nor its title; the other issue, the layout and both boards' `synced_at` and remaining cards are unchanged. Forgetting a key never kept is `Ok`.
- `writer.rs`, `a_board_saved_after_does_not_bring_a_forgotten_card_back` (Review Focus 3): through `start(Arc<Memory>)`, send `Job::Board(None, board, at)`, `Job::Forget([ACME-5])`, `Job::Board(None, board, at)` again; drop the writer, await `done`: the board kept has every card but ACME-5.

- [ ] **Step 2: Run to see them fail** — `cargo test --locked -p kolum-app -p kolum cache`.

- [ ] **Step 3: Implement.** `Cache`'s `Store::forget` reads each board file back (`files("")` but the `issue-` and `layout-` ones), and rewrites through `write` only those that held a card; a file that does not read is left alone, as `board()` does. A missing issue file is no error. The `write` loop in `writer.rs` keeps the set of keys forgotten this run and takes them out of any later `Job::Board` before it runs.

- [ ] **Step 4: Run to see them pass**, then `cargo test --locked`.

- [ ] **Step 5: Commit** — `feat(cache): forget an issue on demand, its file and its card on every board kept`

---

### Task 5: The service reads, acts and looks twice

**Files:**
- Modify: `crates/kolum-app/src/service.rs`, `crates/kolum-app/src/issue_store.rs`
- Test: in both

**Interfaces:**
- Consumes: `Write::Act`, `Job::Forget`, the fake's `add_subtask` and `most_actions_read_at_once`.
- Produces:

```rust
Command::Actions(Vec<IssueKey>)
/// One answer per issue asked, in the order asked.
Event::Actions(Vec<(IssueKey, Result<Vec<IssueAction>, DomainError>)>)
/// A deletion the provider took: the issue, then the sub-tasks gone with it.
Event::Deleted { op: u64, keys: Vec<IssueKey> }
// issue_store.rs: forgets them, then answers `Deleted`, so that no read of
// them can be announced after it. The event to send when the store is gone.
pub fn deleted(&self, op: u64, keys: Vec<IssueKey>) -> Option<Event>;
```

- [ ] **Step 1: Write the failing tests** (`service.rs`)

- `the_actions_of_several_issues_come_back_in_one_answer`: `Actions([ACME-5, ACME-999, ACME-9])` answers once, in that order, `NotFound` for the second, the fake's own list for the others.
- `at_most_eight_issues_are_asked_at_once`: 30 keys; `most_actions_read_at_once()` is at most 8 and at least 2.
- `an_action_is_a_write_read_back`: `Write::Act(Watch)` on ACME-5 answers `Written` with `issue.watched == Some(true)`.
- `a_deletion_answers_with_everything_gone`: with ACME-21 a sub-task of ACME-5 and `Memory` holding both, `Write::Act(Delete { subtasks: [ACME-21] })` answers `Deleted { keys: [ACME-5, ACME-21] }` and no `Written`; once the service is closed, `Memory` holds neither.
- `a_subtask_added_since_is_not_deleted_unseen`: `add_subtask(ACME-5, ACME-21)` after the choice was made with `subtasks: []`; the write answers `WriteFailed` with exactly `Conflict("it changed since you confirmed, nothing was deleted")`, the service's own words and not the provider's refusal, and both issues still read.

(`issue_store.rs`)
- `a_read_of_a_deleted_issue_that_lands_later_is_dropped`: `deleted(1, [ACME-5])`, then `opened(ACME-5's detail)` and `bulk([ACME-5's, ACME-9's])`: the events are `Deleted`, then `ReadIssues` with ACME-9 alone, and `Memory` never holds ACME-5.

- [ ] **Step 2: Run to see them fail** — `cargo test --locked -p kolum-app`.

- [ ] **Step 3: Implement.**
  - `actions(provider: &Arc<dyn Provider>, keys: Vec<IssueKey>) -> Event`: `keys.chunks(8)`, one `tokio::spawn` per key, awaited in order (`const ACTIONS_AT_ONCE: usize = 8`).
  - `send_write`: for an irreversible action, `provider.actions(key)` must still contain exactly that action, else `Conflict("it changed since you confirmed, nothing was deleted")`. A reversible one is sent as it is.
  - `written` returns `Option<Event>`, as `load_issue` does: a deletion taken goes to `issues.deleted(op, keys)` and is not read back.
  - The store keeps the keys deleted this run; `take` drops `Opened`, `Bulk` and `Kept` copies of them before `land`, which expects to lose only to a copy held.

- [ ] **Step 4: Run to see them pass**, then `cargo test --locked`.

- [ ] **Step 5: Commit** — `feat(app): read what several issues allow, do one action, and delete only what was confirmed`

---

### Task 6: The menu and its keys

**Files:**
- Modify: `crates/kolum/src/keymap/action.rs`, `crates/kolum/src/keymap/mod.rs` (`DEFAULTS`), `crates/kolum/src/ui/mod.rs`, `crates/kolum/src/ui/sources.rs`, `crates/kolum/src/ui/picker.rs` (`Pick`), `crates/kolum/src/ui/detail.rs` (`header`), `crates/kolum/src/main.rs`
- Modify: `README.md` (Features, Changing issues)
- Test: `crates/kolum/tests/screens.rs`

**Interfaces:**
- Consumes: Tasks 3 and 5.
- Produces: `Settings::actions: bool`; `Pick::Act(kolum_app::Choice)`; `App::act(&mut self, choice: Choice)`; `App::offered(&mut self, offer: ActionOffer, asked: &Asked)`, the one place an `ActionOffer` is carried out, from an answer or from a choice picked in the menu (`chosen(choice)`, never `typed`), which Task 7 completes; in `App`, `acting: Vec<Asked>` with `struct Asked { keys: Vec<IssueKey>, kind: Option<ActionKind>, typed: bool }`.

New actions (all of them `writes()`):

| Variant | Name | Default key, `board` and `detail` | Description |
|---|---|---|---|
| `IssueActions` | `issue_actions` | `<leader>m` | What can be done to the issue |
| `Watch` | `watch` | `w` | Watch the issue, or stop |
| `Vote` | `vote` | none | Vote for the issue, or take it back |
| `CloseIssue` | `close_issue` | none | Close the issue, or reopen it |
| `Lock` | `lock` | none | Lock the conversation, or unlock it |
| `Pin` | `pin` | none | Pin the issue, or unpin it |
| `Archive` | `archive` | none | Archive the issue, or bring it back |

(`delete` comes with its box, in Task 7.)

Menu labels: `Watch`, `Stop watching`, `Vote`, `Take the vote back`, `Close`, `Close as completed`, `Close as not planned`, `Reopen`, `Lock the conversation`, `Unlock the conversation`, `Pin`, `Unpin`, `Archive`, `Unarchive`, `Delete…`. After them, when they apply: ` (3 of 5)`, ` (with 3 sub-tasks)`, ` (3 of 5, with 1 sub-task)`.

- [ ] **Step 1: Write the failing tests.** A helper beside `transitions_event`: `async fn actions_event(keys: &[&str]) -> Event`, the fake's answers.

```rust
#[tokio::test]
async fn w_watches_the_card_at_once() {
    let mut app = loaded().await;
    app.take_effects();
    press(&mut app, "w");
    let nine = IssueKey::parse("ACME-9");
    assert_eq!(app.take_effects(), [Effect::Send(Command::Actions(vec![nine]))]);
    app.on_event(actions_event(&["ACME-9"]).await);
    let sent = writes(app.take_effects());
    assert_eq!(sent.len(), 1, "one way: no question asked");
    assert_eq!((sent[0].1.as_str(), &sent[0].2), ("ACME-9", &Write::Act(IssueAction::Watch)));
}

/// Two cards in a row, typed faster than the tracker answers.
#[tokio::test]
async fn the_next_card_watched_does_not_lose_the_one_before() {
    let mut app = loaded().await;
    press(&mut app, "wjw");
    app.take_effects();
    app.on_event(actions_event(&["ACME-9"]).await);
    app.on_event(actions_event(&["ACME-16"]).await);
    let watched: Vec<_> = writes(app.take_effects()).into_iter().map(|w| w.1).collect();
    assert_eq!(watched, ["ACME-9", "ACME-16"]);
}
```

And:
- `the_menu_of_an_issue`: `ll<Space>m` (ACME-5), the answer, `settle`: a snapshot; picking `Pin` sends `Act(Pin)` on ACME-5.
- `a_range_says_how_many_each_choice_is_open_on`: `vj<Space>m` over ACME-9 and ACME-16: the menu shows `Vote (1 of 2)` and `Watch` with no count; picking `Vote` writes to ACME-16 alone.
- `an_action_open_on_no_card_says_so`: `:pin<CR>` on ACME-9: `Pin is not open on ACME-9`, nothing sent.
- `an_issue_that_cannot_be_read_is_named_and_left_out`: an `Actions` event with `Err(NotFound)` for ACME-9 and a list for ACME-16, after `vjw`: one write, on ACME-16, and the status line names ACME-9.
- `an_archived_card_leaves_the_board_and_a_refusal_puts_it_back`: `:archive<CR>` on ACME-9, the answer: the card is gone and ACME-16 is highlighted; `WriteFailed`: it is back, and `app.deadline()` is within 6 s (a sync is due).
- `an_archived_issue_stays_open`: ACME-5 open, `:archive<CR>` answered and `Written`: still on screen, and `Space m` answered by the fake shows `Unarchive` alone.
- `a_choice_says_how_many_and_what_goes_along` (unit test in `sources.rs`): `Archive (with 3 sub-tasks)`, `Archive (3 of 5, with 1 sub-task)`, `Watch (3 of 5)`, `Delete…`.
- `the_open_issue_says_it_is_watched` (Review Focus 2): ACME-5 open and read with `watched: Some(true)`: the header holds `⋅ watching`; a `BoardLoaded` whose copies say `None` lands: still there; `w` answered by `[Unwatch]`: gone at once.
- `a_read_only_provider_takes_no_action` (`writable: false`) and `a_provider_without_actions_says_so` (`actions: false`): `w` sends nothing and says why.

- [ ] **Step 2: Run to see them fail** — `cargo test --locked -p kolum --test screens`.

- [ ] **Step 3: Implement.**
  - `issue_action` sends the seven to `ask_actions(keys, kind)`: the request pushed on `acting`, then `Command::Actions(keys)`. `on_actions` takes the first `Asked` with those keys; an answer nobody waits for is ignored.
  - `on_key` and `on_paste` first mark every `Asked` already there as `typed`.
  - `offered`: `Nothing` says `Pin is not open on ACME-9` (the kind's name; `No action is open on …` for the menu); `Take` acts; `Choose` opens `sources::ActionChoice { keys, choices }`, titled `titled("Actions", &keys)`; `Confirm` says `Deleting is not available yet` until Task 7, so that nothing is deleted unasked at this commit.
  - `act` is `write(action_writes(&choice))`, then says `ACME-9: Watch`; issues that could not be read are said last.
  - `write_failed` calls `sync_soon()`, for every write: after a refusal or no answer, only the tracker knows.
  - `header` adds ` ⋅ watching` after the date when `issue.watched == Some(true)`.
  - `main.rs`: `actions` from `Capability::Actions`; the tests' `settings()` sets it.

- [ ] **Step 4: Accept the snapshots** — `INSTA_UPDATE=always cargo test --locked -p kolum`, then `git diff crates/kolum/tests/snapshots`: only the new menu and the new lines of the help page.

- [ ] **Step 5: README.** Features: "Watch, vote, close, lock, pin, archive and delete, offered where the tracker allows it". Changing issues: `w` · `Space m` | Watch the issue, or stop · everything that can be done to it, on a card, the open issue or a range; `vote`, `close_issue`, `lock`, `pin` and `archive` run from `Space p`, `:` or a key of your own. Add `w` and `Space m` to the visual mode line.

- [ ] **Step 6: Run everything, then commit** — `feat(actions): watch with w, and vote, close, lock, pin or archive an issue from the Space m menu`

---

### Task 7: Deleting, once confirmed

**Files:**
- Create: `crates/kolum/src/ui/confirm.rs`
- Modify: `crates/kolum/src/keymap/{action,mod}.rs`, `crates/kolum/src/ui/mod.rs` (`Focus`, `contexts`, `on_key`, `close`, `focused_action`, `draw`, `on_event`)
- Modify: `README.md` (Changing issues, Configuration › Keys, Where things live)
- Test: in `confirm.rs`, `crates/kolum/tests/screens.rs`, the contexts test in `keymap/mod.rs`

**Interfaces:**
- Consumes: `ActionOffer::Confirm`, `Event::Deleted`, `App::act`, `App::offered`, `Asked::typed`.
- Produces: `Action::Delete` (`delete`, "Delete the issue, once confirmed", `writes()`), `dd` on `board` and `detail`; `Context::Confirm` (`confirm`, "Confirmation"), tenth of `Context::ALL`; `Focus::Confirm`, topmost; and

```rust
pub(super) struct Confirming { pub choice: Choice, title: Option<String>, opened: Instant }
impl Confirming {
    pub fn new(choice: Choice, title: Option<String>, now: Instant) -> Self;
    /// Not for its first half second: what was typed before the box was
    /// seen is no answer to it.
    pub fn listens(&self, now: Instant) -> bool;
    /// The question, and the lines under it, none wider than `cols`.
    pub fn text(&self, cols: usize, yes: &str, no: &str) -> (String, Vec<String>);
}
```

Defaults in `[keys.confirm]`: `y` → `confirm`; `n`, `<CR>`, `q`, `<Esc>`, `<C-c>` → `close`.

- [ ] **Step 1: Write the failing tests of the text** (`confirm.rs`; `one(key, subtasks)` builds a `Confirming` on one issue titled as below)

```rust
let (question, lines) = one("ACME-12", &["ACME-13", "ACME-14", "ACME-15"]).text(60, "y", "n");
assert_eq!(question, "Delete ACME-12?");
assert_eq!(lines, [
    "Login fails after the session expires",
    "Its 3 sub-tasks go with it:",
    "ACME-13, ACME-14, ACME-15",
    "This cannot be undone.",
    "y delete · n keep",
]);
```

- `one_subtask_is_told_in_the_singular`: `Its sub-task goes with it:`; with none, neither that line nor the keys.
- `a_range_counts_everything_that_goes`: 7 issues, 4 sub-tasks: `Delete 7 issues and 4 sub-tasks?`, the first five keys, each issue followed by its sub-tasks, then `and 6 more`; with no sub-task, `Delete 7 issues?`.
- `long_keys_wrap_and_are_never_cut` (Review Focus 5): five `python-language-server#12…` at 40 columns: every key whole on some line, no line wider than 40.

- [ ] **Step 2: Write the failing screen tests.** A helper `fn later(app: &mut App, keys: &str)`: as `press`, at `Instant::now() + 1 s`.

- `dd_asks_and_y_deletes`: `dd`, the answer: a snapshot of the box, nothing sent; `later("y")`: one `Act(Delete { subtasks: [] })`, the card gone, ACME-16 highlighted. Then `Event::Deleted`: `ACME-9 deleted`.
- `nothing_but_y_deletes`: for each of `n`, `<CR>`, `q`, `<Esc>`, `<C-c>`: box closed, nothing sent, `app.quit` false. For each of `x`, `j`, `<Space>`, `:`, `?`: box still there, nothing sent.
- `keys_typed_ahead_never_confirm`: `ddyy`, then the answer: no box, nothing deleted, and the status line says it was cancelled. And `dd`, the answer, `press("yy")` at once: the box is still there and nothing sent; `later("n")` closes it.
- `delete_from_the_menu_asks_too`: `Delete…` picked in `Space m` opens the same box.
- `an_issue_that_cannot_be_deleted_says_so`: `dd` on ACME-8: `Delete is not open on ACME-8`.
- `a_deleted_issue_closes_with_its_subtasks_and_is_read_no_more`: ACME-5 open, `Deleted { keys: [ACME-5, ACME-21] }`: the board is on screen; a paste of `ACME-5` then opens nothing from memory, only `LoadIssue`.
- `a_board_that_still_holds_a_deleted_card_does_not_show_it` (Review Focus 3): after `Deleted`, a `BoardLoaded` asked before and one asked after, both with ACME-9: on neither screen.
- `one_refusal_in_a_range_puts_that_card_back_alone` (Review Focus 4): `vjdd`, the answer, `later("y")`: two writes; `Deleted` for ACME-9, `WriteFailed` for ACME-16: ACME-16 is back, ACME-9 is not, the status line names ACME-16.
- `the_box_fits_a_small_terminal` (Review Focus 5): at 40 × 10 the screen holds `Delete ACME-9?` and `This cannot be undone.`; at 10 × 3 drawing does not panic.

- [ ] **Step 3: Run to see them fail** — `cargo test --locked -p kolum`.

- [ ] **Step 4: Implement.**
  - `offered`, on `Confirm`: from an `Asked` with `typed`, says `Delete cancelled: a key came before the answer`; else opens the box with the title of a lone issue, `opened: Instant::now()`.
  - `on_key` returns at once while the box does not listen. `Action::Confirm` there acts on its choice; `Action::Close` drops it and says `Nothing deleted`.
  - A paste while the box is open does nothing; one between `dd` and its answer cancels, as a key does.
  - The last line names the first key bound to `confirm` and to `close` in the context, from `keymap.help_rows(Context::Confirm)`, so that it tells the truth once rebound; an action left without a key is left out of it.
  - Drawn last, over everything, `popup(question)`, as wide as 60 columns or the screen, as high as its lines.
  - `Event::Deleted { op, keys }`: `pending.written(op, false, board_request)`, the keys out of `read`, `drafts` and `latest`, the detail closed when it shows one, `sync_soon()`, and `ACME-9 deleted`, or `ACME-5 and 1 sub-task deleted`.

- [ ] **Step 5: README.** Changing issues: `dd` | Delete the issue, or the range, once confirmed: `y` deletes, `n` `Enter` `q` `Esc` do not. Keys: `confirm` joins the list of contexts, and "`confirm` inherits nothing from `global`". Where things live: "A deleted issue leaves the cache at once."

- [ ] **Step 6: Accept the snapshots as in Task 6, run everything, then commit** — `feat(actions): delete an issue with dd, after a box that names everything that goes and that only y confirms`

---

### Task 8: Jira

**Files:**
- Create: `crates/kolum-provider-jira/src/actions.rs`, `crates/kolum-provider-jira/tests/fixtures/issue_actions.json`
- Modify: `crates/kolum-provider-jira/src/client.rs` (`delete` takes `query: &[(&str, String)]`), `src/lib.rs` (`unlink`, `JiraProvider`, capabilities), `src/map.rs` (`watched`), `src/tests.rs` (routes), `tests/live.rs`
- Modify: `README.md` (Known limits)

**Interfaces:**
- Consumes: Task 1.
- Produces: `impl IssueActions for JiraProvider`, `Capability::Actions`, and in `actions.rs`:

```rust
/// What does not change in a session.
pub(crate) struct Session { me: UserId, watching: bool, voting: bool }
fn open(fields: &Value, permissions: &Value, session: &Session, flavor: JiraFlavor) -> Vec<IssueAction>;
/// Why an archive answered 200 archived nothing.
fn archive_refusal(answer: &Value) -> Option<String>;
```

- [ ] **Step 1: Write the failing tests of `open`**, from a base of fields (a Story reported by another, two sub-tasks, not watched, not voted), all permissions, both settings on (`{ 2 }` is with both sub-tasks):

| Test | Change to the base | Expected |
|---|---|---|
| `everything_jira_allows` | none | `[Watch, Vote, Archive { 2 }, Delete { 2 }]` |
| `watched_and_voted_offer_their_undo` | `isWatching`, `hasVoted` true | `Unwatch`, `Unvote` |
| `ones_own_issue_takes_no_vote` | reporter is me | no `Vote` |
| `what_the_site_turned_off_is_not_offered` | `watchingEnabled`, `votingEnabled` false | `[Archive, Delete]` |
| `archiving_takes_an_administrator_and_no_subtask` | no `ADMINISTER`; `issuetype.subtask` true; Data Center | no `Archive`, each |
| `deleting_takes_the_permission` | no `DELETE_ISSUES` | no `Delete` |
| `an_archived_issue_can_only_come_back` | `softArchived: { "isArchived": true }` | `[Unarchive]`; without `ADMINISTER`, `[]` |

- [ ] **Step 2: Write the failing tests of the requests**, against the stand-in (routes added for `issue/ACME-5` with `softArchived` asked for, `mypermissions`, `configuration`, `watchers`, `votes`, `issue/archive`, `issue/unarchive`, `DELETE issue/ACME-5`):

- `actions_are_read_in_one_go_and_the_session_once`: two `actions` calls: `issue` and `mypermissions?issueKey=ACME-5&permissions=DELETE_ISSUES%2CADMINISTER` asked twice, `configuration` and `myself` once.
- `each_action_sends_what_jira_expects`: `POST …/watchers` with the JSON string `"<my account id>"`; `DELETE …/watchers?accountId=…` (Data Center: `?username=`); `POST` and `DELETE …/votes`; `PUT …/issue/archive` and `…/unarchive` with `{"issueIdsOrKeys":["ACME-5"]}`; `DELETE …/issue/ACME-5` with no query for `subtasks: []`, `?deleteSubtasks=true` for some.
- `an_archive_refused_inside_a_200_is_a_failure`: `{"errors":{"issueIsSubtask":{"count":1,"issueIdsOrKeys":["ACME-5"],"message":"Issue is subtask."}},"numberOfIssuesUpdated":0}` gives `Conflict("Issue is subtask.")`; `{"numberOfIssuesUpdated":1}` is `Ok`; `{"numberOfIssuesUpdated":0}` alone is `Conflict`.
- `what_jira_never_does_is_unsupported`: `act(Pin)` is `Unsupported(Actions)`, no request sent.
- In `an_issue_maps_every_field`: `watched` from `watches.isWatching`; a board's copy, which does not ask for `watches`, says `None`. `FIELDS` stays as it is: watching does not stamp `updated`, so a board's copy would go stale and no sync would say so.

- [ ] **Step 3: Run to see them fail** — `cargo test --locked -p kolum-provider-jira`.

- [ ] **Step 4: Implement.** Fields asked: `watches,votes,subtasks,issuetype,reporter,softArchived`. The issue and the permissions are read together, with the session in a `OnceCell` of `JiraProvider`.

- [ ] **Step 5: The live test** (`tests/live.rs`, ignored, only with `KOLUM_LIVE_WRITES=1`): `actions_and_put_back`: on the first board issue, watch or stop then back, vote and back when offered; then `create` an issue titled `kolum live test, safe to delete`, delete it, and read `NotFound`. It deletes nothing it did not create. Not run here: it writes to a real site.

- [ ] **Step 6: README, Known limits:** archiving needs Jira Premium or Enterprise, elsewhere Jira's refusal shows; an issue brought back from the archive returns to the board on `r`; on Data Center watching, voting and deleting are untested and there is no archiving.

- [ ] **Step 7: Run everything, then commit** — `feat(jira): watch, vote for, archive and delete an issue, as its permissions and the site's settings allow`

---

### Task 9: GitHub

**Files:**
- Create: `crates/kolum-provider-github/src/actions.rs`, `crates/kolum-provider-github/tests/fixtures/actions.json`
- Modify: `crates/kolum-provider-github/src/lib.rs` (`issue_of`, capabilities), `src/queries.rs` (`ITEM`, the new query and mutations), `src/tests.rs`, fixtures `item.json` and `items.json` (`viewerSubscription`)
- Modify: `README.md` (Changing issues, Known limits)

**Interfaces:**
- Consumes: Task 1; `GithubProvider::{known, item, project, graphql}`.
- Produces: `impl IssueActions for GithubProvider`, `Capability::Actions`, and `fn open(content: &Value, item: &Value) -> Vec<IssueAction>`, where `content` is the issue, pull request or draft and `item` its project item, null off the board.

Read in one request, by the content's id and the item's: `state locked isPinned viewerSubscription viewerCanSubscribe viewerCanReact viewerCanClose viewerCanReopen viewerCanDelete reactionGroups { content viewerHasReacted } repository { viewerPermission }` (`isPinned` and `viewerCanDelete` on an issue only), and `isArchived project { viewerCanUpdate }`.

- [ ] **Step 1: Write the failing tests of `open`**, from an open issue of an `ADMIN`, not subscribed, in a project they can update (below, `Close(Completed)` is `Close(Some(CloseReason::Completed))`, and `{}` is no sub-task):

| Test | Content | Expected |
|---|---|---|
| `everything_github_allows` | the base | `[Watch, Vote, Close(Completed), Close(NotPlanned), Lock, Pin, Archive {}, Delete {}]` |
| `what_is_done_offers_its_undo` | `SUBSCRIBED`, 👍 by me, closed, locked, pinned, item archived | `[Unwatch, Unvote, Reopen, Unlock, Unpin, Unarchive, Delete {}]` |
| `an_ignored_issue_can_be_watched` | `IGNORED` | `Watch` |
| `a_closed_issue_is_not_closed_again` | `CLOSED`, `viewerCanClose: true` | `Reopen`, no `Close` |
| `a_pull_request_closes_without_a_reason_and_is_never_deleted_nor_pinned` | `PullRequest`, `OPEN` | `[Watch, Vote, Close(None), Lock, Archive {}]` |
| `a_merged_pull_request_is_not_reopened` | `MERGED` | neither `Close` nor `Reopen` |
| `locking_an_issue_takes_moderate_and_a_pull_request_write` | each of `READ TRIAGE MODERATE TRIAGE_PLUS WRITE MAINTAIN ADMIN` | issue: from `MODERATE` and `TRIAGE_PLUS` up; pull request: from `WRITE` up |
| `pinning_takes_write` | the same | from `WRITE` up |
| `a_draft_is_archived_or_deleted` | `DraftIssue` | `[Archive {}, Delete {}]`; project not updatable: `[]` |
| `off_the_project_there_is_nothing_to_archive` | item null | no `Archive` |
| `every_viewer_flag_counts` | each `viewerCan…` false in turn | its action missing |

- [ ] **Step 2: Write the failing tests of the requests**, against the stand-in:

- `each_action_sends_its_mutation`, by name and variables: `updateSubscription(subscribableId, state: SUBSCRIBED / UNSUBSCRIBED)`; `addReaction` / `removeReaction(subjectId, content: THUMBS_UP)`; `closeIssue(issueId, stateReason: COMPLETED / NOT_PLANNED)`; `closePullRequest(pullRequestId)`; `reopenIssue(issueId)`, `reopenPullRequest(pullRequestId)`; `lockLockable` / `unlockLockable(lockableId)`; `pinIssue` / `unpinIssue(issueId)`; `archiveProjectV2Item` / `unarchiveProjectV2Item(projectId, itemId)`; `deleteIssue(issueId)`; for a draft `deleteProjectV2Item(projectId, itemId)`.
- `a_mutation_github_refuses_is_an_error`: `{"data":{"pinIssue":null},"errors":[{"message":"Maximum 3 pinned issues"}]}` is an `Err` that says so.
- `a_card_is_not_ranked_next_to_one_that_left`: with the fixture's three items, once the first is deleted, or archived, `rank(third, Before(second))` sends `after: null`, not the first's id.
- `a_deleted_issue_is_known_no_more`: `issue(&key)` is `NotFound`; an archived one still offers `Unarchive`.
- In `items_become_issues_with_their_project_fields`: `watched` is `Some(true)` for `SUBSCRIBED`, `Some(false)` for the two others, `None` for a draft and for a search hit.

- [ ] **Step 3: Run to see them fail** — `cargo test --locked -p kolum-provider-github`.

- [ ] **Step 4: Implement.** A deletion takes the issue out of `known` and its item out of `order`; an archive, out of `order` only. GitHub keeps a deleted issue's sub-issues, so `subtasks` is always empty.

- [ ] **Step 5: Check the read against GitHub**, with `gh api graphql` and no mutation: the new query on an issue, a pull request and a project item of this repository answers with no `errors`.

- [ ] **Step 6: README.** Changing issues: on GitHub a vote is a 👍. Known limits: GitHub allows three pinned issues in a repository and does not say who may pin, so kolum offers it from the write role up; an issue archived in an earlier run is brought back from the project's page; closing an issue does not move its card, whose column is the Status field.

- [ ] **Step 7: Run everything, then commit** — `feat(github): watch, vote, close, lock, pin, archive and delete, as your role on the repository allows`

---

### Task 10: The whole, checked

**Files:** whatever the checks find.

- [ ] **Step 1: What CI runs** — `cargo build --locked --all-targets && cargo test --locked && cargo clippy --locked --all-targets -- -D warnings && cargo fmt --check`. Expected: all pass.
- [ ] **Step 2: Over the whole change** — `crapper --threshold 10`, `dryer --threshold 0.8`, `mutator --since-last-run`: nothing new above the thresholds, no survivor in the files of this plan.
- [ ] **Step 3: In a terminal** — `cargo run --release -- --demo`: `w`, `Space m`, `vj` then `Space m`, `dd` then `n`, `dd` then `y`, `dd` on an open issue, `:archive`. The board, the box and the status line do what Tasks 6 and 7 say.
- [ ] **Step 4: Review the whole diff** against the spec with fresh eyes; every finding is fixed or answered before the last commit, then Step 1 again.
- [ ] **Step 5: With the user's yes, and only then, on real trackers:** the three points the spec left open (Jira refusing a vote on one's own issue; what an archived Jira issue takes; who may pin on GitHub) and the live Jira test. Each answer goes to the spec's "To check while building", and to the table it corrects.
- [ ] **Step 6: Hand over** the commits, what was not checked, and the choice of how to integrate them. Pushing, the pull request and the tracking item are each asked for.
