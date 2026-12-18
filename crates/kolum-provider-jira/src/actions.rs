//! What Jira lets one do to an issue as a whole. No endpoint lists it: the
//! issue, the user's permissions on it and the site's settings say.

use crate::client::Method;
use crate::dto::UserDto;
use crate::{JiraFlavor, JiraProvider, map};
use async_trait::async_trait;
use kolum_domain::*;
use serde_json::{Value, json};

const FIELDS: &str = "watches,votes,subtasks,issuetype,reporter,resolution,softArchived";

/// What does not change in a session.
pub(crate) struct Session {
    me: UserId,
    watching: bool,
    voting: bool,
}

impl JiraProvider {
    async fn session(&self) -> Result<&Session> {
        self.session
            .get_or_try_init(|| async {
                let path = format!("{}/configuration", self.api());
                let (me, site) = tokio::try_join!(self.me(), self.client.get::<Value>(&path, &[]))?;
                let on = |setting: &str| site[setting] == true;
                let (watching, voting) = (on("watchingEnabled"), on("votingEnabled"));
                Ok(Session { me: me.id, watching, voting })
            })
            .await
    }

    /// Jira answers 200 to an archive it refused, with the reason inside.
    async fn move_archive(&self, key: &IssueKey, to: &str) -> Result<()> {
        let path = format!("{}/issue/{to}", self.api());
        let body = json!({ "issueIdsOrKeys": [key.as_str()] });
        match archive_refusal(&self.client.send(Method::PUT, &path, &body).await?) {
            Some(why) => Err(DomainError::Conflict(why)),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl IssueActions for JiraProvider {
    async fn actions(&self, key: &IssueKey) -> Result<Vec<IssueAction>> {
        let issue = format!("{}/issue/{key}", self.api());
        let permissions = format!("{}/mypermissions", self.api());
        let fields = [("fields", FIELDS.to_string())];
        let wanted = [
            ("issueKey", key.to_string()),
            ("permissions", "DELETE_ISSUES,ADMINISTER".to_string()),
        ];
        let (issue, permissions, session) = tokio::try_join!(
            self.client.get::<Value>(&issue, &fields),
            self.client.get::<Value>(&permissions, &wanted),
            self.session(),
        )?;
        Ok(open(&issue["fields"], &permissions["permissions"], session, self.settings.flavor))
    }

    async fn act(&self, key: &IssueKey, action: &IssueAction) -> Result<()> {
        let issue = format!("{}/issue/{key}", self.api());
        let (watchers, votes) = (format!("{issue}/watchers"), format!("{issue}/votes"));
        match action {
            IssueAction::Watch => {
                let me = json!(self.session().await?.me.as_str());
                self.client.send(Method::POST, &watchers, &me).await.map(drop)
            }
            IssueAction::Unwatch => {
                let me = self.session().await?.me.to_string();
                self.client.delete(&watchers, &[(self.user_key("username"), me)]).await.map(drop)
            }
            IssueAction::Vote => {
                self.client.request(Method::POST, &votes, &[], None).await.map(drop)
            }
            IssueAction::Unvote => self.client.delete(&votes, &[]).await.map(drop),
            IssueAction::Archive { .. } => self.move_archive(key, "archive").await,
            IssueAction::Unarchive => self.move_archive(key, "unarchive").await,
            // Not asked for, Jira refuses an issue with sub-tasks nobody named.
            IssueAction::Delete { subtasks } => {
                let along = (!subtasks.is_empty()).then(|| ("deleteSubtasks", "true".to_string()));
                self.client.delete(&issue, along.as_slice()).await.map(drop)
            }
            _ => Err(DomainError::Unsupported(Capability::Actions)),
        }
    }
}

fn open(
    fields: &Value,
    permissions: &Value,
    session: &Session,
    flavor: JiraFlavor,
) -> Vec<IssueAction> {
    use IssueAction::*;
    let may = |permission: &str| permissions[permission]["havePermission"] == true;
    // A sub-task goes to the archive, and comes back, with its parent alone.
    let archives =
        may("ADMINISTER") && flavor == JiraFlavor::Cloud && fields["issuetype"]["subtask"] != true;
    if fields["softArchived"]["isArchived"] == true {
        return archives.then_some(Unarchive).into_iter().collect();
    }
    let reporter = serde_json::from_value::<UserDto>(fields["reporter"].clone());
    let mine = reporter.is_ok_and(|r| map::user(&r).id == session.me);
    let votes = session.voting && !mine && fields["resolution"].is_null();
    let subtasks: Vec<IssueKey> = fields["subtasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["key"].as_str().map(IssueKey::parse))
        .collect();
    let either = |done: &Value, undo, action| if *done == true { undo } else { action };
    let mut open = vec![];
    if session.watching {
        open.push(either(&fields["watches"]["isWatching"], Unwatch, Watch));
    }
    if votes {
        open.push(either(&fields["votes"]["hasVoted"], Unvote, Vote));
    }
    if archives {
        open.push(Archive { subtasks: subtasks.clone() });
    }
    if may("DELETE_ISSUES") {
        open.push(Delete { subtasks });
    }
    open
}

/// Why an archive answered 200 archived nothing.
fn archive_refusal(answer: &Value) -> Option<String> {
    let reasons = answer["errors"].as_object().into_iter().flatten();
    let reasons: Vec<&str> = reasons.filter_map(|(_, e)| e["message"].as_str()).collect();
    if !reasons.is_empty() {
        return Some(reasons.join("; "));
    }
    (answer["numberOfIssuesUpdated"] == 0).then(|| "Jira changed no issue".into())
}

#[cfg(test)]
mod tests {
    use super::IssueAction::*;
    use super::*;
    use serde_json::json;

    /// A story someone else reported, with two sub-tasks, neither watched
    /// nor voted for; every permission, and a site with everything on.
    struct Asked {
        fields: Value,
        permissions: Value,
        session: Session,
        flavor: JiraFlavor,
    }

    fn base() -> Asked {
        let issue = include_str!("../tests/fixtures/issue_actions.json");
        let mut issue: Value = serde_json::from_str(issue).unwrap();
        Asked {
            fields: issue["fields"].take(),
            permissions: json!({
                "DELETE_ISSUES": { "havePermission": true },
                "ADMINISTER": { "havePermission": true },
            }),
            session: Session { me: UserId::new("557058:colin"), watching: true, voting: true },
            flavor: JiraFlavor::Cloud,
        }
    }

    /// What is open on the base once `change` was made to it.
    fn with(change: impl FnOnce(&mut Asked)) -> Vec<IssueAction> {
        let mut asked = base();
        change(&mut asked);
        open(&asked.fields, &asked.permissions, &asked.session, asked.flavor)
    }

    fn without(asked: &mut Asked, permission: &str) {
        asked.permissions[permission]["havePermission"] = json!(false);
    }

    fn both() -> Vec<IssueKey> {
        ["ACME-50", "ACME-51"].map(IssueKey::parse).into()
    }

    #[test]
    fn everything_jira_allows() {
        let all = [Watch, Vote, Archive { subtasks: both() }, Delete { subtasks: both() }];
        assert_eq!(with(|_| {}), all);
    }

    #[test]
    fn watched_and_voted_offer_their_undo() {
        let undone = with(|a| {
            a.fields["watches"]["isWatching"] = json!(true);
            a.fields["votes"]["hasVoted"] = json!(true);
        });
        assert_eq!(undone[..2], [Unwatch, Unvote]);
        assert_eq!(undone.len(), 4);
    }

    #[test]
    fn ones_own_issue_takes_no_vote() {
        let mine = with(|a| a.fields["reporter"]["accountId"] = json!("557058:colin"));
        let left = [Watch, Archive { subtasks: both() }, Delete { subtasks: both() }];
        assert_eq!(mine, left);
        let server = with(|a| {
            a.flavor = JiraFlavor::DataCenter;
            a.session.me = UserId::new("colin");
            a.fields["reporter"] = json!({ "name": "colin", "displayName": "Colin" });
        });
        assert_eq!(server, [Watch, Delete { subtasks: both() }], "by user name on Data Center");
        assert!(with(|a| a.fields["reporter"] = Value::Null).contains(&Vote), "reported by nobody");
    }

    /// Jira takes no vote, nor one back, on what is resolved.
    #[test]
    fn a_resolved_issue_takes_no_vote() {
        for voted in [false, true] {
            let resolved = with(|a| {
                a.fields["resolution"] = json!({ "id": "10000", "name": "Done" });
                a.fields["votes"]["hasVoted"] = json!(voted);
            });
            let left = [Watch, Archive { subtasks: both() }, Delete { subtasks: both() }];
            assert_eq!(resolved, left);
        }
    }

    #[test]
    fn what_the_site_turned_off_is_not_offered() {
        let left = [Archive { subtasks: both() }, Delete { subtasks: both() }];
        let off = with(|a| (a.session.watching, a.session.voting) = (false, false));
        assert_eq!(off, left);
        assert!(with(|a| a.session.watching = false).contains(&Vote), "each on its own");
        assert!(with(|a| a.session.voting = false).contains(&Watch));
    }

    #[test]
    fn archiving_takes_an_administrator_and_no_subtask() {
        let left = [Watch, Vote, Delete { subtasks: both() }];
        assert_eq!(with(|a| without(a, "ADMINISTER")), left);
        assert_eq!(with(|a| a.fields["issuetype"]["subtask"] = json!(true)), left);
        assert_eq!(with(|a| a.flavor = JiraFlavor::DataCenter), left);
    }

    #[test]
    fn deleting_takes_the_permission() {
        let left = [Watch, Vote, Archive { subtasks: both() }];
        assert_eq!(with(|a| without(a, "DELETE_ISSUES")), left);
    }

    #[test]
    fn an_archived_issue_can_only_come_back() {
        let archive = |a: &mut Asked| a.fields["softArchived"] = json!({ "isArchived": true });
        assert_eq!(with(archive), [Unarchive]);
        let reader = with(|a| {
            archive(a);
            without(a, "ADMINISTER");
        });
        assert_eq!(reader, []);
        let subtask = with(|a| {
            archive(a);
            a.fields["issuetype"]["subtask"] = json!(true);
        });
        assert_eq!(subtask, [], "a sub-task comes back with its parent");
    }

    /// Jira answers 200 to an archive that archived nothing.
    #[test]
    fn an_archive_refused_inside_a_200_says_why() {
        let refused = json!({
            "errors": { "issueIsSubtask": {
                "count": 1, "issueIdsOrKeys": ["ACME-5"], "message": "Issue is subtask."
            }},
            "numberOfIssuesUpdated": 0
        });
        assert_eq!(archive_refusal(&refused), Some("Issue is subtask.".into()));
        assert_eq!(archive_refusal(&json!({ "numberOfIssuesUpdated": 1 })), None);
        let nothing = archive_refusal(&json!({ "errors": {}, "numberOfIssuesUpdated": 0 }));
        assert_eq!(nothing, Some("Jira changed no issue".into()));
    }
}
