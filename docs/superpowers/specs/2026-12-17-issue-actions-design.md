# Issue actions: watch, vote, close, lock, pin, archive, delete

Status: approved on 2026-12-17. First of two batches (see Non-goals).

## Intent

Do from kolum what the tracker's site lets you do to an issue as a whole,
without opening the browser: follow it or stop following it, delete it, and
the rest. It must work across providers, with the domain knowing neither Jira
nor GitHub.

## Goals

- Watch, vote, close and reopen, lock, pin, archive, delete, each with its
  undo where the tracker has one.
- Only what this user may do to this issue now is offered.
- Nothing irreversible happens without a confirmation that names what goes.
- The same actions on one card, the open issue, or a visual range.

## Non-goals

- Starring an issue: neither tracker has it. Dropped by the user.
- Second batch, with its own design, as each needs something typed or picked:
  moving to another project or repository, attaching a file, logging time,
  deleting a comment, labels and priority on GitHub, closing as a duplicate.
- Watching on someone else's behalf.
- Jira's flag: `E` already sets it where the project puts it on the edit screen.
- Removing an issue from a GitHub project without archiving it.

## Anti-goals

- An action offered, then refused for a reason that could have been read first.
- A `match` on the provider's name outside its adapter.
- A key typed ahead that confirms a deletion.

## Approaches

- **A. One port method and one capability per action**, as links are today.
  Simple, but a capability holds for the whole provider, while the right to
  delete depends on the issue: kolum would offer to delete a pull request.
- **B. The issue says what can be done to it. Picked by the user.** The domain
  names the actions; a port lists those open on an issue and does one, as
  `transitions` and `transition` do for statuses. Costs a read before acting.
- **C. Free actions named by each provider.** The most flexible, but the domain
  no longer knows what watching or deleting is: no keys of their own, no
  watched state, no common rule for confirming.

## What the user sees

```
 ACME-12 · Actions                    Space m
 > Stop watching
   Vote
   Archive
   Delete…

 ┌ Delete ACME-12? ─────────────────────────┐
 │ Login fails after the session expires    │
 │ Its 3 sub-tasks go with it:              │
 │ ACME-13, ACME-14, ACME-15                │
 │ This cannot be undone.            y / N  │
 └──────────────────────────────────────────┘
```

| Action name | Default key (board, issue) | Does |
|---|---|---|
| `issue_actions` | `Space m` | The menu of what is open |
| `watch` | `w` | Watch, or stop |
| `delete` | `dd` | Delete, once confirmed |
| `vote` `close_issue` `lock` `pin` `archive` | none | Each or its undo; from the palette, `:`, or a key of one's own |

- A named action narrows the menu to its kind. One choice left is done at once,
  several open the menu (close as completed or as not planned), none says so:
  `Pin is not open on ACME-12`.
- On a range, the menu holds what is open on at least one card, with a count
  when it is not all of them: `Watch (3 of 5)`. It acts on those only.
- In the confirmation `y` deletes; `n`, `Enter`, `q` and `Esc` do not. It is a
  context of its own, `[keys.confirm]`, with nothing inherited from `global`.
- For a range it counts everything that goes, `Delete 7 issues and 4 sub-tasks?`,
  then lists the first five keys, sub-tasks among them, and `and 6 more`. A
  sub-task selected along with its parent goes with the parent, once.
- A key pressed between `dd` and its answer cancels the request, and the box
  takes no key for its first half second: `dd` then `yy` typed fast cannot
  confirm, however quick the answer. A menu still opens, as `t`'s does.
- `Archive` says when sub-tasks go along: `Archive (with 3 sub-tasks)`.
- The open issue's header says `watching` when it is watched.
- A deleted issue closes if it is open; an archived one stays open, with
  `Unarchive` in its menu.

## Domain (`kolum-domain`)

A new module, `action.rs`:

```rust
pub enum IssueAction {
    Watch, Unwatch,
    Vote, Unvote,
    /// With its reason where the tracker keeps one.
    Close(Option<CloseReason>), Reopen,
    Lock, Unlock,
    Pin, Unpin,
    /// With the sub-tasks that go with it, as for `Delete`.
    Archive { subtasks: Vec<IssueKey> }, Unarchive,
    Delete { subtasks: Vec<IssueKey> },
}
pub enum CloseReason { Completed, NotPlanned }
/// An action and its undo: what one key stands for.
pub enum ActionKind { Watch, Vote, Close, Lock, Pin, Archive, Delete }

impl IssueAction {
    pub fn kind(&self) -> ActionKind;
    /// Asked for twice. Only `Delete`.
    pub fn is_irreversible(&self) -> bool;
}
```

The port, in `ports.rs`, joins `Provider`'s supertraits. Both methods default to
`Unsupported(Capability::Actions)`:

```rust
pub trait IssueActions: Send + Sync {
    /// What the user may do to the issue now.
    async fn actions(&self, key: &IssueKey) -> Result<Vec<IssueAction>>;
    async fn act(&self, key: &IssueKey, action: &IssueAction) -> Result<()>;
}
```

- `Capability::Actions`: the provider has the port. The issue says which.
- `Issue::watched: Option<bool>`, `None` when the copy does not carry it, with
  `#[serde(default)]` so that issues cached today still read.

## Application (`kolum-app`)

- `Command::Actions(Vec<IssueKey>)`, answered by `Event::Actions`, one result
  per issue, read at most eight at a time. An issue that cannot be read is named
  in the status line and left out; the others go on.
- A pure function narrows and groups those answers, in the shape of `offer`:
  nothing, take, confirm, or choose. The rule that an irreversible action is
  confirmed lives there, not in the TUI.
- An irreversible action is read again right before it is done, and refused when
  the issue no longer offers exactly what was confirmed: a sub-task added since
  is never deleted unseen.
- Doing it is a `Write::Act(IssueAction)`, so it has the turns per issue, the
  timeout and the refusal of every other write.
- What shows at once: `Change::Watched(bool)`; `Change::Archived { subtasks }`
  and `Change::Deleted { subtasks }` take the cards off the board; the others
  change no card.
- A deletion the provider took never settles: search indexes lag, and a board
  read just after may still hold the issue. Archived and watched settle as a
  rank does, once a board asked for after lands: the read back does not say that
  a card left the board, and a board asked for before may still say otherwise.
- A deletion is not read back. It answers `Event::Deleted { op, keys }`, sub-tasks
  included. The TUI forgets its reads of them and closes the issue if it is open.
- `IssueStore` forgets them too and drops a read of them that lands later. The
  `IssueArchive` and `Store` ports each gain `forget(&[IssueKey])`: their files
  go, and their cards leave every board kept. The text of a deleted issue does
  not stay on disk.
- `refresh` keeps `watched` when the fresh copy does not carry it.
- A refused or unanswered action syncs soon: after a timeout, only the tracker
  knows whether it was done.

## Adapters

Each in an `actions.rs` of its own: both `lib.rs` are near 900 lines.

### Jira

Read together: the issue's `watches`, `votes`, `subtasks`, `issuetype`, `reporter`,
`resolution` and `softArchived`; `mypermissions` for `DELETE_ISSUES` and `ADMINISTER` on that
issue; and `configuration` once a session, for `watchingEnabled` and
`votingEnabled`.

| Action | Offered when | Done by |
|---|---|---|
| Watch | watching is enabled | `POST` / `DELETE …/watchers`, with the user's own account id |
| Vote | voting is enabled, not one's own issue, not resolved | `POST` / `DELETE …/votes` |
| Archive | `ADMINISTER`, not a sub-task, Cloud | `PUT /issue/archive`, `/issue/unarchive` |
| Delete | `DELETE_ISSUES` | `DELETE …/issue/{key}`, `deleteSubtasks=true` only when the action names some |
| Close, lock, pin | never | closing is a transition: `t` |

- Archiving needs Jira Premium or Enterprise, which `mypermissions` does not
  say: elsewhere an administrator is offered it and gets Jira's refusal.
- Archive answers 200 with `errors` inside: an issue refused there is a failure,
  as for a rank's 207.
- An archived issue offers `Unarchive` alone: Jira keeps it read-only.

### GitHub

One GraphQL read of the content, its project item, the project's
`viewerCanUpdate` and the repository's `viewerPermission`.

| Action | Offered when | Done by |
|---|---|---|
| Watch | `viewerCanSubscribe` | `updateSubscription`: `SUBSCRIBED`, `UNSUBSCRIBED` |
| Vote | `viewerCanReact` | its nearest: a 👍, `addReaction` / `removeReaction` |
| Close | open and `viewerCanClose` | `closeIssue` with a reason; `closePullRequest` without |
| Reopen | closed, not merged, `viewerCanReopen` | `reopenIssue`, `reopenPullRequest` |
| Lock | issue: `MODERATE` and up; pull request: `WRITE` and up | `lockLockable`, `unlockLockable` |
| Pin | issue, `WRITE` and up | `pinIssue`, `unpinIssue` |
| Archive | in the project, which the user can update | `archiveProjectV2Item`, `unarchiveProjectV2Item` |
| Delete | issue: `viewerCanDelete`; draft: the project can be updated | `deleteIssue`; `deleteProjectV2Item` |

- A draft has only Archive and Delete. A pull request is never deleted.
- `viewerCanClose` is true on a closed issue too, so the state is read as well.
- `viewerSubscription` joins the item query for `watched`. It answers with a
  `gh auth token` (checked on this repository).
- Closing does not move the card: its column is the project's Status field.

### Fake

Every action, kept in memory, except on a few issues that lack some of them, so
the demo and the tests show a menu that differs from card to card.

## Constraints

- Crate boundaries as in CONTRIBUTING: no tracker's word above its adapter.
- No new dependency.
- The README (features, keys, contexts, known limits, "Vote" being a 👍 on
  GitHub) and CONTRIBUTING (ports, glossary) change along.

## Tests

- Domain: which action belongs to which kind, and which is irreversible.
- Application: grouping over a range, a sub-task folded into its parent; a lone
  deletion asks; one whose sub-tasks changed since is refused; a deletion survives
  a board that still holds it; a late read of a deleted issue is dropped.
- Cache: a forgotten issue leaves its file and every board kept.
- Adapters: each row of the tables above against recorded answers, offered and
  not; the requests sent; the 200 that holds an error.
- Screens: the menu, a range's counts, the confirmation, each key that declines
  it, `dd` then `yy` typed before and just after the answer, a refusal putting the
  card back.
- Live Jira, ignored by default: watch and vote put back as they were; delete
  only an issue the test created.

## Known limits

- After `Unarchive` on Jira the card returns on a full read (`r`): an incremental
  sync does not report an issue that came back unchanged.
- On GitHub an archived issue can be unarchived while kolum still knows its
  project item, that is until it quits; after that, from the project's page.
- An archived card may show again for one sync when the tracker's index lags.
- A deletion that went through without an answer leaves the board at the next sync,
  but its text stays cached like any issue's, a month at most.
- Data Center: watching, voting and deleting by its own parameters, untested as
  the rest of it; no archiving.

## To check while building

- That Jira refuses a vote on one's own issue, and on a resolved one: known from
  its UI, absent from the API reference.
- That an archived Jira issue takes no vote, watch or deletion: same.
- That an archived Jira issue reads with `softArchived`: Atlassian's reference
  says so and shows it, forum posts say otherwise. Without it, `Unarchive` is
  never offered.
- Who may pin on GitHub: its documentation names no role. `WRITE` is the guess.

## Left to the builder

The wording of messages, the order of the menu, module-private types, the shape of
the GraphQL query, and the order of commits.
