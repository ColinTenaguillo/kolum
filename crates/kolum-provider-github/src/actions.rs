//! What GitHub lets one do to an issue, a pull request or a draft as a
//! whole: the content says most of it, its project item the rest.

use crate::{GithubProvider, Known, queries};
use async_trait::async_trait;
use kolum_domain::*;
use serde_json::{Value, json};

impl GithubProvider {
    /// What the key stands for, when that is sure: an action done to its
    /// twin might not be undone.
    fn sole(&self, key: &IssueKey) -> Result<Known> {
        let known = self.known(key)?;
        if known.twin {
            return Err(DomainError::Conflict(format!(
                "two issues are {key}, in repositories of different owners: do it in the browser"
            )));
        }
        Ok(known)
    }
}

#[async_trait]
impl IssueActions for GithubProvider {
    async fn actions(&self, key: &IssueKey) -> Result<Vec<IssueAction>> {
        let known = self.sole(key)?;
        let ids: Vec<String> = [known.content].into_iter().chain(known.item).collect();
        let data = self.graphql(queries::ACTIONS, json!({ "ids": ids })).await?;
        let (content, item) = (&data["nodes"][0], &data["nodes"][1]);
        if content.is_null() {
            return Err(DomainError::NotFound(key.to_string()));
        }
        Ok(open(content, item))
    }

    async fn act(&self, key: &IssueKey, action: &IssueAction) -> Result<()> {
        let known = self.sole(key)?;
        let (mutation, target, mut input) = mutation(&known.kind, action);
        if target == ITEM {
            input[ITEM] = json!(self.item(key)?);
            input["projectId"] = json!(self.project().await?.id);
        } else {
            input[target] = json!(known.content);
        }
        self.graphql(&queries::mutation(mutation), json!({ "input": input })).await?;
        if matches!(action, IssueAction::Archive { .. } | IssueAction::Delete { .. }) {
            // No card can be ranked after an item that left the project.
            let mut order = self.order.lock().unwrap_or_else(|e| e.into_inner());
            order.retain(|item| known.item.as_ref() != Some(item));
        }
        let mut map = self.known.lock().unwrap_or_else(|e| e.into_inner());
        match action {
            IssueAction::Delete { .. } => drop(map.remove(key)),
            // Off the board, this copy is all there is to read.
            IssueAction::Watch | IssueAction::Unwatch => {
                if let Some(known) = map.get_mut(key) {
                    known.issue.watched = Some(*action == IssueAction::Watch);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The field that names a project item, beside its project's.
const ITEM: &str = "itemId";

/// The mutation that does `action` to a content of this kind, the field it
/// names its target by, and what else it takes.
fn mutation(kind: &str, action: &IssueAction) -> (&'static str, &'static str, Value) {
    use IssueAction::*;
    let (pull, draft) = (kind == "PullRequest", kind == "DraftIssue");
    let state = |state: &str| json!({ "state": state });
    let vote = json!({ "content": VOTE });
    let reason = |reason: &str| json!({ "stateReason": reason });
    match action {
        Watch => ("updateSubscription", "subscribableId", state("SUBSCRIBED")),
        Unwatch => ("updateSubscription", "subscribableId", state("UNSUBSCRIBED")),
        Vote => ("addReaction", "subjectId", vote),
        Unvote => ("removeReaction", "subjectId", vote),
        Close(_) if pull => ("closePullRequest", "pullRequestId", json!({})),
        Close(Some(CloseReason::NotPlanned)) => ("closeIssue", "issueId", reason("NOT_PLANNED")),
        Close(_) => ("closeIssue", "issueId", reason("COMPLETED")),
        Reopen if pull => ("reopenPullRequest", "pullRequestId", json!({})),
        Reopen => ("reopenIssue", "issueId", json!({})),
        Lock => ("lockLockable", "lockableId", json!({})),
        Unlock => ("unlockLockable", "lockableId", json!({})),
        Pin => ("pinIssue", "issueId", json!({})),
        Unpin => ("unpinIssue", "issueId", json!({})),
        Archive { .. } => ("archiveProjectV2Item", ITEM, json!({})),
        Unarchive => ("unarchiveProjectV2Item", ITEM, json!({})),
        Delete { .. } if draft => ("deleteProjectV2Item", ITEM, json!({})),
        Delete { .. } => ("deleteIssue", "issueId", json!({})),
    }
}

/// GitHub has no vote; a thumbs up is what people sort issues by.
const VOTE: &str = "THUMBS_UP";

/// What is open on `content`, the issue, pull request or draft; `item` is
/// its project item, null off the board.
fn open(content: &Value, item: &Value) -> Vec<IssueAction> {
    use IssueAction::*;
    let is = |kind: &str| content["__typename"] == kind;
    let can = |flag: &str| content[flag] == true;
    let repository = &content["repository"];
    // Archived, a repository takes nothing, whatever the role.
    let role = repository["viewerPermission"].as_str().filter(|_| repository["isArchived"] != true);
    let role = role.unwrap_or_default();
    let writes = ["WRITE", "MAINTAIN", "ADMIN"].contains(&role);
    let moderates = writes || ["MODERATE", "TRIAGE_PLUS"].contains(&role);
    let in_project = item["project"]["viewerCanUpdate"] == true;
    let mut reactions = content["reactionGroups"].as_array().into_iter().flatten();
    let voted = reactions.any(|r| r["content"] == VOTE && r["viewerHasReacted"] == true);

    let either = |done: bool, undo, action| if done { undo } else { action };
    let watch = either(content["viewerSubscription"] == "SUBSCRIBED", Unwatch, Watch);
    let lock = either(content["locked"] == true, Unlock, Lock);
    let pin = either(content["isPinned"] == true, Unpin, Pin);
    let archive = either(item["isArchived"] == true, Unarchive, Archive { subtasks: vec![] });
    let locks = if is("Issue") { moderates } else { writes };
    // GitHub keeps the sub-issues of one deleted.
    let deletes = is("Issue") && can("viewerCanDelete") || is("DraftIssue") && in_project;

    let mut open = vec![];
    open.extend(can("viewerCanSubscribe").then_some(watch));
    open.extend(can("viewerCanReact").then_some(either(voted, Unvote, Vote)));
    open.extend(closing(content));
    open.extend(locks.then_some(lock));
    open.extend((is("Issue") && writes).then_some(pin));
    open.extend(in_project.then_some(archive));
    open.extend(deletes.then_some(Delete { subtasks: vec![] }));
    open
}

/// The state is read too: GitHub says one can close what is closed
/// already, and a merged pull request is closed for good.
fn closing(content: &Value) -> Vec<IssueAction> {
    use IssueAction::*;
    match content["state"].as_str() {
        Some("OPEN") if content["viewerCanClose"] == true => match content["__typename"].as_str() {
            Some("PullRequest") => vec![Close(None)],
            _ => [CloseReason::Completed, CloseReason::NotPlanned].map(Some).map(Close).into(),
        },
        Some("CLOSED") if content["viewerCanReopen"] == true => vec![Reopen],
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::IssueAction::*;
    use super::*;
    use serde_json::json;

    const ROLES: [&str; 7] =
        ["READ", "TRIAGE", "MODERATE", "TRIAGE_PLUS", "WRITE", "MAINTAIN", "ADMIN"];

    /// An open issue of an administrator's, not subscribed to, in a project
    /// they can update; and that project item.
    fn base() -> (Value, Value) {
        let answer = include_str!("../tests/fixtures/actions.json");
        let mut answer: Value = serde_json::from_str(answer).unwrap();
        let nodes = &mut answer["data"]["nodes"];
        (nodes[0].take(), nodes[1].take())
    }

    /// What is open on the base once `changes` were made to its content.
    fn with(changes: &[(&str, Value)]) -> Vec<IssueAction> {
        let (mut content, item) = base();
        for (field, value) in changes {
            content[field] = value.clone();
        }
        open(&content, &item)
    }

    fn of(kind: &str) -> (&'static str, Value) {
        ("__typename", json!(kind))
    }

    fn role(role: &str) -> (&'static str, Value) {
        ("repository", json!({ "viewerPermission": role }))
    }

    fn close(reason: CloseReason) -> IssueAction {
        Close(Some(reason))
    }

    fn archive() -> IssueAction {
        Archive { subtasks: vec![] }
    }

    /// GitHub keeps the sub-issues of one deleted: none is named.
    fn delete() -> IssueAction {
        Delete { subtasks: vec![] }
    }

    #[test]
    fn everything_github_allows() {
        let (completed, not_planned) =
            (close(CloseReason::Completed), close(CloseReason::NotPlanned));
        let all = [Watch, Vote, completed, not_planned, Lock, Pin, archive(), delete()];
        assert_eq!(with(&[]), all);
    }

    #[test]
    fn what_is_done_offers_its_undo() {
        let (mut content, mut item) = base();
        content["viewerSubscription"] = json!("SUBSCRIBED");
        content["reactionGroups"][0]["viewerHasReacted"] = json!(true);
        content["state"] = json!("CLOSED");
        content["locked"] = json!(true);
        content["isPinned"] = json!(true);
        item["isArchived"] = json!(true);
        let undo = [Unwatch, Unvote, Reopen, Unlock, Unpin, Unarchive, delete()];
        assert_eq!(open(&content, &item), undo);
    }

    #[test]
    fn an_ignored_issue_can_be_watched() {
        assert_eq!(with(&[("viewerSubscription", json!("IGNORED"))])[0], Watch);
    }

    /// GitHub says one can close what is closed already.
    #[test]
    fn a_closed_issue_is_not_closed_again() {
        let closed = with(&[("state", json!("CLOSED"))]);
        assert_eq!(closed[2..4], [Reopen, Lock]);
    }

    #[test]
    fn a_pull_request_closes_without_a_reason_and_is_never_deleted_nor_pinned() {
        let pull = with(&[of("PullRequest")]);
        assert_eq!(pull, [Watch, Vote, Close(None), Lock, archive()]);
    }

    #[test]
    fn a_merged_pull_request_is_not_reopened() {
        let merged = with(&[of("PullRequest"), ("state", json!("MERGED"))]);
        assert_eq!(merged, [Watch, Vote, Lock, archive()]);
    }

    #[test]
    fn locking_an_issue_takes_moderate_and_a_pull_request_write() {
        let locks = |kind: &str| {
            let can = |r: &&str| with(&[of(kind), role(r)]).contains(&Lock);
            ROLES.into_iter().filter(can).collect::<Vec<_>>()
        };
        assert_eq!(locks("Issue"), ROLES[2..]);
        assert_eq!(locks("PullRequest"), ROLES[4..]);
    }

    /// The role stays, the repository takes nothing.
    #[test]
    fn an_archived_repository_is_neither_locked_nor_pinned_in() {
        let archived = json!({ "viewerPermission": "ADMIN", "isArchived": true });
        let left = with(&[("repository", archived)]);
        assert!(!left.contains(&Lock) && !left.contains(&Pin), "{left:?}");
        assert_eq!(
            queries::ACTIONS.matches("repository { viewerPermission isArchived }").count(),
            2
        );
    }

    #[test]
    fn pinning_takes_write() {
        let pins = ROLES.into_iter().filter(|r| with(&[role(r)]).contains(&Pin));
        assert_eq!(pins.collect::<Vec<_>>(), ROLES[4..]);
    }

    #[test]
    fn a_draft_is_archived_or_deleted() {
        let draft = json!({ "__typename": "DraftIssue" });
        let (_, mut item) = base();
        assert_eq!(open(&draft, &item), [archive(), delete()]);
        item["project"]["viewerCanUpdate"] = json!(false);
        assert_eq!(open(&draft, &item), []);
    }

    #[test]
    fn off_the_project_there_is_nothing_to_archive() {
        let (content, mut item) = base();
        let off = open(&content, &Value::Null);
        assert_eq!(off[5..], [Pin, delete()]);
        item["project"]["viewerCanUpdate"] = json!(false);
        assert_eq!(open(&content, &item), off, "nor in a project one only reads");
    }

    #[test]
    fn every_viewer_flag_counts() {
        use ActionKind as K;
        let closed = ("state", json!("CLOSED"));
        for (flag, state, kind) in [
            ("viewerCanSubscribe", None, K::Watch),
            ("viewerCanReact", None, K::Vote),
            ("viewerCanClose", None, K::Close),
            ("viewerCanReopen", Some(closed), K::Close),
            ("viewerCanDelete", None, K::Delete),
        ] {
            let state: Vec<_> = state.into_iter().collect();
            let refused = [&state[..], &[(flag, json!(false))]].concat();
            let (gone, left): (Vec<_>, Vec<_>) =
                with(&state).into_iter().partition(|a| a.kind() == kind);
            assert!(!gone.is_empty(), "{flag}");
            assert_eq!(with(&refused), left, "{flag}");
        }
    }
}
