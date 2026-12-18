//! The adapter against GitHub's GraphQL shapes (fixtures in
//! `tests/fixtures`), with no network: a local stand-in answers each
//! query by what it asks for.

use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/", $name))
    };
}

/// The answer to a GraphQL request, by the operation it names.
fn answer(query: &str, variables: &Value) -> &'static str {
    let has = |s: &str| query.contains(s);
    match () {
        _ if variables["id"] == "PVTI_new999" => fixture!("draft_item.json"),
        // A draft GitHub adds no item for, and one whose item is gone.
        _ if variables["title"] == "No item" => {
            r#"{"data":{"addProjectV2DraftIssue":{"projectItem":null}}}"#
        }
        _ if variables["title"] == "Gone" => {
            r#"{"data":{"addProjectV2DraftIssue":{"projectItem":{"id":"PVTI_gone"}}}}"#
        }
        _ if variables["id"] == "PVTI_gone" => r#"{"data":{"node":null}}"#,
        _ if has("projectV2(number") => fixture!("project.json"),
        _ if variables["after"] == "Y3Vyc29yOjM=" => fixture!("items_last.json"),
        _ if has("items(first") => fixture!("items.json"),
        _ if has("addProjectV2DraftIssue") => fixture!("add_draft.json"),
        _ if has("addComment") => fixture!("add_comment.json"),
        _ if has("edited:") => fixture!("edited_comment.json"),
        _ if query == queries::KIND => match variables["id"].as_str() {
            Some("IC_1") => r#"{"data":{"node":{"__typename":"IssueComment"}}}"#,
            Some("review") => r#"{"data":{"node":{"__typename":"PullRequestReview"}}}"#,
            _ => r#"{"data":{"node":{"__typename":"PullRequestReviewComment"}}}"#,
        },
        _ if has("mutation") => fixture!("ok.json"),
        _ if has("closedByPullRequestsReferences") => fixture!("closing_pull_requests.json"),
        _ if has("comments(first") => fixture!("comments.json"),
        _ if has("type: ISSUE") => fixture!("search.json"),
        _ if has("type: USER") => fixture!("users.json"),
        _ if has("viewer {") => fixture!("viewer.json"),
        _ if has("viewerCanSubscribe") => fixture!("actions.json"),
        _ => fixture!("item.json"),
    }
}

struct FakeGithub {
    url: String,
    /// Every request's body, parsed: `query` and `variables`.
    seen: Arc<Mutex<Vec<Value>>>,
}

async fn fake_github(status: u16, body: Option<&'static str>) -> FakeGithub {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/graphql", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let log = log.clone();
            tokio::spawn(async move {
                let mut request = vec![];
                let mut buf = [0u8; 8192];
                let head_end = loop {
                    if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&request[..head_end]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .and_then(|n| n.trim().parse().ok())
                    .unwrap_or(0);
                while request.len() < head_end + length {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let mut sent: Value =
                    serde_json::from_slice(&request[head_end..]).unwrap_or(Value::Null);
                sent["authorization"] = json!(
                    head.lines().find_map(|l| l.strip_prefix("authorization: ")).unwrap_or("")
                );
                let reply = body.unwrap_or_else(|| {
                    answer(sent["query"].as_str().unwrap_or(""), &sent["variables"])
                });
                log.lock().unwrap().push(sent);
                let response = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    FakeGithub { url, seen }
}

fn settings(gh: &FakeGithub) -> GithubSettings {
    GithubSettings {
        api_url: gh.url.clone(),
        owner: "ColinTenaguillo".into(),
        number: 12,
        token: "gho_test".into(),
        status_field: "Status".into(),
    }
}

fn provider(gh: &FakeGithub) -> GithubProvider {
    GithubProvider::new(settings(gh))
}

async fn loaded(gh: &FakeGithub) -> (GithubProvider, Vec<Issue>) {
    let p = provider(gh);
    let board = p.boards().await.unwrap().remove(0).id;
    let issues = p.board_issues(&board, None, None).await.unwrap().items;
    (p, issues)
}

#[tokio::test]
async fn the_project_is_a_board_and_its_status_options_are_columns() {
    let gh = fake_github(200, None).await;
    let p = provider(&gh);
    let boards = p.boards().await.unwrap();
    assert_eq!((boards[0].id.as_str(), boards[0].name.as_str()), ("PVT_1", "kolum roadmap"));
    let board = p.board(&boards[0].id).await.unwrap();
    let names: Vec<&str> = board.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["No Status", "Todo", "In Progress", "Done"]);
    assert_eq!(board.columns[2].statuses, [StatusId::new("o_prog")]);
    assert!(p.board(&BoardId::new("other")).await.is_err());
    // The project itself, which numbers no issue: its cards are numbered
    // in their repositories, even one named as its owner is.
    let project = board.project.as_ref().map(|p| p.key.as_str());
    assert_eq!(project, Some("ColinTenaguillo/12"));
    assert_eq!(boards[0].project, board.project);
    let seen = gh.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "the project is read once");
    assert_eq!(seen[0]["authorization"], "bearer gho_test");
    assert_eq!(seen[0]["variables"], json!({ "owner": "ColinTenaguillo", "number": 12 }));
}

#[tokio::test]
async fn items_become_issues_with_their_project_fields() {
    let gh = fake_github(200, None).await;
    let p = provider(&gh);
    let page = p.board_issues(&BoardId::new("PVT_1"), None, None).await.unwrap();
    assert_eq!(page.next, Some(PageToken("Y3Vyc29yOjM=".into())));
    let [issue, pr, draft] = &page.items[..] else { panic!("{:?}", page.items) };
    let in_repo = (issue.key.as_str(), issue.key.project());
    assert_eq!(in_repo, ("kolum#42", Some("kolum")), "its repository");
    assert_eq!(issue.id.as_str(), "PVTI_aaa111", "the project item, which the fields belong to");
    assert_eq!(
        (issue.status.name.as_str(), issue.status.category),
        ("In Progress", StatusCategory::Doing)
    );
    assert_eq!(issue.kind.kind, IssueKind::Bug, "labelled bug");
    let p1 = Priority { rank: 1, name: "P1".into() };
    assert_eq!(issue.priority, Some(p1), "its name, ranked by its option's place");
    assert_eq!(issue.estimate, Some(Estimate::Points(3.0)));
    assert_eq!(issue.sprint.as_ref().unwrap().name, "Iteration 4");
    assert_eq!(issue.assignee.as_ref().unwrap().display_name, "Colin Tenaguillo");
    assert_eq!(issue.reporter.as_ref().unwrap().display_name, "anasilva", "no name: the login");
    let parent = &issue.parent.as_ref().unwrap().key;
    assert_eq!((parent.as_str(), parent.project()), ("kolum#10", Some("kolum")));
    assert_eq!(issue.description_or_empty().plain_text(), "It takes 2 s.\non Jira\nwith 2k issues");
    assert_eq!(issue.fields[0].name, "Team");
    assert_eq!(pr.kind.name, "Pull request");
    assert_eq!((draft.key.as_str(), draft.key.project()), ("draft-ccc333", None), "no repository");
    assert_eq!((draft.status.name.as_str(), draft.kind.name.as_str()), ("No Status", "Draft"));
    let watched = [issue.watched, pr.watched, draft.watched];
    assert_eq!(watched, [Some(true), Some(false), None], "a draft has no subscription");
}

/// Ignoring an issue is not watching it; a search hit, not asked, does not
/// say.
#[test]
fn an_issue_is_watched_when_subscribed_to() {
    let mut page: Value = serde_json::from_str(fixture!("item.json")).unwrap();
    let mut watched = |state: Value| {
        page["data"]["node"]["content"]["viewerSubscription"] = state;
        item_of(&page["data"]["node"], "Status", &HashMap::new()).unwrap().issue.watched
    };
    assert_eq!(watched(json!("SUBSCRIBED")), Some(true));
    assert_eq!(watched(json!("UNSUBSCRIBED")), Some(false));
    assert_eq!(watched(json!("IGNORED")), Some(false));
    assert_eq!(watched(Value::Null), None);
    assert!(queries::item().matches("viewerSubscription").count() == 2, "issue and pull request");
}

/// Each option of the project's Priority field, read once with the
/// project, ranks as the domain ranks a list: by its meaning (a field of
/// three shows Low as low, listed either way), else by its place.
#[test]
fn priority_options_rank_by_meaning_else_by_place() {
    let field = |names: &[&str]| {
        let options: Vec<Value> =
            names.iter().map(|n| json!({ "id": format!("o_{n}"), "name": n })).collect();
        vec![
            json!({ "id": "PVTSSF_status", "name": "Status", "options": [] }),
            json!({ "id": "PVTSSF_prio", "name": "priority", "options": options }),
        ]
    };
    let rank = |names: &[&str], option: &str| priority_ranks(&field(names))[option].rank;
    assert_eq!((rank(&["P0", "P1", "P2"], "o_P0"), rank(&["P0", "P1", "P2"], "o_P2")), (0, 2));
    assert_eq!(rank(&["High", "Medium", "Low"], "o_Low"), 3, "Low is low");
    assert_eq!(rank(&["Low", "Medium", "High"], "o_Low"), 3, "listed the other way");
    assert_eq!(rank(&["Now", "Soon", "Later"], "o_Later"), 4, "its own: by place");
    assert_eq!(priority_ranks(&field(&["Now"]))["o_Now"].name, "Now");
}

/// An option the project did not list when read (added since) ranks by
/// what its name means, else mid-way; never at the very bottom.
#[test]
fn an_unlisted_priority_option_ranks_by_its_name() {
    let p0 = Priority { rank: 0, name: "P0".into() };
    let ranks = HashMap::from([("p0".to_string(), p0.clone())]);
    assert_eq!(priority(&ranks, "p0", "P0"), p0);
    assert_eq!(priority(&ranks, "new", "P3").rank, 3);
    assert_eq!(priority(&ranks, "new", "Soon").rank, 2);
}

#[test]
fn an_item_does_not_ask_for_its_fields_options() {
    assert!(!queries::items().contains("options"), "read once, with the project");
}

#[tokio::test]
async fn an_issue_reads_again_by_its_item_and_its_comments_by_its_content() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let key = IssueKey::parse("kolum#42");
    assert_eq!(p.issue(&key).await.unwrap().title, "Picker opens slowly");
    let comments = p.comments(&key).await.unwrap();
    assert_eq!(comments[0].body.plain_text(), "Seen with --release too.");
    assert_eq!(comments[1].author.display_name, "ghost", "a deleted account");
    assert!(p.comments(&IssueKey::parse("draft-ccc333")).await.unwrap().is_empty());
    assert!(p.activity(&key).await.unwrap().is_empty());
    assert!(comments[0].thread.is_none(), "an issue comment opens no thread");
    assert_eq!(comments[0].source.as_deref(), Some("Seen with `--release` too."), "as written");
    // An author is named by the id `me` has, not by the login.
    assert_eq!(comments[0].author.id.as_str(), "U_ana");
    assert!(queries::COMMENTS.matches("... on User { id").count() >= 4, "every author asks its id");
    // A review's text is a lone comment, an empty one none. A review
    // thread is its first comment, the others its replies, a reply not
    // sent yet left out; one whose first comment is unreadable or gone is
    // none.
    let said: Vec<_> = comments.iter().map(|c| c.body.plain_text()).collect();
    assert_eq!(
        said,
        ["Seen with --release too.", "+1", "Please split this PR", "Why clone here?", "Typo"]
    );
    assert!(comments[2].thread.is_none());
    let thread = comments[3].thread.as_ref().unwrap();
    assert_eq!((thread.on.as_deref(), thread.resolved), (Some("src/picker.rs:12"), true));
    let replies: Vec<_> = thread.replies.iter().map(|r| r.body.plain_text()).collect();
    assert_eq!(replies, ["To keep the borrow short."]);
    assert!(thread.replies[0].thread.is_none());
    let outdated = comments[4].thread.as_ref().unwrap();
    assert_eq!(outdated.on.as_deref(), Some("README.md:3"), "the line it was on");
    assert!(matches!(p.issue(&IssueKey::parse("kolum#999")).await, Err(DomainError::NotFound(_))));
    let seen = gh.seen.lock().unwrap();
    assert!(seen.iter().any(|r| r["variables"]["id"] == "PVTI_aaa111"));
    assert!(seen.iter().any(|r| r["variables"]["id"] == "I_42"));
}

/// An issue points at the pull requests that close it, merged, open or
/// closed, asked of its content; a draft at none.
#[tokio::test]
async fn an_issue_points_at_the_pull_requests_that_close_it() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let links = p.external_links(&IssueKey::parse("kolum#42")).await.unwrap();
    let pr = |title: &str, n, state: &str| ExternalLink {
        url: format!("https://github.com/acme/kolum/pull/{n}"),
        title: title.into(),
        kind: ExternalKind::PullRequest,
        state: Some(state.into()),
        source: Some("GitHub".into()),
    };
    assert_eq!(
        links,
        [
            pr("Open the picker before its items are read", 43, "merged"),
            pr("Cache the picker's items", 44, "closed"),
        ]
    );
    let seen = gh.seen.lock().unwrap().clone();
    let asked = seen.iter().find(|r| r["query"].as_str().unwrap().contains("closedBy")).unwrap();
    assert_eq!(asked["variables"]["id"], "I_42");
    assert!(p.external_links(&IssueKey::parse("draft-ccc333")).await.unwrap().is_empty());
}

#[tokio::test]
async fn writes_are_the_mutations_github_expects() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let key = IssueKey::parse("kolum#42");
    let ts = p.transitions(&key).await.unwrap();
    assert_eq!(
        ts.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["Todo", "Done"],
        "not the current one"
    );
    p.transition(&key, &ts[1].id).await.unwrap();
    p.assign(&key, Some(&UserId::new("U_ana"))).await.unwrap();
    let posted = p.comment(&key, RichText::from_markdown("Looks **good**")).await.unwrap();
    assert_eq!(posted.body.plain_text(), "Looks good");
    p.update(&key, IssueUpdate { title: Some("Faster picker".into()), ..Default::default() })
        .await
        .unwrap();
    p.update(
        &IssueKey::parse("draft-ccc333"),
        IssueUpdate { description: Some(RichText::from_markdown("x")), ..Default::default() },
    )
    .await
    .unwrap();
    let pr = IssueUpdate { title: Some("Faster".into()), ..Default::default() };
    p.update(&IssueKey::parse("kolum#43"), pr).await.unwrap();
    let refused = p.update(&key, IssueUpdate { labels: Some(vec![]), ..Default::default() }).await;
    assert_eq!(refused, Err(DomainError::Unsupported(Capability::CustomFields)));
    let id = FieldId::new("Notes");
    let notes = FieldEdit { id: id.clone(), provider_id: id, name: None, value: None };
    let rich = IssueUpdate { fields: vec![notes], ..Default::default() };
    let refused = p.update(&key, rich).await;
    assert_eq!(refused, Err(DomainError::Unsupported(Capability::CustomFields)), "rich fields");
    assert_eq!(
        p.assign(&IssueKey::parse("draft-ccc333"), None).await,
        Err(DomainError::Unsupported(Capability::Write))
    );

    let seen = gh.seen.lock().unwrap();
    let mutations: Vec<&Value> =
        seen.iter().filter(|r| r["query"].as_str().unwrap().starts_with("mutation")).collect();
    let vars = |i: usize| mutations[i]["variables"].clone();
    assert!(mutations[0]["query"].as_str().unwrap().contains("updateProjectV2ItemFieldValue"));
    assert_eq!(
        vars(0),
        json!({ "project": "PVT_1", "item": "PVTI_aaa111", "field": "PVTSSF_status", "option": "o_done" })
    );
    assert!(
        mutations[1]["query"].as_str().unwrap().contains("removeAssignees"),
        "the old assignee goes first"
    );
    assert_eq!(vars(1), json!({ "id": "I_42", "users": ["U_colin"] }));
    assert_eq!(vars(2), json!({ "id": "I_42", "users": ["U_ana"] }));
    assert_eq!(vars(3), json!({ "id": "I_42", "body": "Looks **good**\n" }));
    assert!(mutations[4]["query"].as_str().unwrap().contains("updateIssue"));
    assert_eq!(vars(4), json!({ "id": "I_42", "title": "Faster picker", "body": null }));
    assert!(mutations[5]["query"].as_str().unwrap().contains("updateProjectV2DraftIssue"));
    assert!(mutations[6]["query"].as_str().unwrap().contains("updatePullRequest"));
}

/// Each kind of comment has its own mutation: an issue's or a PR's own,
/// a line comment of a review, a review's text; the kind is asked of
/// GitHub, an id does not always say it. The Markdown goes as written.
#[tokio::test]
async fn a_comment_is_edited_by_the_mutation_of_its_kind() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let key = IssueKey::parse("kolum#42");
    let body = "Seen with `--release` **too**.\n<details>log</details>\n- [ ] retry";
    let edited = p.edit_comment(&key, "IC_1", body).await.unwrap();
    assert_eq!(
        (edited.id.as_str(), edited.body.plain_text()),
        ("IC_1", "Seen with --release too.".into())
    );
    p.edit_comment(&key, "MDI0OlB1bGxSZXF1ZXN0UmV2aWV3Q29tbWVudDE=", body).await.unwrap();
    p.edit_comment(&key, "review", body).await.unwrap();
    let seen = gh.seen.lock().unwrap();
    let edits: Vec<_> =
        seen.iter().filter(|r| r["query"].as_str().unwrap().contains("edited:")).collect();
    let mutation = |i: usize| edits[i]["query"].as_str().unwrap().to_string();
    assert!(mutation(0).contains("updateIssueComment(input: { id: $id, body: $body })"));
    assert!(
        mutation(1)
            .contains("updatePullRequestReviewComment(input: { pullRequestReviewCommentId: $id")
    );
    assert!(mutation(2).contains("updatePullRequestReview(input: { pullRequestReviewId: $id"));
    assert_eq!(edits[0]["variables"], json!({ "id": "IC_1", "body": body }));
}

#[tokio::test]
async fn a_search_hit_off_the_board_cannot_be_moved_or_ranked() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    p.search(&Query::Filter(Filter::default()), None).await.unwrap();
    let (off, on) = (IssueKey::parse("kolum#50"), IssueKey::parse("kolum#42"));
    let not_in_project = Err(DomainError::NotFound("kolum#50 is not in the project".into()));
    assert_eq!(p.transition(&off, &TransitionId::new("o_done")).await, not_in_project);
    assert_eq!(p.rank(&off, &Rank::After(on.clone())).await, not_in_project);
    assert_eq!(p.rank(&on, &Rank::Before(off)).await, not_in_project);
}

/// An issue kolum does not know is refused before GitHub is asked, so a
/// network failure cannot hide why.
#[tokio::test]
async fn an_unknown_issue_takes_no_transition_even_when_github_is_down() {
    let down = fake_github(502, Some("<html>")).await;
    let (p, key) = (provider(&down), IssueKey::parse("kolum#42"));
    let moved = p.transition(&key, &TransitionId::new("o_done")).await;
    assert!(matches!(moved, Err(DomainError::NotFound(_))), "{moved:?}");
    assert!(down.seen.lock().unwrap().is_empty(), "no request");
}

#[tokio::test]
async fn a_project_without_the_status_field_takes_no_transition() {
    let gh = fake_github(200, None).await;
    let p = GithubProvider::new(GithubSettings { status_field: "Stage".into(), ..settings(&gh) });
    let board = p.boards().await.unwrap().remove(0).id;
    p.board_issues(&board, None, None).await.unwrap();
    assert_eq!(
        p.transition(&IssueKey::parse("kolum#42"), &TransitionId::new("o_done")).await,
        Err(DomainError::NotFound("a `Stage` field".into()))
    );
}

#[test]
fn graphql_errors_are_typed_by_their_type() {
    let error = |kind: &str| {
        let body = format!(r#"{{"errors":[{{"type":"{kind}","message":"m"}}]}}"#);
        graphql_result(200, body.as_bytes())
    };
    assert_eq!(error("NOT_FOUND"), Err(DomainError::NotFound("m".into())));
    assert_eq!(error("FORBIDDEN"), Err(DomainError::Unauthorized("m".into())));
    assert_eq!(error("RATE_LIMITED"), Err(DomainError::RateLimited { retry_after_secs: None }));
    assert_eq!(error("SOMETHING"), Err(DomainError::Transport("m".into())));
    let bare = graphql_result(200, br#"{"errors":[{}]}"#);
    assert_eq!(bare, Err(DomainError::Transport("GraphQL error".into())));
    let forbidden = graphql_result(403, br#"{"message":"Resource not accessible"}"#);
    assert_eq!(forbidden, Err(DomainError::Transport("HTTP 403: Resource not accessible".into())));
}

#[test]
fn a_partial_answer_with_data_is_the_data() {
    let partial = br#"{"data":{"user":{"id":"U"}},"errors":[{"type":"NOT_FOUND","message":"m"}]}"#;
    assert_eq!(graphql_result(200, partial), Ok(json!({"user": {"id": "U"}})));
}

#[test]
fn a_drafts_key_is_the_end_of_its_id() {
    assert_eq!(draft_key("PVTI_aaa111ccc333").as_str(), "draft-ccc333");
    assert_eq!(draft_key("abc").as_str(), "draft-abc", "a short id whole");
}

#[test]
fn moving_before_an_item_the_order_does_not_hold_is_not_found() {
    let order = ["a".to_string(), "b".to_string()];
    assert_eq!(item_before(&order, "b", "x"), Ok(Some("a".into())));
    assert_eq!(item_before(&order, "c", "x"), Err(DomainError::NotFound("c".into())));
}

#[tokio::test]
async fn creating_and_cloning_add_a_draft_to_the_project() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let clone = p.clone_issue(&IssueKey::parse("kolum#42")).await.unwrap();
    assert_eq!(clone.key.as_str(), "draft-new999");
    assert_eq!(clone.title, "CLONE - Picker opens slowly");
    let seen = gh.seen.lock().unwrap();
    let add = seen
        .iter()
        .find(|r| r["query"].as_str().unwrap().contains("addProjectV2DraftIssue"))
        .unwrap();
    assert_eq!(add["variables"]["project"], "PVT_1");
    assert_eq!(add["variables"]["title"], "CLONE - Picker opens slowly");
}

/// A new draft is the item GitHub adds, read back; no item, or one that
/// cannot be read, is an error, not a card.
#[tokio::test]
async fn creating_reads_the_new_item_back_or_says_why_not() {
    let gh = fake_github(200, None).await;
    let p = provider(&gh);
    let new = |title: &str| NewIssue {
        project: "ColinTenaguillo".into(),
        kind: IssueType { name: "Draft".into(), kind: IssueKind::Task },
        title: title.into(),
        description: RichText::from_markdown("Body"),
        parent: None,
    };
    let created = p.create(new("Write the docs")).await.unwrap();
    assert_eq!(created.key.as_str(), "draft-new999");
    p.issue(&created.key).await.unwrap();
    for (title, why) in [("No item", "GitHub created no item"), ("Gone", "an unreadable new item")]
    {
        let refused = p.create(new(title)).await;
        assert!(matches!(&refused, Err(DomainError::Transport(m)) if m == why), "{refused:?}");
    }
}

#[tokio::test]
async fn search_runs_inside_the_project_and_keeps_what_the_board_knows() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let mine = Query::Filter(Filter {
        assignees: vec![UserSel::Me],
        text: Some("picker".into()),
        ..Default::default()
    });
    let page = p.search(&mine, None).await.unwrap();
    assert_eq!(page.next, None, "the last page, though it names its end");
    let hits = page.items;
    assert_eq!(hits[0].status.name, "In Progress", "on the board: the board's status");
    assert_eq!(
        (hits[1].key.as_str(), hits[1].status.name.as_str()),
        ("kolum#50", "Closed"),
        "not on it: open or closed"
    );
    assert_eq!(
        p.issue(&IssueKey::parse("kolum#50")).await.unwrap().title,
        "Crash on empty board",
        "remembered to open"
    );
    let seen = gh.seen.lock().unwrap();
    let search =
        seen.iter().find(|r| r["query"].as_str().unwrap().contains("type: ISSUE")).unwrap();
    assert_eq!(search["variables"]["q"], "project:ColinTenaguillo/12 picker assignee:@me");
}

#[test]
fn the_neutral_query_in_github_search_syntax() {
    let q = |f: Filter| search_query(&Query::Filter(f), "octo", 5);
    assert_eq!(q(Filter::default()), "project:octo/5");
    let f = Filter {
        assignees: vec![UserSel::Named("ana".into())],
        labels: vec!["good first issue".into()],
        types: vec!["pr".into(), "bug".into()],
        statuses: vec!["Done".into()],
        ..Default::default()
    };
    assert_eq!(
        q(f),
        "project:octo/5 assignee:ana label:\"good first issue\" is:pr label:bug is:closed"
    );
    assert_eq!(
        search_query(&Query::Native("repo:a/b is:open".into()), "octo", 5),
        "repo:a/b is:open"
    );
    let several = Filter { assignees: vec![UserSel::Me, UserSel::Nobody], ..Default::default() };
    assert_eq!(q(several), "project:octo/5 (assignee:@me OR no:assignee)");
}

#[tokio::test]
async fn me_and_users() {
    let gh = fake_github(200, None).await;
    let p = provider(&gh);
    assert_eq!(p.me().await.unwrap().id.as_str(), "U_colin");
    let users = p.find_users("ana").await.unwrap();
    assert_eq!(users.len(), 1, "an empty node is skipped");
    assert!(
        p.capabilities().supports(Capability::Write)
            && !p.capabilities().supports(Capability::Activity)
    );
}

#[tokio::test]
async fn errors_are_typed() {
    let unauthorized = fake_github(401, Some(r#"{"message":"Bad credentials"}"#)).await;
    assert_eq!(
        provider(&unauthorized).me().await,
        Err(DomainError::Unauthorized("Bad credentials".into()))
    );
    let limited = fake_github(403, Some(r#"{"message":"API rate limit exceeded"}"#)).await;
    assert_eq!(
        provider(&limited).me().await,
        Err(DomainError::RateLimited { retry_after_secs: None })
    );
    let scopes = fake_github(
        200,
        Some(r#"{"data":null,"errors":[{"type":"INSUFFICIENT_SCOPES","message":"needs read:project"}]}"#),
    )
    .await;
    assert_eq!(
        provider(&scopes).boards().await,
        Err(DomainError::Unauthorized("needs read:project".into()))
    );
    let missing = fake_github(200, Some(r#"{"data":{"user":null,"organization":null}}"#)).await;
    assert!(
        matches!(provider(&missing).boards().await, Err(DomainError::NotFound(m)) if m.contains("ColinTenaguillo/12"))
    );
    let broken = fake_github(502, Some("<html>")).await;
    assert!(
        matches!(provider(&broken).me().await, Err(DomainError::Transport(m)) if m.starts_with("HTTP 502"))
    );
}

#[tokio::test]
async fn avatars_are_fetched_without_the_token() {
    let gh = fake_github(200, Some("PNGBYTES")).await;
    let p = provider(&gh);
    assert_eq!(p.image(&gh.url).await.unwrap(), b"PNGBYTES");
    assert_eq!(gh.seen.lock().unwrap()[0]["authorization"], "", "public: no token");
    let missing = fake_github(404, Some("")).await;
    assert!(matches!(provider(&missing).image(&missing.url).await, Err(DomainError::NotFound(_))));
}

#[tokio::test]
async fn ranking_places_the_item_after_another_in_the_projects_order() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await; // items aaa111 (#42), bbb222 (#43), ccc333 (draft)
    let (issue, pr, draft) =
        (IssueKey::parse("kolum#42"), IssueKey::parse("kolum#43"), IssueKey::parse("draft-ccc333"));
    p.rank(&issue, &Rank::After(pr.clone())).await.unwrap();
    p.rank(&draft, &Rank::Before(pr.clone())).await.unwrap();
    p.rank(&pr, &Rank::Before(issue.clone())).await.unwrap();
    p.rank(&issue, &Rank::Before(pr.clone())).await.unwrap();
    let seen = gh.seen.lock().unwrap();
    let moves: Vec<Value> = seen
        .iter()
        .filter(|r| r["query"].as_str().unwrap().contains("updateProjectV2ItemPosition"))
        .map(|r| r["variables"].clone())
        .collect();
    assert_eq!(
        moves[0],
        json!({ "project": "PVT_1", "item": "PVTI_aaa111", "after": "PVTI_bbb222" })
    );
    assert_eq!(moves[1]["after"], "PVTI_aaa111", "before #43 is after the one before it");
    assert_eq!(moves[2]["after"], Value::Null, "before the first is first");
    assert_eq!(moves[3]["after"], Value::Null, "before #43, skipping itself: first");
}

#[tokio::test]
async fn a_sync_drops_an_item_the_project_no_longer_holds() {
    let gh = fake_github(200, None).await;
    let p = provider(&gh);
    let fresh = kolum_app::load_board(&p, None).await.unwrap();
    let mut cached = fresh.clone();
    let mut gone = cached.issues[0].clone();
    gone.key = IssueKey::parse("python-language-server#199");
    cached.issues.insert(0, gone);
    let synced = kolum_app::sync_board(&p, cached, OffsetDateTime::now_utc()).await.unwrap();
    assert_eq!(synced, fresh, "the cards and their order are the project's");
}

#[test]
fn a_parent_with_no_number_is_no_parent() {
    let content = |parent: Value| {
        json!({ "__typename": "Issue", "id": "I_1", "number": 3, "title": "t",
                "repository": { "name": "loki" }, "createdAt": "2026-01-01T00:00:00Z",
                "parent": parent })
    };
    let numbered =
        content(json!({ "number": 9, "title": "Epic", "repository": { "name": "tempo" } }));
    let issue = issue_of(&numbered, &[], None, "Status", &HashMap::new()).unwrap().issue;
    assert_eq!(issue.parent.map(|p| p.key.to_string()).as_deref(), Some("tempo#9"));
    let unnumbered = content(json!({ "title": "Epic", "repository": { "name": "tempo" } }));
    assert_eq!(
        issue_of(&unnumbered, &[], None, "Status", &HashMap::new()).unwrap().issue.parent,
        None
    );
}

/// Every kind of content and of field value an item can hold, read as the
/// domain has it: the type by kind and label, the status from the item's
/// Status value or, for a search hit, from open or closed; options,
/// numbers and iterations by the field they belong to.
#[test]
fn an_items_content_and_values_read_in_every_shape() {
    let content = |kind: &str, state: &str, labels: &[&str]| {
        json!({ "__typename": kind, "id": "C_1", "number": 7, "title": "t", "state": state,
                "repository": { "name": "loki" }, "createdAt": "2026-01-01T00:00:00Z",
                "labels": { "nodes": labels.iter().map(|l| json!({ "name": l })).collect::<Vec<_>>() } })
    };
    let read = |c: &Value, fields: &[Value], item: Option<&str>| {
        let ranks = HashMap::from([("p0".to_string(), Priority { rank: 0, name: "P0".into() })]);
        issue_of(c, fields, item, "Status", &ranks).unwrap().issue
    };
    let typed = |c: Value| read(&c, &[], None).kind.name;
    assert_eq!(typed(content("PullRequest", "OPEN", &[])), "Pull request");
    assert_eq!(typed(content("DraftIssue", "OPEN", &[])), "Draft");
    assert_eq!(typed(content("Issue", "OPEN", &["Bug: UI"])), "Bug");
    assert_eq!(typed(content("Issue", "OPEN", &["docs"])), "Issue");
    let status = |state: &str, item| read(&content("Issue", state, &[]), &[], item).status.name;
    assert_eq!(
        [
            status("CLOSED", None),
            status("MERGED", None),
            status("OPEN", None),
            status("OPEN", Some("I"))
        ],
        ["Closed", "Closed", "Open", "No Status"]
    );
    let field = |name: &str| json!({ "name": name });
    let values = [
        json!({ "name": "Doing", "optionId": "o_doing", "field": field("Status") }),
        json!({ "name": "P0", "optionId": "p0", "field": field("Priority") }),
        json!({ "name": "Core", "optionId": "o_core", "field": field("Team") }),
        json!({ "number": 5.0, "field": field("Size") }),
        json!({ "number": 2.0, "field": field("Effort") }),
        json!({ "title": "Iteration 2", "iterationId": "it2", "field": field("Iteration") }),
        json!({ "text": "free text", "field": field("Notes") }),
    ];
    let issue = read(&content("Issue", "OPEN", &[]), &values, Some("I"));
    assert_eq!(
        (issue.status.name.as_str(), issue.status.category),
        ("Doing", StatusCategory::Doing)
    );
    assert_eq!(issue.priority, Some(Priority { rank: 0, name: "P0".into() }));
    assert_eq!(issue.estimate, Some(Estimate::Points(5.0)), "Size is an estimate");
    assert_eq!(issue.sprint, Some(Sprint { id: "it2".into(), name: "Iteration 2".into() }));
    let custom: Vec<(&str, &FieldValue)> =
        issue.fields.iter().map(|f| (f.name.as_str(), &f.value)).collect();
    assert_eq!(
        custom,
        [("Team", &FieldValue::Text("Core".into())), ("Effort", &FieldValue::Number(2.0))]
    );
}

#[tokio::test]
async fn a_github_issue_has_no_field_layout_to_keep() {
    let gh = fake_github(200, None).await;
    let (p, issues) = loaded(&gh).await;
    let layout = p.field_layout(&issues[0].key).await;
    assert!(matches!(layout, Err(DomainError::Unsupported(_))), "{layout:?}");
}

/// A link to an issue or a pull request on the site of the API, as
/// `repo#12`; any other is none of its.
#[test]
fn a_link_to_this_site_names_its_issue() {
    let at = |api: &str, url: &str| issue_at(api, url).map(|k| k.to_string());
    let api = "https://api.github.com/graphql";
    assert_eq!(at(api, "https://github.com/acme/web/issues/42"), Some("web#42".into()));
    assert_eq!(at(api, "https://github.com/acme/web/pull/7/files"), Some("web#7".into()));
    assert_eq!(
        at(api, "https://github.com/acme/web/issues/42#issuecomment-1"),
        Some("web#42".into())
    );
    assert_eq!(at(api, "https://github.com/acme/web/discussions/3"), None);
    let pane = "https://github.com/orgs/acme/projects/2?pane=issue&itemId=9&issue=acme%7Cweb%7C42";
    assert_eq!(at(api, pane), Some("web#42".into()), "open in the project's side pane");
    assert_eq!(at(api, "https://github.com/orgs/acme/projects/2?issue=web%7C42"), None);
    assert_eq!(at(api, "https://github.com/orgs/acme/projects/2"), None);
    assert_eq!(at(api, "https://github.com/acme/web/issues/x"), None);
    assert_eq!(at(api, "https://gitlab.com/acme/web/issues/42"), None, "another site");
    let ghe = "https://git.acme.io/api/graphql";
    assert_eq!(at(ghe, "https://git.acme.io/acme/web/issues/4"), Some("web#4".into()));
    assert_eq!(at(ghe, "https://github.com/acme/web/issues/4"), None);
}

#[tokio::test]
async fn the_provider_reads_links_to_its_own_site() {
    let gh = fake_github(200, None).await;
    let api_url = "https://api.github.com/graphql".into();
    let p = GithubProvider::new(GithubSettings { api_url, ..settings(&gh) });
    let link = "https://github.com/acme/web/pull/9";
    assert_eq!(p.issue_at(link), Some(IssueKey::parse("web#9")));
}

#[tokio::test]
async fn actions_are_read_in_one_request_by_content_and_item() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    assert!(p.capabilities().supports(Capability::Actions));
    let open = p.actions(&IssueKey::parse("kolum#42")).await.unwrap();
    assert_eq!((open.len(), &open[0]), (8, &IssueAction::Watch));
    p.search(&Query::Filter(Filter::default()), None).await.unwrap();
    p.actions(&IssueKey::parse("kolum#50")).await.unwrap();
    let seen = gh.seen.lock().unwrap().clone();
    let asked = seen.iter().filter(|r| r["query"].as_str().unwrap().contains("viewerCanClose"));
    let ids: Vec<&Value> = asked.map(|r| &r["variables"]["ids"]).collect();
    assert_eq!(ids, [&json!(["I_42", "PVTI_aaa111"]), &json!(["I_50"])], "a hit off the board");
}

/// One deleted elsewhere is not found, rather than open to nothing.
#[tokio::test]
async fn an_issue_github_no_longer_has_has_no_actions() {
    let gh = fake_github(200, None).await;
    let key = IssueKey::parse("kolum#42");
    let gone = r#"{"data":{"nodes":[null,null]},"errors":[{"type":"NOT_FOUND","message":"x"}]}"#;
    let gone = knowing(&loaded(&gh).await.0, &key, &fake_github(200, Some(gone)).await);
    assert_eq!(gone.actions(&key).await, Err(DomainError::NotFound("kolum#42".into())));
}

/// A provider on `gh` that knows `key` as `p` does.
fn knowing(p: &GithubProvider, key: &IssueKey, gh: &FakeGithub) -> GithubProvider {
    let other = provider(gh);
    other.remember(&[p.known(key).unwrap()]);
    other
}

#[tokio::test]
async fn each_action_sends_its_mutation() {
    use IssueAction::*;
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let read = gh.seen.lock().unwrap().len();
    let close = |reason| Close(Some(reason));
    let (archive, delete) = (Archive { subtasks: vec![] }, Delete { subtasks: vec![] });
    let project = |item: &str| json!({ "projectId": "PVT_1", "itemId": item });
    let (issue, pull) = (json!({ "issueId": "I_42" }), json!({ "pullRequestId": "PR_43" }));
    let state = |state: &str| json!({ "subscribableId": "I_42", "state": state });
    let thumb = json!({ "subjectId": "I_42", "content": "THUMBS_UP" });
    let reason = |reason: &str| json!({ "issueId": "I_42", "stateReason": reason });
    let lock = json!({ "lockableId": "I_42" });
    let cases = [
        ("kolum#42", Watch, "updateSubscription", state("SUBSCRIBED")),
        ("kolum#42", Unwatch, "updateSubscription", state("UNSUBSCRIBED")),
        ("kolum#42", Vote, "addReaction", thumb.clone()),
        ("kolum#42", Unvote, "removeReaction", thumb),
        ("kolum#42", close(CloseReason::Completed), "closeIssue", reason("COMPLETED")),
        ("kolum#42", close(CloseReason::NotPlanned), "closeIssue", reason("NOT_PLANNED")),
        ("kolum#43", Close(None), "closePullRequest", pull.clone()),
        ("kolum#42", Reopen, "reopenIssue", issue.clone()),
        ("kolum#43", Reopen, "reopenPullRequest", pull),
        ("kolum#42", Lock, "lockLockable", lock.clone()),
        ("kolum#42", Unlock, "unlockLockable", lock),
        ("kolum#42", Pin, "pinIssue", issue.clone()),
        ("kolum#42", Unpin, "unpinIssue", issue.clone()),
        ("kolum#42", archive, "archiveProjectV2Item", project("PVTI_aaa111")),
        ("kolum#42", Unarchive, "unarchiveProjectV2Item", project("PVTI_aaa111")),
        ("kolum#42", delete.clone(), "deleteIssue", issue),
        ("draft-ccc333", delete, "deleteProjectV2Item", project("PVTI_ccc333")),
    ];
    for (key, action, ..) in &cases {
        p.act(&IssueKey::parse(*key), action).await.unwrap();
    }
    let seen = gh.seen.lock().unwrap()[read..].to_vec();
    assert_eq!(seen.len(), cases.len(), "one request each");
    for (sent, (_, action, mutation, input)) in seen.iter().zip(cases) {
        assert_eq!(sent["variables"], json!({ "input": input }), "{action:?}");
        let query = sent["query"].as_str().unwrap();
        assert!(query.contains(&format!(" {mutation}(input: $input)")), "{action:?}: {query}");
    }
    let pin = "mutation($input: PinIssueInput!) { pinIssue(input: $input) { clientMutationId } }";
    assert_eq!(seen[11]["query"], pin);
}

#[tokio::test]
async fn off_the_board_there_is_no_item_to_archive() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    p.search(&Query::Filter(Filter::default()), None).await.unwrap();
    let asked = gh.seen.lock().unwrap().len();
    let refused = p.act(&IssueKey::parse("kolum#50"), &IssueAction::Unarchive).await;
    assert_eq!(refused, Err(DomainError::NotFound("kolum#50 is not in the project".into())));
    assert_eq!(gh.seen.lock().unwrap().len(), asked, "nothing sent");
}

#[tokio::test]
async fn a_mutation_github_refuses_is_an_error() {
    let gh = fake_github(200, None).await;
    let key = IssueKey::parse("kolum#42");
    let refusal = r#"{"data":{"pinIssue":null},"errors":[{"message":"Maximum 3 pinned issues"}]}"#;
    let p = knowing(&loaded(&gh).await.0, &key, &fake_github(200, Some(refusal)).await);
    let refused = Err(DomainError::Transport("Maximum 3 pinned issues".into()));
    assert_eq!(p.act(&key, &IssueAction::Pin).await, refused);
    assert_eq!(p.act(&key, &IssueAction::Delete { subtasks: vec![] }).await, refused);
    assert!(p.known(&key).is_ok(), "still there");
}

/// GitHub places an item after another: one that left the project cannot
/// be the one a card lands after.
#[tokio::test]
async fn a_card_is_not_ranked_next_to_one_that_left() {
    let subtasks = vec![];
    for left in [
        IssueAction::Delete { subtasks: subtasks.clone() },
        IssueAction::Archive { subtasks: subtasks.clone() },
    ] {
        let gh = fake_github(200, None).await;
        let (p, _) = loaded(&gh).await; // items aaa111 (#42), bbb222 (#43), ccc333 (draft)
        p.act(&IssueKey::parse("kolum#42"), &left).await.unwrap();
        let second = Rank::Before(IssueKey::parse("kolum#43"));
        p.rank(&IssueKey::parse("draft-ccc333"), &second).await.unwrap();
        let moved = gh.seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(moved["variables"]["item"], "PVTI_ccc333");
        assert_eq!(moved["variables"]["after"], Value::Null, "{left:?}");
    }
}

#[tokio::test]
async fn a_deleted_issue_is_known_no_more() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let (gone, kept) = (IssueKey::parse("kolum#42"), IssueKey::parse("kolum#43"));
    p.act(&gone, &IssueAction::Delete { subtasks: vec![] }).await.unwrap();
    p.act(&kept, &IssueAction::Archive { subtasks: vec![] }).await.unwrap();
    assert!(matches!(p.issue(&gone).await, Err(DomainError::NotFound(_))));
    p.actions(&kept).await.expect("an archived one can still come back");
}

/// A key does not say the owner: `upstream/kolum#42` and `me/kolum#42` in
/// one project are both `kolum#42`, and what is done to one could land on
/// the other.
#[tokio::test]
async fn two_issues_of_one_key_take_no_action() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    let key = IssueKey::parse("kolum#42");
    let one = p.known(&key).unwrap();
    p.remember(std::slice::from_ref(&one));
    p.actions(&key).await.expect("read again, it is the same one");
    let other =
        Known { content: "I_fork_42".into(), item: Some("PVTI_fork".into()), ..one.clone() };
    // Read after the other or before it, and again alone.
    for last in [&other, &one, &one] {
        p.remember(std::slice::from_ref(last));
        let asked = gh.seen.lock().unwrap().len();
        let said =
            "two issues are kolum#42, in repositories of different owners: do it in the browser";
        let refused = Err(DomainError::Conflict(said.into()));
        assert_eq!(p.actions(&key).await.map(drop), refused);
        assert_eq!(p.act(&key, &IssueAction::Delete { subtasks: vec![] }).await, refused);
        assert_eq!(gh.seen.lock().unwrap().len(), asked, "nothing sent");
    }
    p.actions(&IssueKey::parse("kolum#43")).await.expect("the others as before");
}

/// An issue off the board is not read again whole: kolum keeps what it did
/// to it.
#[tokio::test]
async fn a_search_hit_says_whether_it_is_watched() {
    let gh = fake_github(200, None).await;
    let (p, _) = loaded(&gh).await;
    p.search(&Query::Filter(Filter::default()), None).await.unwrap();
    let off = IssueKey::parse("kolum#50");
    let watched = async || p.issue(&off).await.unwrap().watched;
    assert_eq!(watched().await, Some(false));
    p.act(&off, &IssueAction::Watch).await.unwrap();
    assert_eq!(watched().await, Some(true));
    p.act(&off, &IssueAction::Vote).await.unwrap();
    assert_eq!(watched().await, Some(true), "any other action leaves it");
    p.act(&off, &IssueAction::Unwatch).await.unwrap();
    assert_eq!(watched().await, Some(false));
    assert_eq!(queries::SEARCH.matches("viewerSubscription").count(), 2);
}
