//! The adapter against Jira Cloud's own response shapes (fixtures in
//! `tests/fixtures`), with no network: mapping on its own, then the whole
//! provider through a local HTTP server that answers with the fixtures.

use super::*;
use kolum_domain::rich_text::{Block, Inline, PanelKind};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/", $name))
    };
}

fn ctx() -> Ctx {
    let fields: Vec<FieldDto> = serde_json::from_str(fixture!("fields.json")).unwrap();
    Ctx {
        base_url: "https://acme.atlassian.net".into(),
        fields: map::detect_fields(&fields, &map::FieldIds::default()),
        names: map::custom_names(&fields),
        schemas: map::schemas(&fields),
        priorities: vec![],
    }
}

fn issues() -> Vec<Issue> {
    let page: OffsetPage = serde_json::from_str(fixture!("board_issues.json")).unwrap();
    page.issues.iter().map(|i| map::issue(i, &ctx()).unwrap()).collect()
}

/// Each field type takes its value in its own shape; `None` empties it.
#[test]
fn a_value_is_written_in_the_shape_its_field_takes() {
    use serde_json::json;
    let schema = |kind: &str, items: Option<&str>, custom: Option<&str>| dto::FieldSchemaDto {
        kind: kind.into(),
        items: items.map(String::from),
        custom: custom.map(String::from),
    };
    let rich = |t: &RichText| json!({ "adf": t.plain_text() });
    let ana = User { id: UserId::new("557058:ana"), display_name: "Ana".into(), avatar_url: None };
    let words = |w: &[&str]| FieldValue::Options(w.iter().map(|s| s.to_string()).collect());
    let date = time::macros::date!(2026 - 11 - 30);
    let cases = [
        (
            schema("option", None, None),
            Some(FieldValue::Text("Mobile".into())),
            json!({"value": "Mobile"}),
        ),
        (
            schema("array", Some("option"), None),
            Some(words(&["a", "b"])),
            json!([{"value": "a"}, {"value": "b"}]),
        ),
        (schema("array", Some("string"), None), Some(words(&["x"])), json!(["x"])),
        (
            schema("array", Some("version"), None),
            Some(words(&["3.1.0"])),
            json!([{"name": "3.1.0"}]),
        ),
        (schema("array", Some("component"), None), Some(words(&["api"])), json!([{"name": "api"}])),
        (
            schema("priority", None, None),
            Some(FieldValue::Text("High".into())),
            json!({"name": "High"}),
        ),
        (
            schema("user", None, None),
            Some(FieldValue::User(ana)),
            json!({"accountId": "557058:ana"}),
        ),
        (schema("number", None, None), Some(FieldValue::Number(3.5)), json!(3.5)),
        (
            schema("priority", None, None),
            Some(FieldValue::Priority(Priority { rank: 1, name: "High".into() })),
            json!({"name": "High"}),
        ),
        (schema("date", None, None), Some(FieldValue::Date(date)), json!("2026-11-30")),
        (
            schema("string", None, None),
            Some(FieldValue::RichText(RichText::from_markdown("hi"))),
            json!({"adf": "hi"}),
        ),
        (schema("string", None, None), Some(FieldValue::Text("x".into())), json!("x")),
        (
            schema("issuelink", None, None),
            Some(FieldValue::Text("PROJ-1".into())),
            json!({"key": "PROJ-1"}),
        ),
        (
            schema("any", None, Some("com.pyxis.greenhopper.jira:gh-epic-link")),
            Some(FieldValue::Text("PROJ-1".into())),
            json!("PROJ-1"),
        ),
        (
            schema("array", Some("json"), Some("com.pyxis.greenhopper.jira:gh-sprint")),
            Some(FieldValue::Number(42.0)),
            json!(42),
        ),
        (
            schema("array", Some("json"), Some("com.pyxis.greenhopper.jira:gh-sprint")),
            None,
            json!(null),
        ),
        (schema("array", Some("option"), None), None, json!([])),
        (schema("option", None, None), None, json!(null)),
    ];
    for (schema, value, wanted) in cases {
        let got = map::field_json(&schema, value.as_ref(), "accountId", &rich);
        assert_eq!(got, wanted, "{schema:?} {value:?}");
    }
}

/// What Jira's editmeta lets kolum set, by how each field is edited:
/// fields kolum cannot set (attachments, a date with a time) are left out.
#[test]
fn the_editable_fields_say_how_each_is_edited() {
    let meta: dto::EditMetaDto = serde_json::from_str(fixture!("editmeta.json")).unwrap();
    let fields = map::editable_fields(&meta, &ctx().fields, JiraFlavor::Cloud, &[]);
    let shown: Vec<(&str, &FieldKind, bool)> =
        fields.iter().map(|f| (f.name.as_str(), &f.kind, f.required)).collect();
    let choice = |o: &[&str], many| FieldKind::Choice {
        options: o.iter().map(|s| s.to_string()).collect(),
        many,
    };
    let ranked = |rank, name: &str| Priority { rank, name: name.into() };
    let priorities = FieldKind::Priority(vec![
        ranked(2, "Showstopper"),
        ranked(1, "High"),
        ranked(2, "Medium"),
        ranked(2, "Someday"),
    ]);
    assert_eq!(
        shown,
        [
            ("Assignee", &FieldKind::User, false),
            ("Bug report", &FieldKind::RichText, true),
            ("Deals", &choice(&["Arrow", "Cirrus"], true), false),
            ("Description", &FieldKind::RichText, false),
            ("Documentation Link", &FieldKind::Text, false),
            ("Due date", &FieldKind::Date, false),
            ("Fix versions", &choice(&["3.1.0", "3.2.0"], true), false),
            ("Labels", &FieldKind::Words, false),
            ("Parent", &FieldKind::Issue, false),
            ("Priority", &priorities, false),
            ("Reviewer", &FieldKind::User, false),
            ("Sprint", &FieldKind::Sprint, false),
            ("Story Points", &FieldKind::Number, false),
            ("Summary", &FieldKind::Text, true),
            ("Team", &choice(&["Platform", "Mobile"], false), false),
        ]
    );
    assert_eq!(fields[0].id, FieldId::new("assignee"));
    // The ones the issue holds as members go by the domain's ids; the old
    // Epic Link says the same as Parent, which Cloud writes.
    let id = |name: &str| fields.iter().find(|f| f.name == name).unwrap().id.as_str();
    assert_eq!(
        ["Summary", "Due date", "Parent", "Story Points", "Sprint"].map(id),
        [FieldId::TITLE, FieldId::DUE, FieldId::EPIC, FieldId::ESTIMATE, FieldId::SPRINT]
    );
    let by_name = |name: &str| fields.iter().find(|f| f.name == name).unwrap();
    let jira = |name: &str| by_name(name).provider_id.as_str();
    assert_eq!(
        ["Due date", "Parent", "Sprint"].map(jira),
        ["duedate", "parent", "customfield_10020"]
    );
    assert!(["Due date", "Team", "Fix versions", "Labels"].iter().all(|n| by_name(n).on_issue));
}

/// The parent goes by Parent on Cloud, by the Epic Link on Data Center;
/// by whichever of the two the issue offers when it offers only one.
#[test]
fn the_parent_is_set_by_the_field_the_issue_offers() {
    let meta: serde_json::Value = serde_json::from_str(fixture!("editmeta.json")).unwrap();
    let epic = |flavor, without: Option<&str>| {
        let mut meta = meta.clone();
        if let Some(id) = without {
            meta["fields"].as_object_mut().unwrap().remove(id);
        }
        let meta: dto::EditMetaDto = serde_json::from_value(meta).unwrap();
        let fields = map::editable_fields(&meta, &ctx().fields, flavor, &[]);
        let epics = fields.iter().filter(|f| f.id.as_str() == FieldId::EPIC);
        epics.map(|f| f.provider_id.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(epic(JiraFlavor::Cloud, None), ["parent"]);
    assert_eq!(epic(JiraFlavor::Cloud, Some("parent")), ["customfield_10014"]);
    assert_eq!(epic(JiraFlavor::DataCenter, None), ["customfield_10014"]);
    assert_eq!(epic(JiraFlavor::DataCenter, Some("customfield_10014")), ["parent"]);
}

/// A system field Jira's issue is not read for is offered, not shown on
/// the issue before the read-back, where it would not come back.
#[test]
fn a_field_the_issue_is_not_read_for_is_not_on_it() {
    let mut meta: serde_json::Value = serde_json::from_str(fixture!("editmeta.json")).unwrap();
    meta["fields"]["environment"] = serde_json::json!({
        "required": false, "name": "Environment", "key": "environment", "operations": ["set"],
        "schema": {"type": "string", "system": "environment"}
    });
    let meta: dto::EditMetaDto = serde_json::from_value(meta).unwrap();
    let fields = map::editable_fields(&meta, &ctx().fields, JiraFlavor::Cloud, &[]);
    let environment = fields.iter().find(|f| f.name == "Environment").unwrap();
    assert!(!environment.on_issue);
}

/// A transition asks for its fields by the ids the domain gives them.
#[test]
fn a_transition_asks_for_fields_by_the_domains_ids() {
    let mut page: serde_json::Value = serde_json::from_str(fixture!("transitions.json")).unwrap();
    page["transitions"][1]["fields"]["duedate"] = serde_json::json!({"required": true});
    page["transitions"][1]["fields"]["customfield_10016"] = serde_json::json!({"required": true});
    let page: dto::TransitionPage = serde_json::from_value(page).unwrap();
    let transition = map::transition(&page.transitions[1], &ctx().fields);
    let asked: Vec<&str> = transition.required_fields.iter().map(FieldId::as_str).collect();
    assert_eq!(asked, [FieldId::ESTIMATE, FieldId::DUE, "resolution"]);
}

/// The web's issue view, the same for every issue of a type: pinned fields
/// first, the details shown even empty, the others only once filled; the
/// body's rich text in its order.
#[test]
fn the_field_layout_is_the_web_issue_view() {
    let response: serde_json::Value = serde_json::from_str(fixture!("field_layout.json")).unwrap();
    let layout = map::field_layout(&response, &ctx().fields).unwrap();
    let ids = |v: &[FieldId]| v.iter().map(|f| f.as_str().to_string()).collect::<Vec<_>>();
    let side: Vec<String> = layout
        .side
        .iter()
        .map(|f| format!("{}{}", f.id, if f.only_filled { "?" } else { "" }))
        .collect();
    let names: Vec<&str> = layout.side.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names[..4], ["Due date", "Assignee", "Reviewer", "Labels"], "as the web names them");
    // In kolum's names where it has one, so it reads like `detail_fields`;
    // the old Epic Link says the same as Parent, once is enough. `?`: only
    // once filled, as the web hides the old Parent Link while it is empty.
    assert_eq!(
        side,
        [
            "due",
            "assignee",
            "customfield_10070",
            "labels",
            "customfield_10099?",
            "epic",
            "estimate",
            "sprint",
            "fixVersions?",
            "priority?",
            "reporter?"
        ]
    );
    assert_eq!(ids(&layout.body), ["customfield_10080", "description"]);
    let refused = serde_json::json!({"errors": [{"message": "not allowed"}], "data": null});
    let refused = map::field_layout(&refused, &ctx().fields);
    assert_eq!(refused, Err(DomainError::Transport("not allowed".into())));
}

#[test]
fn custom_fields_are_found_by_schema_and_name() {
    let ids = ctx().fields;
    assert_eq!(ids.estimate.as_deref(), Some("customfield_10016"));
    assert_eq!(ids.sprint.as_deref(), Some("customfield_10020"));
    assert_eq!(ids.epic_link.as_deref(), Some("customfield_10014"));
    let fields: Vec<FieldDto> = serde_json::from_str(fixture!("fields.json")).unwrap();
    let forced = map::FieldIds { estimate: Some("customfield_99".into()), ..Default::default() };
    assert_eq!(map::detect_fields(&fields, &forced).estimate.as_deref(), Some("customfield_99"));
}

#[test]
fn an_issue_maps_every_field() {
    let issue = &issues()[0];
    let versions = issue.fields.iter().find(|f| f.id.as_str() == "fixVersions").unwrap();
    let released = FieldValue::Options(vec!["3.1.0".into()]);
    assert_eq!((versions.name.as_str(), &versions.value), ("Fix versions", &released));
    assert_eq!((issue.key.as_str(), issue.key.project()), ("ACME-5", Some("ACME")));
    assert_eq!(issue.id.as_str(), "10005");
    assert_eq!(issue.kind, IssueType { name: "Bug".into(), kind: IssueKind::Bug });
    assert_eq!(issue.status.category, StatusCategory::Doing);
    assert_eq!(issue.status.id.as_str(), "3");
    assert_eq!(issue.priority, Some(Priority { rank: 1, name: "High".into() }));
    assert_eq!(issue.assignee.as_ref().unwrap().id.as_str(), "557058:colin");
    assert_eq!(
        issue.assignee.as_ref().unwrap().avatar_url.as_deref(),
        Some("https://avatar.invalid/colin-48.png")
    );
    assert_eq!(issue.reporter.as_ref().unwrap().display_name, "Ana Silva");
    assert_eq!(issue.labels, ["auth", "backend"]);
    let parent = issue.parent.as_ref().unwrap();
    assert_eq!((parent.key.as_str(), parent.kind), ("ACME-1", IssueKind::Epic));
    assert_eq!(parent.key.project(), Some("ACME"));
    assert_eq!(issue.subtasks[0].kind, IssueKind::Subtask);
    assert_eq!(issue.links[0].relation, "blocks");
    assert_eq!(issue.links[0].issue.key.as_str(), "ACME-34");
    assert_eq!(issue.links[0].id, Some(LinkId::new("1")), "to remove it by");
    assert_eq!(issue.links[1].relation, "relates to");
    assert_eq!(issue.estimate, Some(Estimate::Points(3.0)));
    assert_eq!(issue.sprint.as_ref().unwrap().name, "Sprint 15", "the active sprint wins");
    assert_eq!(issue.created, time::macros::datetime!(2026-09-02 20:00 UTC));
    assert_eq!(issue.updated, time::macros::datetime!(2026-09-03 09:00 UTC), "+0200 understood");
    assert_eq!(issue.due, Some(time::macros::date!(2026 - 09 - 12)));
    assert_eq!(issue.url.as_deref(), Some("https://acme.atlassian.net/browse/ACME-5"));
    assert_eq!(
        issue.attachments,
        [Attachment {
            name: "callback.png".into(),
            url: "https://acme.atlassian.net/rest/api/3/attachment/content/10100".into(),
            mime: "image/png".into(),
            size: 48213,
        }]
    );
    assert!(issue.attachments[0].is_image());
    let custom: Vec<(&str, &FieldValue)> =
        issue.fields.iter().map(|f| (f.name.as_str(), &f.value)).collect();
    assert_eq!(custom.len(), 4, "the known ones and the empty one are left out: {custom:?}");
    assert!(custom.contains(&("Team", &FieldValue::Text("Platform".into()))));
    assert!(
        custom.contains(&("Platforms", &FieldValue::Options(vec!["iOS".into(), "Android".into()])))
    );
    assert!(
        matches!(custom.iter().find(|c| c.0 == "Reviewer").unwrap().1, FieldValue::User(u) if u.display_name == "Ana Silva")
    );
}

/// An issue read whole says whether one watches it; a board's copy, not
/// asked, says nothing rather than no.
#[test]
fn an_issue_says_whether_it_is_watched_when_jira_was_asked() {
    let mut dto: IssueDto = serde_json::from_str(fixture!("issue.json")).unwrap();
    for watching in [true, false] {
        let watches = serde_json::json!({ "watchCount": 1, "isWatching": watching });
        dto.fields.insert("watches".into(), watches);
        assert_eq!(map::issue(&dto, &ctx()).unwrap().watched, Some(watching));
    }
    assert_eq!(issues()[0].watched, None);
    assert!(!FIELDS.contains("watches"), "watching stamps nothing: a board's copy would go stale");
}

/// Every shape a custom field's value comes in reads as the detail shows
/// it; what has no text to show (a bare id, a flag, nothing) is left out.
#[test]
fn custom_field_values_read_in_every_shape() {
    let mut dto: IssueDto = serde_json::from_str(fixture!("issue.json")).unwrap();
    dto.fields.retain(|id, _| !id.starts_with("customfield_"));
    let doc = serde_json::json!({ "type": "doc", "version": 1, "content": [
        { "type": "paragraph", "content": [{ "type": "text", "text": "Steps" }] }] });
    for (id, value) in [
        ("customfield_1", serde_json::json!("plain")),
        ("customfield_2", serde_json::json!(2.5)),
        ("customfield_3", doc),
        ("customfield_4", serde_json::json!({ "accountId": "a1", "displayName": "Ana" })),
        ("customfield_5", serde_json::json!({ "id": "1", "value": "Platform" })),
        ("customfield_6", serde_json::json!({ "id": "2", "name": "3.1.0" })),
        ("customfield_7", serde_json::json!({ "id": "3" })),
        ("customfield_8", serde_json::json!(["iOS", { "value": "Android" }, 3])),
        ("customfield_9", serde_json::json!(true)),
        ("customfield_10", serde_json::json!({ "displayName": 5 })),
    ] {
        dto.fields.insert(id.into(), value);
    }
    let issue = map::issue(&dto, &ctx()).unwrap();
    let read: Vec<(&str, String)> = (issue.fields.iter())
        .map(|f| match &f.value {
            FieldValue::User(u) => (f.id.as_str(), format!("user {}", u.display_name)),
            FieldValue::RichText(r) => (f.id.as_str(), format!("rich {}", r.plain_text())),
            FieldValue::Number(n) => (f.id.as_str(), format!("number {n}")),
            other => (f.id.as_str(), other.to_input()),
        })
        .collect();
    let want = |id: &'static str, text: &str| (id, text.to_string());
    assert_eq!(
        read,
        [
            want("customfield_1", "plain"),
            want("customfield_2", "number 2.5"),
            want("customfield_3", "rich Steps"),
            want("customfield_4", "user Ana"),
            want("customfield_5", "Platform"),
            want("customfield_6", "3.1.0"),
            want("customfield_8", "iOS Android"),
        ]
    );
}

#[test]
fn a_sparse_issue_falls_back_sensibly() {
    let issue = &issues()[1];
    assert_eq!(issue.status.category, StatusCategory::Todo);
    let minor = Priority { rank: 3, name: "Minor".into() };
    assert_eq!(issue.priority, Some(minor), "from the older scheme, by its name");
    assert!(issue.assignee.is_none() && issue.reporter.is_none());
    assert_eq!(issue.estimate, Some(Estimate::Seconds(7200)), "no points: the time estimate");
    assert_eq!(
        issue.parent.as_ref().unwrap().key.as_str(),
        "ACME-1",
        "from the old Epic Link field"
    );
    assert!(issue.sprint.is_none());
    assert_eq!(issue.description, Some(RichText::default()), "`null`: none written");
}

/// A Cloud board is not asked for the description: its copy carries none,
/// which is not one emptied.
#[test]
fn a_copy_without_the_description_field_carries_none() {
    let mut page: OffsetPage = serde_json::from_str(fixture!("board_issues.json")).unwrap();
    let mut dto = page.issues.remove(0);
    dto.fields.remove("description");
    assert_eq!(map::issue(&dto, &ctx()).unwrap().description, None);
}

#[test]
fn adf_becomes_rich_text() {
    let description = issues()[0].description.clone().unwrap();
    let (blocks, text) = (&description.blocks, description.plain_text());
    assert!(matches!(&blocks[0], Block::Heading { level: 2, .. }));
    assert!(
        matches!(&blocks[2], Block::List { ordered: true, items } if items[1].len() == 2),
        "nested list"
    );
    assert_eq!(
        blocks[3],
        Block::Code {
            language: Some("log".into()),
            text: "ERROR auth::session expired\nWARN retrying".into()
        }
    );
    assert!(matches!(&blocks[4], Block::Panel { kind: PanelKind::Warning, .. }));
    let Block::Paragraph(inlines) = &blocks[5] else { panic!("{:?}", blocks[5]) };
    assert_eq!(
        inlines[0],
        Inline::Mention { id: Some(UserId::new("557058:ana")), name: "Ana Silva".into() }
    );
    assert!(inlines.contains(&Inline::Emoji("👀".into())));
    assert!(inlines.contains(&Inline::Break));
    assert!(
        inlines.contains(&Inline::Link {
            text: "docs".into(),
            url: "https://docs.invalid/sso".into()
        })
    );
    assert!(text.contains("[BLOCKED]") && text.contains("2026-09-01"), "{text}");
    assert!(
        matches!(&blocks[6], Block::Table { header: true, rows } if rows.len() == 2 && rows[1][1].contains(&Inline::Break))
    );
    assert!(text.contains("☑ Reproduce") && text.contains("☐ Fix"));
    assert!(text.contains("Raw headers\nX-Trace: 7f3a"), "an expand keeps its title");
    assert!(text.contains("[attachment]") && text.contains("quoted") && text.contains("kept"));
    assert!(blocks.contains(&Block::Rule));
}

#[test]
fn the_board_configuration_gives_the_columns() {
    let summary: BoardDto = serde_json::from_str(fixture!("board.json")).unwrap();
    let config: BoardConfigDto =
        serde_json::from_str(fixture!("board_configuration.json")).unwrap();
    let board = map::board(&summary, &config);
    assert_eq!(board.kind, BoardKind::Kanban);
    assert_eq!(board.project.unwrap().key, "ACME");
    let names: Vec<&str> = board.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Backlog", "Selected for Development", "In Progress", "Done"]);
    assert_eq!(board.columns[2].statuses.len(), 2);
    assert_eq!(board.columns[2].wip_limit, Some(4));
}

#[test]
fn data_center_sprints_and_wiki_descriptions_are_read() {
    let mut dto: IssueDto = serde_json::from_str(fixture!("issue.json")).unwrap();
    dto.fields.insert(
        "customfield_10020".into(),
        serde_json::json!(["com.atlassian.greenhopper.service.sprint.Sprint@1f[id=3,rapidViewId=4,state=ACTIVE,name=Sprint 3,startDate=x]"]),
    );
    dto.fields.insert("description".into(), serde_json::json!("h2. Steps\n\nIt *fails*."));
    let issue = map::issue(&dto, &ctx()).unwrap();
    assert_eq!(issue.sprint, Some(Sprint { id: "3".into(), name: "Sprint 3".into() }));
    assert_eq!(issue.description.unwrap().to_markdown(), "## Steps\n\nIt **fails**.\n");
}

#[test]
fn an_issue_without_a_status_is_an_error_not_a_panic() {
    let mut dto: IssueDto = serde_json::from_str(fixture!("issue.json")).unwrap();
    dto.fields.remove("status");
    assert!(
        matches!(map::issue(&dto, &ctx()), Err(DomainError::Transport(m)) if m.contains("status"))
    );
}

/// Jira's older scheme keeps its own names, Blocker and Critical apart.
/// On a site that lists both schemes, a name ranks by what it means
/// (Blocker, listed after Highest…Lowest, is still the most urgent) and
/// an admin's own by its place in Jira's list: the same on every card.
#[test]
fn a_priority_keeps_jiras_name_and_ranks_by_its_meaning_else_its_place() {
    let listed: Vec<dto::NamedDto> = serde_json::from_str(fixture!("priorities.json")).unwrap();
    let names: Vec<&str> = listed.iter().map(|p| p.name.as_str()).collect();
    let ctx = Ctx { priorities: Priority::list(&names), ..ctx() };
    let with = |name: &str| {
        let mut dto: IssueDto = serde_json::from_str(fixture!("issue.json")).unwrap();
        dto.fields.insert("priority".into(), serde_json::json!({ "id": "1", "name": name }));
        map::issue(&dto, &ctx).unwrap().priority.unwrap()
    };
    let (blocker, critical) = (with("Blocker"), with("Critical"));
    assert_eq!((blocker.name.as_str(), critical.name.as_str()), ("Blocker", "Critical"));
    let ranks = ["Blocker", "Showstopper", "Major", "Low", "Someday"].map(|n| with(n).rank);
    assert_eq!(ranks, [0, 0, 1, 3, 4]);
}

#[test]
fn names_map_to_kinds() {
    let t = |name: &str| IssueTypeDto { name: name.into(), subtask: false, hierarchy_level: None };
    assert_eq!(map::kind(&t("Defect")), IssueKind::Bug);
    assert_eq!(map::kind(&t("User Story")), IssueKind::Story);
    assert_eq!(map::kind(&t("Task")), IssueKind::Task);
    assert_eq!(map::kind(&t("Epic")), IssueKind::Epic);
    assert_eq!(map::kind(&t("Spike")), IssueKind::Other);
    assert_eq!(
        map::datetime("2026-09-02T20:00:00+00:00"),
        Some(time::macros::datetime!(2026-09-02 20:00 UTC))
    );
    assert_eq!(map::datetime("yesterday"), None);
}

/// A local stand-in for Jira: answers each path with a fixture and keeps
/// every request it saw. `fail_once` answers its path with a 429 first.
struct FakeJira {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

fn route(method: &str, target: &str) -> Option<(&'static str, &'static str)> {
    let path = target.split('?').next().unwrap_or("");
    match (method, path) {
        (
            "POST" | "DELETE",
            "/rest/api/3/issue/ACME-5/watchers"
            | "/rest/api/2/issue/ACME-5/watchers"
            | "/rest/api/3/issue/ACME-5/votes",
        ) => return Some(("204 No Content", "")),
        ("DELETE", "/rest/api/3/issue/ACME-5") => return Some(("204 No Content", "")),
        ("PUT", "/rest/api/3/issue/archive" | "/rest/api/3/issue/unarchive") => {
            return Some(("200 OK", r#"{"errors":{},"numberOfIssuesUpdated":1}"#));
        }
        ("POST", "/rest/api/3/issue/ACME-5/transitions") => return Some(("204 No Content", "")),
        ("PUT", "/rest/api/3/issue/ACME-5/assignee") => return Some(("204 No Content", "")),
        ("PUT", "/rest/api/3/issue/ACME-5") => return Some(("204 No Content", "")),
        ("PUT", "/rest/agile/1.0/issue/rank") => return Some(("204 No Content", "")),
        ("POST", "/rest/api/3/issueLink") => return Some(("201 Created", "")),
        ("DELETE", "/rest/api/3/issueLink/10001") => return Some(("204 No Content", "")),
        ("POST", "/rest/api/3/issue/ACME-5/comment" | "/rest/api/2/issue/ACME-5/comment")
        | (
            "PUT",
            "/rest/api/3/issue/ACME-5/comment/10001" | "/rest/api/2/issue/ACME-5/comment/10001",
        ) => {
            return Some(("201 Created", fixture!("comment_created.json")));
        }
        ("POST", "/gateway/api/graphql") => return Some(("200 OK", fixture!("field_layout.json"))),
        ("POST", "/rest/api/3/issue/bulkfetch") => {
            return Some(("200 OK", fixture!("bulkfetch.json")));
        }
        ("POST", "/rest/api/3/issue") => {
            return Some(("201 Created", r#"{"id":"10100","key":"ACME-5","self":"x"}"#));
        }
        ("GET", _) => {}
        _ => return None,
    }
    Some((
        "200 OK",
        match path {
            "/rest/api/3/field" | "/rest/api/2/field" => fixture!("fields.json"),
            // A comment only developers see.
            "/rest/api/3/issue/ACME-5/comment/10001" | "/rest/api/2/issue/ACME-5/comment/10001" => {
                r#"{"id":"10001","body":"x","visibility":{"type":"role","value":"Developers"}}"#
            }
            "/rest/api/3/priority" | "/rest/api/2/priority" => fixture!("priorities.json"),
            "/rest/api/2/search" if target.contains("ORDER+BY+priority") => {
                fixture!("board_issues.json")
            }
            "/rest/api/2/search" => r#"{"startAt":0,"maxResults":50,"total":0,"issues":[]}"#,
            "/rest/api/3/filter/favourite" | "/rest/api/2/filter/favourite" => {
                fixture!("favourite_filters.json")
            }
            "/rest/api/3/filter/10012" | "/rest/api/2/filter/10012" => fixture!("filter.json"),
            "/_edge/tenant_info" => r#"{"cloudId": "cloud-1"}"#,
            "/rest/agile/1.0/board" => fixture!("boards.json"),
            // Board 7: the same, on a Jira whose private API does not answer.
            "/rest/agile/1.0/board/42" | "/rest/agile/1.0/board/7" => fixture!("board.json"),
            "/rest/agile/1.0/board/42/configuration" | "/rest/agile/1.0/board/7/configuration" => {
                fixture!("board_configuration.json")
            }
            "/rest/greenhopper/1.0/rapidviewconfig/editmodel.json"
                if target.contains("rapidViewId=42") =>
            {
                fixture!("board_editmodel.json")
            }
            "/rest/agile/1.0/board/42/issue" | "/rest/agile/1.0/board/7/issue" => {
                fixture!("board_issues.json")
            }
            "/rest/api/3/issue/ACME-5" if target.contains("expand=changelog") => {
                fixture!("issue_changelog.json")
            }
            "/rest/api/3/issue/ACME-5" if target.contains("softArchived") => {
                fixture!("issue_actions.json")
            }
            "/rest/api/3/issue/ACME-5" | "/rest/api/2/issue/ACME-5" => fixture!("issue.json"),
            "/rest/api/3/mypermissions" => {
                r#"{"permissions":{"DELETE_ISSUES":{"havePermission":true},"ADMINISTER":{"havePermission":false}}}"#
            }
            "/rest/api/3/configuration" | "/rest/api/2/configuration" => {
                r#"{"votingEnabled":true,"watchingEnabled":true}"#
            }
            "/rest/api/3/issue/ACME-5/remotelink" | "/rest/api/2/issue/ACME-5/remotelink" => {
                fixture!("remotelink.json")
            }
            "/rest/dev-status/1.0/issue/summary" if target.contains("issueId=10005") => {
                fixture!("dev_status_summary.json")
            }
            // Only the instance type the summary gives, as it gives it, answers.
            "/rest/dev-status/1.0/issue/detail"
                if target.contains("applicationType=oAuth-gitlab-jira-connect-gitlab.com&") =>
            {
                match target.rsplit("dataType=").next() {
                    Some("pullrequest") => fixture!("dev_status_pullrequest.json"),
                    Some("branch") => fixture!("dev_status_branch.json"),
                    Some("repository") => fixture!("dev_status_repository.json"),
                    _ => r#"{"errors":[],"detail":[]}"#,
                }
            }
            "/rest/dev-status/1.0/issue/detail" => r#"{"errors":[],"detail":[]}"#,
            "/rest/api/3/issue/ACME-5/comment" => fixture!("comments.json"),
            "/rest/api/3/issue/ACME-5/transitions" => fixture!("transitions.json"),
            "/rest/api/3/issue/ACME-5/editmeta" => fixture!("editmeta.json"),
            "/rest/agile/1.0/board/42/sprint" => fixture!("sprints.json"),
            "/rest/api/3/search/jql" if target.contains("nextPageToken") => {
                fixture!("search_jql_last.json")
            }
            "/rest/api/3/search/jql" => fixture!("search_jql.json"),
            "/rest/api/3/myself" => fixture!("myself.json"),
            "/rest/api/2/myself" => r#"{"name":"colin","displayName":"Colin Tenaguillo"}"#,
            "/rest/api/3/issueLinkType" => fixture!("issue_link_types.json"),
            "/rest/api/3/user/search" if target.contains("query=nobody") => "[]",
            "/rest/api/3/user/search" => fixture!("user_search.json"),
            _ => return None,
        },
    ))
}

/// Jira's 200 for an archive it refused.
const SUBTASK_NOT_ARCHIVED: &str = r#"{"errors":{"issueIsSubtask":{"count":1,"issueIdsOrKeys":["ACME-50"],"message":"Issue is subtask."}},"numberOfIssuesUpdated":0}"#;

async fn fake_jira(fail_once: Option<&'static str>) -> FakeJira {
    fake_jira_with(fail_once, None).await
}

/// `broken`: what every request under that path gets is a server error.
async fn fake_jira_with(fail_once: Option<&'static str>, broken: Option<&'static str>) -> FakeJira {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    let failed = Arc::new(Mutex::new(false));
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let (log, failed) = (log.clone(), failed.clone());
            tokio::spawn(async move {
                let mut request = vec![];
                let mut buf = [0u8; 4096];
                let head_end = loop {
                    if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&request[..head_end]).to_string();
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
                let body = String::from_utf8_lossy(&request[head_end..]).to_string();
                let method = head.split_whitespace().next().unwrap_or("").to_string();
                let target = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let auth = head
                    .lines()
                    .find_map(|l| l.strip_prefix("authorization: "))
                    .unwrap_or("")
                    .to_string();
                let entry = if method == "GET" {
                    format!("{target} [{auth}]")
                } else {
                    format!("{method} {target}\n{body}\n[{auth}]")
                };
                log.lock().unwrap().push(entry);
                let first_hit = fail_once.is_some_and(|p| target.starts_with(p))
                    && !std::mem::replace(&mut *failed.lock().unwrap(), true);
                let refused = target.contains("bulkfetch") && body.contains("\"BROKEN-");
                let subtask = target.ends_with("/archive") && body.contains("\"ACME-50\"");
                let (status, extra, body) = match route(&method, &target) {
                    _ if subtask => ("200 OK", String::new(), SUBTASK_NOT_ARCHIVED.into()),
                    _ if refused => ("500 Internal Server Error", String::new(), String::new()),
                    _ if broken.is_some_and(|p| target.starts_with(p)) => {
                        ("500 Internal Server Error", String::new(), String::new())
                    }
                    _ if first_hit => {
                        ("429 Too Many Requests", "Retry-After: 0\r\n".into(), String::new())
                    }
                    _ if target.starts_with("/limited/") => {
                        let secs = &target["/limited/".len()..];
                        ("429 Too Many Requests", format!("Retry-After: {secs}\r\n"), String::new())
                    }
                    Some((status, body)) => (status, String::new(), body.to_string()),
                    None => (
                        "404 Not Found",
                        String::new(),
                        r#"{"errorMessages":["No such thing"]}"#.to_string(),
                    ),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    FakeJira { url, seen }
}

fn settings(jira: &FakeJira) -> JiraSettings {
    JiraSettings {
        base_url: jira.url.clone(),
        flavor: JiraFlavor::Cloud,
        auth: "Basic dGVzdA==".into(),
        board: Some(42),
        fields: map::FieldIds::default(),
    }
}

fn provider(jira: &FakeJira) -> JiraProvider {
    JiraProvider::new(settings(jira))
}

/// The priorities in E's picker come in editmeta's own order, each ranked
/// as a card read back ranks it, by Jira's list read once: a name by its
/// meaning, an admin's own (Showstopper, listed first) by its place; one
/// with no id kept by its name.
#[tokio::test]
async fn a_priority_ranks_the_same_in_the_picker_and_read_back() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let key = IssueKey::parse("ACME-5");
    assert_eq!(
        picked(p.editable_fields(&key).await.unwrap()),
        "Showstopper 0, High 1, Medium 2, Someday 4"
    );
    let high = p.issue(&key).await.unwrap().priority.unwrap();
    assert_eq!((high.name.as_str(), high.rank), ("High", 1), "as in the picker");
    p.editable_fields(&key).await.unwrap();
    let seen = jira.seen.lock().unwrap().clone();
    let reads = seen.iter().filter(|r| r.starts_with("/rest/api/3/priority")).count();
    assert_eq!(reads, 1, "read once: {seen:?}");
}

/// When Jira's list of priorities does not answer: a name by its meaning,
/// an admin's own in the middle, the same in the picker and read back.
#[tokio::test]
async fn without_jiras_list_a_priority_ranks_by_its_name_alone() {
    let jira = fake_jira_with(None, Some("/rest/api/3/priority")).await;
    let p = provider(&jira);
    let key = IssueKey::parse("ACME-5");
    assert_eq!(
        picked(p.editable_fields(&key).await.unwrap()),
        "Showstopper 2, High 1, Medium 2, Someday 2"
    );
    assert_eq!(p.issue(&key).await.unwrap().priority.unwrap().rank, 1, "High");
}

/// The Priority field's choices, by name and rank, as E offers them.
fn picked(fields: Vec<EditableField>) -> String {
    let field = fields.into_iter().find(|f| f.id.as_str() == FieldId::PRIORITY).unwrap();
    let FieldKind::Priority(all) = field.kind else { panic!("{:?}", field.kind) };
    all.iter().map(|p| format!("{} {}", p.name, p.rank)).collect::<Vec<_>>().join(", ")
}

/// A priority with no id, nor a place in Jira's list, ranks by what its
/// name means, else mid-way: never at the very bottom.
#[test]
fn a_priority_without_an_id_ranks_by_its_name() {
    let with = |name: &str| {
        let mut dto: IssueDto = serde_json::from_str(fixture!("issue.json")).unwrap();
        dto.fields.insert("priority".into(), serde_json::json!({ "name": name }));
        map::issue(&dto, &ctx()).unwrap().priority.unwrap().rank
    };
    assert_eq!((with("Major"), with("Soon")), (1, 2));
}

#[tokio::test]
async fn the_provider_reads_a_board_end_to_end() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    assert_eq!(p.board_id(), Some(BoardId::new("42")));
    let boards = p.boards().await.unwrap();
    assert_eq!(
        boards.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        ["ACME board", "Mobile sprints", "My open bugs", "Waiting on me"],
        "the boards, then the starred filters"
    );
    let board = p.board(&BoardId::new("42")).await.unwrap();
    assert_eq!(board.columns.len(), 4);
    let sprints = p.sprints(&BoardId::new("42")).await.unwrap();
    assert_eq!(
        sprints,
        [
            Sprint { id: "14".into(), name: "Sprint 14".into() },
            Sprint { id: "15".into(), name: "Sprint 15".into() }
        ]
    );
    let page = p.board_issues(&BoardId::new("42"), None, None).await.unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.next, None, "two of two");
    let since = time::OffsetDateTime::now_utc() - time::Duration::minutes(90);
    p.board_issues(&BoardId::new("42"), Some(since), None).await.unwrap();

    let seen = jira.seen.lock().unwrap().clone();
    assert!(
        seen.iter().all(|r| r.ends_with("[Basic dGVzdA==]")),
        "every request authenticated: {seen:?}"
    );
    assert_eq!(
        seen.iter().filter(|r| r.starts_with("/rest/api/3/field")).count(),
        1,
        "fields read once"
    );
    let issue_request =
        seen.iter().find(|r| r.starts_with("/rest/agile/1.0/board/42/issue")).unwrap();
    assert!(
        issue_request.contains("customfield_10016") && issue_request.contains("customfield_10020"),
        "{issue_request}"
    );
    assert!(
        !issue_request.contains("description"),
        "Cloud sends a board's descriptions as wiki markup: the bulk read brings them: {issue_request}"
    );
    assert!(
        seen.iter().any(|r| ["-95m", "-96m"].iter().any(|m| r.contains(&format!(
            "%29+AND+updated+%3E%3D+%22{m}%22+ORDER+BY+updated+DESC%2C+key+DESC"
        )))),
        "{seen:?}"
    );
    assert!(seen.iter().any(|r| r.contains("/sprint?state=active%2Cfuture")), "{seen:?}");
    let sub = "%28resolution+%3D+EMPTY+OR+resolution+changed+after+-2w%29+AND+\
               %28status+not+in+%2810002%29+OR+resolved+is+EMPTY+OR+resolved+%3E%3D+startOfDay%28-1w%29%29";
    let issue_requests: Vec<_> =
        seen.iter().filter(|r| r.starts_with("/rest/agile/1.0/board/42/issue")).collect();
    assert!(
        issue_requests.len() == 2 && issue_requests.iter().all(|r| r.contains(sub)),
        "the board's sub-filter and its cutoff for completed issues on every page, as the web \
         board applies them: {issue_requests:?}"
    );
}

fn filter() -> BoardId {
    BoardId::new("filter-10012")
}

/// The target of every search the stand-in saw.
fn searches(jira: &FakeJira) -> Vec<String> {
    let seen = jira.seen.lock().unwrap().clone();
    seen.into_iter().filter(|r| r.starts_with("/rest/api/") && r.contains("/search")).collect()
}

/// A starred filter is listed after the boards, told from them by its kind,
/// and opens as one list of what its JQL returns, page after page, as the
/// JQL orders it.
#[tokio::test]
async fn a_starred_filter_opens_as_a_list_in_the_order_of_its_jql() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let listed = p.boards().await.unwrap().into_iter().find(|b| b.id == filter()).unwrap();
    assert_eq!((listed.name.as_str(), listed.kind), ("My open bugs", BoardKind::Filter));

    let board = p.board(&filter()).await.unwrap();
    assert_eq!((board.name.as_str(), board.kind), ("My open bugs", BoardKind::Filter));
    assert_eq!(board.columns.len(), 1, "one list, no status columns");

    let first = p.board_issues(&filter(), None, None).await.unwrap();
    assert!(first.next.is_some(), "more than one page");
    let last = p.board_issues(&filter(), None, first.next).await.unwrap();
    assert_eq!(last.next, None);
    let asked = searches(&jira);
    assert_eq!(asked.len(), 2);
    let jql = "jql=assignee+%3D+currentUser%28%29+AND+type+%3D+Bug+ORDER+BY+priority+DESC&";
    assert!(asked.iter().all(|r| r.contains(jql)), "the filter's own JQL: {asked:?}");
    let seen = jira.seen.lock().unwrap().clone();
    let reads = seen.iter().filter(|r| r.starts_with("/rest/api/3/filter/10012")).count();
    assert_eq!(reads, 1, "the JQL read with the board, not again a page: {seen:?}");
}

/// A sync asks the filter for what changed, whatever its JQL holds (an
/// `OR`, an `ORDER BY`), and its JQL for the keys in order.
#[tokio::test]
async fn a_filter_syncs_what_changed_and_its_order_apart() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let since = time::OffsetDateTime::now_utc() - time::Duration::minutes(90);
    let first = p.board_issues(&filter(), Some(since), None).await.unwrap();
    p.board_issues(&filter(), Some(since), first.next).await.unwrap();
    let keys = p.board_keys(&filter()).await.unwrap();
    assert_eq!(keys, [IssueKey::parse("ACME-6")], "every page");
    let asked = searches(&jira);
    let changed = |m: &str| {
        format!(
            "jql=filter+%3D+10012+AND+updated+%3E%3D+%22{m}%22+ORDER+BY+updated+DESC%2C+key+DESC&"
        )
    };
    assert!(["-95m", "-96m"].iter().any(|m| asked[0].contains(&changed(m))), "{asked:?}");
    let jql = |r: &str| r.split('&').find(|p| p.starts_with("jql=")).map(String::from);
    assert_eq!(jql(&asked[0]), jql(&asked[1]), "the next page asks what the first did");
    assert!(asked[1].contains("nextPageToken=CAEaAggD"), "Jira's own token: {asked:?}");
    assert!(
        asked[2].contains("ORDER+BY+priority+DESC&") && asked[2].contains("fields=key"),
        "{asked:?}"
    );
}

#[tokio::test]
async fn a_filter_opens_on_data_center_too() {
    let jira = fake_jira(None).await;
    let p = JiraProvider::new(JiraSettings { flavor: JiraFlavor::DataCenter, ..settings(&jira) });
    let boards = p.boards().await.unwrap();
    assert!(boards.iter().any(|b| b.id == filter()), "{boards:?}");
    let page = p.board_issues(&filter(), None, None).await.unwrap();
    assert_eq!((page.items.len(), page.next), (2, None));
    let keys = p.board_keys(&filter()).await.unwrap();
    assert_eq!(keys.len(), 2);
    assert!(searches(&jira).iter().all(|r| r.starts_with("/rest/api/2/search?")));
}

/// The time a page of changes is counted to is the first page's, to the
/// nanosecond, carried in the token beside Jira's own, which may hold a
/// colon of its own.
#[test]
fn a_token_carries_the_time_its_pages_are_counted_to() {
    let t = time::macros::datetime!(2026-09-01 9:07:01.900_000_001 UTC);
    let (at, jira) = counted_to(Some(carrying(t, PageToken("CAEa:x".into()))));
    assert_eq!((at, jira), (t, Some(PageToken("CAEa:x".into()))));
    let before = time::OffsetDateTime::now_utc();
    let (at, jira) = counted_to(None);
    assert!(at >= before && jira.is_none(), "a first page: now");
    let (at, jira) = counted_to(Some(PageToken("100".into())));
    assert!(at >= before && jira == Some(PageToken("100".into())), "a token of no time");
}

/// Jira counts a relative date from when each page arrives: a page back
/// past the margin may have missed what changed just after `since`, and
/// says so.
#[tokio::test]
async fn changes_paged_past_the_margin_come_back_incomplete() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let now = time::OffsetDateTime::now_utc();
    let since = now - time::Duration::minutes(90);
    let token = |ago| Some(carrying(now - time::Duration::minutes(ago), PageToken("CAEa".into())));
    assert!(p.board_issues(&filter(), Some(since), token(1)).await.is_ok());
    let late = p.board_issues(&filter(), Some(since), token(6)).await;
    assert!(matches!(late, Err(DomainError::Incomplete(_))), "{late:?}");
}

/// A clock set back since the last sync tells nothing of what changed
/// since: the whole board is read again.
#[tokio::test]
async fn a_sync_from_a_time_still_to_come_reads_everything() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let since = time::OffsetDateTime::now_utc() + time::Duration::hours(1);
    p.board_issues(&filter(), Some(since), None).await.unwrap();
    let asked = searches(&jira);
    assert!(asked[0].contains("jql=assignee+%3D+currentUser%28%29"), "{asked:?}");
}

/// A Jira that refuses its starred filters still lists its boards.
#[tokio::test]
async fn the_boards_are_listed_without_the_filters_when_those_fail() {
    let jira = fake_jira_with(None, Some("/rest/api/3/filter/")).await;
    let boards = provider(&jira).boards().await.unwrap();
    assert_eq!(boards.len(), 2);
}

#[tokio::test]
async fn without_the_private_api_the_board_keeps_its_sub_filter_alone() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let board = p.board(&BoardId::new("7")).await.unwrap();
    assert_eq!(board.columns.len(), 4);
    p.board_issues(&BoardId::new("7"), None, None).await.unwrap();
    let seen = jira.seen.lock().unwrap().clone();
    let issues = seen.iter().find(|r| r.starts_with("/rest/agile/1.0/board/7/issue")).unwrap();
    assert!(
        issues.contains("jql=%28resolution+%3D+EMPTY") && !issues.contains("resolved"),
        "{issues}"
    );
}

/// The cutoff for completed issues, from the private API, is read once a
/// board, not on every sync: answered or refused, it is not asked again,
/// and the cutoff read still scopes the later pages.
#[tokio::test]
async fn the_private_api_is_asked_once_a_board() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    for board in ["42", "7"] {
        for _ in 0..3 {
            p.board(&BoardId::new(board)).await.unwrap();
        }
    }
    p.board_issues(&BoardId::new("42"), None, None).await.unwrap();
    let seen = jira.seen.lock().unwrap().clone();
    let asked = |id: &str| {
        let wanted = format!("rapidViewId={id}");
        seen.iter().filter(|r| r.contains("/greenhopper/") && r.contains(&wanted)).count()
    };
    assert_eq!((asked("42"), asked("7")), (1, 1), "{seen:?}");
    let issues = seen.iter().find(|r| r.starts_with("/rest/agile/1.0/board/42/issue")).unwrap();
    assert!(issues.contains("resolved"), "the cutoff kept: {issues}");
}

/// A failure that may pass (a timeout, a server error) is not a refusal:
/// the private API is asked again on the next sync, not given up on for
/// the session.
#[tokio::test]
async fn a_failing_private_api_is_asked_again_on_the_next_sync() {
    let jira = fake_jira_with(None, Some("/rest/greenhopper/")).await;
    let p = provider(&jira);
    for _ in 0..3 {
        p.board(&BoardId::new("42")).await.unwrap();
    }
    let seen = jira.seen.lock().unwrap().clone();
    let asked = seen.iter().filter(|r| r.contains("/greenhopper/")).count();
    assert_eq!(asked, 3, "{seen:?}");
}

/// The order, and what is still on the board: only keys, a thousand to a page.
#[tokio::test]
async fn the_board_keys_come_in_its_order_and_its_scope() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let keys = p.board_keys(&BoardId::new("42")).await.unwrap();
    assert_eq!(keys.iter().map(IssueKey::as_str).collect::<Vec<_>>(), ["ACME-5", "ACME-6"]);
    let seen = jira.seen.lock().unwrap().clone();
    let asked = seen.iter().find(|r| r.starts_with("/rest/agile/1.0/board/42/issue")).unwrap();
    assert!(
        asked.contains("fields=key")
            && asked.contains("maxResults=1000")
            && asked.contains("jql=%28resolution+%3D+EMPTY"),
        "{asked}"
    );
}

#[tokio::test]
async fn the_board_sub_filter_is_read_when_the_board_was_not() {
    let jira = fake_jira(None).await;
    provider(&jira).board_issues(&BoardId::new("42"), None, None).await.unwrap();
    let seen = jira.seen.lock().unwrap().clone();
    let issues = seen.iter().find(|r| r.starts_with("/rest/agile/1.0/board/42/issue")).unwrap();
    assert!(issues.contains("jql=%28resolution+%3D+EMPTY"), "{issues}");
    assert!(issues.contains("resolved+%3E%3D+startOfDay%28-1w%29"), "{issues}");
}

#[tokio::test]
async fn issues_are_read_in_full_with_their_comments_and_history_in_one_request() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    assert!(p.capabilities().supports(Capability::BulkRead));
    let (batches, done) = in_full(&p, &[IssueKey::parse("ACME-5")]).await;
    done.unwrap();
    let read = batches.concat();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].issue.title, "Login times out after SSO redirect");
    assert_eq!(read[0].comments[0].body.plain_text(), "I can reproduce with MFA on.");
    assert_eq!(read[0].comments.len(), 2, "one comment of an odd shape leaves the others");
    assert_eq!(read[0].activity[0].changes[0].to.as_deref(), Some("In Progress"));
    let seen = jira.seen.lock().unwrap().clone();
    let asked = seen.iter().find(|r| r.contains("bulkfetch")).unwrap();
    assert!(
        asked.contains(r#""issueIdsOrKeys":["ACME-5"]"#)
            && asked.contains(r#""fields":["*all"]"#)
            && asked.contains(r#""expand":["changelog"]"#),
        "{asked}"
    );
}

/// Each batch a bulk read hands on, and how the read ended.
async fn in_full(p: &JiraProvider, keys: &[IssueKey]) -> (Vec<Vec<IssueInFull>>, Result<()>) {
    let mut batches = vec![];
    let done = p.issues_in_full(keys, &mut |batch| batches.push(batch)).await;
    (batches, done)
}

/// Jira's bulkfetch takes 100 keys at most: more go in turns, each handed
/// on as it comes.
#[tokio::test]
async fn any_number_of_issues_is_read_in_full_a_hundred_at_a_time() {
    let jira = fake_jira(None).await;
    let keys: Vec<IssueKey> = (1..=150).map(|n| IssueKey::parse(format!("ACME-{n}"))).collect();
    let (batches, done) = in_full(&provider(&jira), &keys).await;
    done.unwrap();
    assert_eq!(batches.len(), 2);
    let seen = jira.seen.lock().unwrap().clone();
    let asked: Vec<&String> = seen.iter().filter(|r| r.contains("bulkfetch")).collect();
    assert_eq!(asked.len(), 2);
    assert!(asked[0].contains(r#""ACME-1","#) && asked[0].contains(r#""ACME-100"]"#));
    assert!(asked[1].contains(r#"["ACME-101","#) && asked[1].contains(r#""ACME-150"]"#));
}

/// A batch that fails ends the read; those before it were handed on.
#[tokio::test]
async fn a_failed_batch_keeps_the_batches_read_before_it() {
    let jira = fake_jira(None).await;
    let key = |n: usize| match n {
        ..=100 => IssueKey::parse(format!("ACME-{n}")),
        _ => IssueKey::parse(format!("BROKEN-{n}")),
    };
    let keys: Vec<IssueKey> = (1..=150).map(key).collect();
    let (batches, done) = in_full(&provider(&jira), &keys).await;
    assert!(done.is_err());
    assert_eq!(batches.len(), 1, "the first batch, read");
}

/// An issue Jira refuses (`issueErrors`), or one that does not map, is
/// left out: the others are read.
#[test]
fn a_bulk_read_leaves_out_what_it_cannot_read() {
    let mut answer: serde_json::Value = serde_json::from_str(fixture!("bulkfetch.json")).unwrap();
    let mut odd = answer["issues"][0].clone();
    odd["key"] = "ACME-6".into();
    odd["fields"].as_object_mut().unwrap().remove("status");
    answer["issues"].as_array_mut().unwrap().insert(0, odd);
    answer["issues"].as_array_mut().unwrap().push(serde_json::json!({ "no": "key" }));
    answer["issueErrors"] = serde_json::json!([{
        "issueIdsOrKeys": ["NOPE-1"], "status": 404, "elementErrors": {}
    }]);
    let read = read_bulk(answer, &ctx()).unwrap();
    let keys: Vec<&str> = read.iter().map(|r| r.issue.key.as_str()).collect();
    assert_eq!(keys, ["ACME-5"]);
}

#[tokio::test]
async fn the_provider_reads_an_issue_its_comments_and_history() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let key = IssueKey::parse("ACME-5");
    assert_eq!(p.issue(&key).await.unwrap().title, "Login times out after SSO redirect");
    let comments = p.comments(&key).await.unwrap();
    assert_eq!(comments[0].body.plain_text(), "I can reproduce with MFA on.");
    assert_eq!(comments[1].author.display_name, "Someone", "a deleted author");
    let ids = |c: &[Comment]| c.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&comments), ["10001", "10002", "10005"], "a reply whose parent is gone stays");
    let thread = comments[0].thread.as_ref().expect("10001 opens a thread");
    assert_eq!(ids(&thread.replies), ["10003", "10004"], "a reply to a reply joins the thread");
    assert_eq!((thread.on.as_deref(), thread.resolved), (None, false));
    assert_eq!(comments[2].thread, None);
    let history = p.activity(&key).await.unwrap();
    assert_eq!(history[0].changes[0].to.as_deref(), Some("In Progress"));
    assert_eq!(history.len(), 2);
    let layout = p.field_layout(&key).await.unwrap();
    assert_eq!((layout.side[0].id.as_str(), layout.side[0].name.as_str()), ("due", "Due date"));
    let asked = jira.seen.lock().unwrap().iter().find(|r| r.contains("graphql")).cloned().unwrap();
    assert!(
        asked.contains(r#""cloudId":"cloud-1""#) && asked.contains(r#""project":"ACME""#),
        "{asked}"
    );
    let children = p.children(&key).await.unwrap();
    assert_eq!(children.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), ["ACME-6"]);
    let asked = jira.seen.lock().unwrap().iter().rev().find(|r| r.contains("search/jql")).cloned();
    assert!(asked.unwrap().contains("jql=parent+%3D+%22ACME-5%22"), "by parent");
    let editable = p.editable_fields(&key).await.unwrap();
    assert!(editable.iter().any(|f| f.name == "Team"), "{editable:?}");
    let transitions = p.transitions(&key).await.unwrap();
    assert_eq!(transitions[1].required_fields, [FieldId::new("resolution")]);
    assert_eq!(p.me().await.unwrap().display_name, "Colin Tenaguillo");
    let missing = p.issue(&IssueKey::parse("ACME-404")).await;
    assert_eq!(missing, Err(DomainError::NotFound("No such thing".into())));
}

#[tokio::test]
async fn search_translates_the_query_and_resolves_names() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let filter = Filter {
        assignees: vec![UserSel::Named("ana".into())],
        text: Some("saml".into()),
        ..Filter::default()
    };
    let page = p.search(&Query::Filter(filter), None).await.unwrap();
    assert_eq!(page.items[0].key.as_str(), "ACME-6");
    assert_eq!(page.next, Some(PageToken("CAEaAggD".into())));
    p.search(&Query::Native("project = ACME".into()), page.next).await.unwrap();
    let seen = jira.seen.lock().unwrap().clone();
    let searches: Vec<&String> =
        seen.iter().filter(|r| r.starts_with("/rest/api/3/search/jql")).collect();
    assert!(searches[0].contains("assignee+%3D+%22557058%3Aana%22"), "{}", searches[0]);
    assert!(
        searches[1].contains("jql=project+%3D+ACME")
            && searches[1].contains("nextPageToken=CAEaAggD")
    );
}

/// Only names, none of them anyone: nothing can match, and Jira is not
/// asked.
#[tokio::test]
async fn a_search_for_people_who_are_nobody_finds_nothing() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let nobody = Filter { assignees: vec![UserSel::Named("nobody".into())], ..Filter::default() };
    let page = p.search(&Query::Filter(nobody), None).await.unwrap();
    assert_eq!(page, Page { items: vec![], next: None });
    let seen = jira.seen.lock().unwrap();
    assert!(!seen.iter().any(|r| r.starts_with("/rest/api/3/search")), "{seen:?}");
}

/// Data Center reads wiki markup, so a comment goes as wiki markup: a
/// Markdown table written in `$EDITOR` is a table on Jira's page.
#[tokio::test]
async fn a_data_center_comment_goes_as_wiki_markup() {
    let jira = fake_jira(None).await;
    let p = JiraProvider::new(JiraSettings { flavor: JiraFlavor::DataCenter, ..settings(&jira) });
    let body = RichText::from_markdown("It **fails**:\n\n| a | b |\n|---|---|\n| 1 | 2 |");
    p.comment(&IssueKey::parse("ACME-5"), body).await.unwrap();
    let posts = sent(&jira, "POST");
    let wiki = "It *fails*:\n\n||a||b||\n|1|2|";
    assert_eq!(
        parts(&posts[0]),
        ("POST /rest/api/2/issue/ACME-5/comment", serde_json::json!({ "body": wiki }))
    );
}

/// An edit puts the comment's new body in each flavour's own format.
#[tokio::test]
async fn a_comment_is_edited_in_place_in_each_flavours_format() {
    let jira = fake_jira(None).await;
    let key = IssueKey::parse("ACME-5");
    let body = || "It **fails**";
    let cloud = provider(&jira);
    let edited = cloud.edit_comment(&key, "10001", body()).await.unwrap();
    assert!(!edited.id.is_empty());
    let dc = JiraProvider::new(JiraSettings { flavor: JiraFlavor::DataCenter, ..settings(&jira) });
    dc.edit_comment(&key, "10001", body()).await.unwrap();
    // Whom it is shown to is read first and sent again, or the edit could
    // show it to everyone.
    let puts = sent(&jira, "PUT");
    let adf = adf::from_rich_text(&RichText::from_markdown(body()));
    let developers = serde_json::json!({ "type": "role", "value": "Developers" });
    assert_eq!(
        parts(&puts[0]),
        (
            "PUT /rest/api/3/issue/ACME-5/comment/10001",
            serde_json::json!({ "body": adf, "visibility": developers })
        )
    );
    assert_eq!(
        parts(&puts[1]),
        (
            "PUT /rest/api/2/issue/ACME-5/comment/10001",
            serde_json::json!({ "body": "It *fails*", "visibility": developers })
        )
    );
}

/// The links as `(kind, title, state, source)`.
fn linked(links: &[ExternalLink]) -> Vec<(ExternalKind, &str, Option<&str>, Option<&str>)> {
    links
        .iter()
        .map(|l| (l.kind, l.title.as_str(), l.state.as_deref(), l.source.as_deref()))
        .collect()
}

/// What the development panel holds, the GitLab app's merge request,
/// branch and commit, then the remote links; the merge request the GitLab
/// integration also left as a remote link shows once, as the panel has it.
/// One detail call per kind the summary counts, under the instance type it
/// names, on Cloud and Data Center alike.
#[tokio::test]
async fn an_issue_points_at_its_merge_requests_branches_commits_and_web_links() {
    use ExternalKind::*;
    let jira = fake_jira(None).await;
    let key = IssueKey::parse("ACME-5");
    let links = provider(&jira).external_links(&key).await.unwrap();
    let gitlab = Some("GitLab");
    assert_eq!(
        linked(&links),
        [
            (PullRequest, "Retry the login on 401", Some("merged"), gitlab),
            (Branch, "ACME-5-retry-login", None, gitlab),
            (Commit, "4f2a9c1 ACME-5 retry the login once on a 401", None, gitlab),
            (Web, "Runbook", None, Some("Confluence")),
            (Web, "Incident 42", None, None),
        ]
    );
    assert_eq!(links[0].url, "https://gitlab.com/acme/app/-/merge_requests/12");
    let seen = jira.seen.lock().unwrap().clone();
    let details: Vec<&String> = seen.iter().filter(|r| r.contains("issue/detail")).collect();
    assert_eq!(details.len(), 3, "pull requests, branches, repositories; not builds: {seen:?}");
    let dc = JiraProvider::new(JiraSettings { flavor: JiraFlavor::DataCenter, ..settings(&jira) });
    assert_eq!(dc.external_links(&key).await.unwrap(), links, "Data Center the same");
    let seen = jira.seen.lock().unwrap().clone();
    assert!(seen.iter().any(|r| r.starts_with("/rest/api/2/issue/ACME-5/remotelink")), "{seen:?}");
}

/// The titles of ACME-5's links, read from a Jira where requests under
/// `broken` fail.
async fn titles_with(broken: &'static str) -> Result<Vec<String>> {
    let jira = fake_jira_with(None, Some(broken)).await;
    let links = provider(&jira).external_links(&IssueKey::parse("ACME-5")).await?;
    Ok(links.into_iter().map(|l| l.title).collect())
}

/// The development panel's API is undocumented: when it fails, the remote
/// links alone, the merge request among them as a web link; when the remote
/// links fail, the panel's alone; one of the panel's calls failing costs
/// only what it would have brought. Only when both fail is it an error.
#[tokio::test]
async fn each_source_of_links_fails_on_its_own() {
    let remote = ["Runbook", "Merge request !12", "Incident 42"];
    assert_eq!(titles_with("/rest/dev-status").await.unwrap(), remote);
    let panel = [
        "Retry the login on 401",
        "ACME-5-retry-login",
        "4f2a9c1 ACME-5 retry the login once on a 401",
    ];
    assert_eq!(titles_with("/rest/api/3/issue/ACME-5/remotelink").await.unwrap(), panel);
    let branch = "/rest/dev-status/1.0/issue/detail?issueId=10005&applicationType=oAuth-gitlab-jira-connect-gitlab.com&dataType=branch";
    let without_branch = titles_with(branch).await.unwrap();
    assert_eq!(without_branch[..2], [panel[0], panel[2]], "{without_branch:?}");
    assert!(titles_with("/rest/").await.is_err(), "nothing answered");
}

/// Data Center pages a search by offset, on its own API.
#[tokio::test]
async fn a_data_center_search_pages_by_offset() {
    let jira = fake_jira(None).await;
    let p = JiraProvider::new(JiraSettings { flavor: JiraFlavor::DataCenter, ..settings(&jira) });
    let page = p.search(&Query::Native("project = ACME".into()), None).await.unwrap();
    assert_eq!(page, Page { items: vec![], next: None });
    let seen = jira.seen.lock().unwrap();
    let search = seen.iter().find(|r| r.starts_with("/rest/api/2/search")).unwrap();
    assert!(search.contains("startAt=0") && search.contains("jql=project+%3D+ACME"), "{search}");
}

/// `text ~` never matches a key: the issue is looked up by its key and
/// comes first, ahead of what the text search found.
#[tokio::test]
async fn a_search_for_an_issue_key_finds_that_issue() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let by_key =
        |text: &str| Query::Filter(Filter { text: Some(text.into()), ..Filter::default() });
    let page = p.search(&by_key("acme-5"), None).await.unwrap();
    let keys: Vec<&str> = page.items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, ["ACME-5", "ACME-6"]);

    let missing = p.search(&by_key("ACME-404"), None).await.unwrap();
    let keys: Vec<&str> = missing.items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, ["ACME-6"], "a key that is not there is only text");
}

/// Moving a card and `E` do without Jira's list of fields: when it
/// fails, the fields kolum could not detect go by Jira's own ids.
#[tokio::test]
async fn transitions_and_editable_fields_do_without_the_field_list() {
    let jira = fake_jira_with(None, Some("/rest/api/3/field")).await;
    let p = provider(&jira);
    let key = IssueKey::parse("ACME-5");
    let transitions = p.transitions(&key).await.unwrap();
    assert_eq!(transitions[1].required_fields, [FieldId::new("resolution")]);
    let fields = p.editable_fields(&key).await.unwrap();
    let id = |name: &str| fields.iter().find(|f| f.name == name).unwrap().id.to_string();
    assert_eq!(["Due date", "Story Points"].map(id), [FieldId::DUE, "customfield_10016"]);
}

#[tokio::test]
async fn a_rate_limit_is_waited_out() {
    let jira = fake_jira(Some("/rest/api/3/myself")).await;
    let p = provider(&jira);
    assert_eq!(p.me().await.unwrap().display_name, "Colin Tenaguillo");
    let seen = jira.seen.lock().unwrap();
    assert_eq!(seen.iter().filter(|r| r.starts_with("/rest/api/3/myself")).count(), 2);
}

fn sent(jira: &FakeJira, method: &str) -> Vec<String> {
    jira.seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.starts_with(&format!("{method} ")))
        .cloned()
        .collect()
}

/// A logged write: its request line, and its body as JSON.
fn parts(entry: &str) -> (&str, serde_json::Value) {
    let mut lines = entry.lines();
    let line = lines.next().unwrap();
    (line, serde_json::from_str(lines.next().unwrap()).unwrap())
}

/// An edit of the Jira field `id`, which kolum may call otherwise.
fn edit(id: &str, value: Option<FieldValue>) -> FieldEdit {
    FieldEdit { id: FieldId::new("kolum"), provider_id: FieldId::new(id), name: None, value }
}

#[tokio::test]
async fn writes_send_what_jira_expects() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    assert!(p.capabilities().supports(Capability::Write));
    let key = IssueKey::parse("ACME-5");
    p.transition(&key, &TransitionId::new("21")).await.unwrap();
    p.assign(&key, Some(&UserId::new("557058:ana"))).await.unwrap();
    p.assign(&key, None).await.unwrap();
    let posted = p.comment(&key, RichText::from_markdown("Looks **good**")).await.unwrap();
    assert_eq!(posted.body.plain_text(), "Looks good");
    let update = IssueUpdate {
        title: Some("New title".into()),
        priority: Some(Priority { rank: 1, name: "High".into() }),
        labels: Some(vec!["a".into()]),
        description: None,
        fields: vec![
            edit("customfield_10050", Some(FieldValue::Text("Mobile".into()))),
            edit("customfield_10060", None),
            edit("duedate", Some(FieldValue::Date(time::macros::date!(2026 - 12 - 01)))),
            edit("customfield_10016", Some(FieldValue::Number(5.0))),
            edit(
                "customfield_10020",
                Some(FieldValue::Sprint(Sprint { id: "15".into(), name: "S".into() })),
            ),
            edit(
                "parent",
                Some(FieldValue::Issue(IssueRef {
                    key: IssueKey::parse("ACME-1"),
                    title: "Epic".into(),
                    kind: IssueKind::Epic,
                    status: None,
                })),
            ),
        ],
    };
    p.update(&key, update).await.unwrap();
    p.update(&key, IssueUpdate::default()).await.unwrap();
    let unknown = IssueUpdate { fields: vec![edit("customfield_9", None)], ..Default::default() };
    assert_eq!(
        p.update(&key, unknown).await,
        Err(DomainError::Transport("Jira lists no field customfield_9".into()))
    );

    use serde_json::json;
    let posts = sent(&jira, "POST");
    assert!(posts.iter().all(|p| p.ends_with("[Basic dGVzdA==]")));
    assert_eq!(
        parts(&posts[0]),
        ("POST /rest/api/3/issue/ACME-5/transitions", json!({"transition": {"id": "21"}}))
    );
    let comment = adf::from_rich_text(&RichText::from_markdown("Looks **good**"));
    assert_eq!(
        parts(&posts[1]),
        ("POST /rest/api/3/issue/ACME-5/comment", json!({ "body": comment }))
    );
    let puts = sent(&jira, "PUT");
    assert_eq!(
        parts(&puts[0]),
        ("PUT /rest/api/3/issue/ACME-5/assignee", json!({"accountId": "557058:ana"}))
    );
    assert_eq!(
        parts(&puts[1]),
        ("PUT /rest/api/3/issue/ACME-5/assignee", json!({"accountId": null}))
    );
    let fields = json!({"fields": {
        "summary": "New title",
        "priority": {"name": "High"},
        "labels": ["a"],
        "customfield_10050": {"value": "Mobile"},
        "customfield_10060": [],
        "duedate": "2026-12-01",
        "customfield_10016": 5,
        "customfield_10020": 15,
        "parent": {"key": "ACME-1"},
    }});
    assert_eq!(parts(&puts[2]), ("PUT /rest/api/3/issue/ACME-5", fields));
    assert_eq!(puts.len(), 3, "an empty update sends nothing");
}

#[tokio::test]
async fn creating_and_cloning_read_the_new_issue_back() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let clone = p.clone_issue(&IssueKey::parse("ACME-5")).await.unwrap();
    assert_eq!(clone.key.as_str(), "ACME-5", "read back by the key Jira gave");
    let posts = sent(&jira, "POST");
    let (line, body) = parts(&posts[0]);
    assert_eq!(line, "POST /rest/api/3/issue");
    let fields = &body["fields"];
    assert_eq!(fields["project"]["key"], "ACME");
    assert_eq!(fields["issuetype"]["name"], "Bug");
    assert_eq!(fields["summary"], "CLONE - Login times out after SSO redirect");
    assert_eq!(fields["parent"]["key"], "ACME-1");
    assert_eq!(fields["description"]["type"], "doc");
}

#[tokio::test]
async fn a_refused_write_is_a_typed_error() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    let refused = p.transition(&IssueKey::parse("ACME-404"), &TransitionId::new("21")).await;
    assert_eq!(refused, Err(DomainError::NotFound("No such thing".into())));
}

#[tokio::test]
async fn avatars_are_fetched_with_credentials_only_from_jira_itself() {
    let jira = fake_jira(None).await;
    let elsewhere = fake_jira(None).await;
    let p = provider(&jira);
    p.image(&format!("{}/rest/api/3/myself", jira.url)).await.unwrap();
    p.image(&format!("{}/rest/api/3/myself", elsewhere.url)).await.unwrap();
    assert!(jira.seen.lock().unwrap()[0].ends_with("[Basic dGVzdA==]"));
    assert!(elsewhere.seen.lock().unwrap()[0].ends_with("[]"), "no credentials to another site");
    assert!(matches!(p.image(&format!("{}/nope", jira.url)).await, Err(DomainError::NotFound(_))));
}

#[tokio::test]
async fn ranking_puts_the_issue_before_or_after_another() {
    use serde_json::json;
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    p.rank(&IssueKey::parse("ACME-5"), &Rank::After(IssueKey::parse("ACME-6"))).await.unwrap();
    p.rank(&IssueKey::parse("ACME-5"), &Rank::Before(IssueKey::parse("ACME-6"))).await.unwrap();
    let puts = sent(&jira, "PUT");
    assert_eq!(
        parts(&puts[0]),
        (
            "PUT /rest/agile/1.0/issue/rank",
            json!({"issues": ["ACME-5"], "rankAfterIssue": "ACME-6"})
        )
    );
    assert_eq!(
        parts(&puts[1]),
        (
            "PUT /rest/agile/1.0/issue/rank",
            json!({"issues": ["ACME-5"], "rankBeforeIssue": "ACME-6"})
        )
    );
}

#[test]
fn a_207_with_a_refused_issue_is_a_failure() {
    use serde_json::json;
    let refused = json!({"entries": [{"issueId": 10005, "issueKey": "ACME-5", "status": 400, "errors": ["Rank is not configured"]}]});
    assert_eq!(rank_errors(&refused), Some("Rank is not configured".into()));
    let fine = json!({"entries": [{"issueId": 10005, "issueKey": "ACME-5", "status": 200}]});
    assert_eq!(rank_errors(&fine), None);
    assert_eq!(rank_errors(&serde_json::Value::Null), None, "a 204");
    let moved = json!({"entries": [{"issueKey": "ACME-5", "status": 300, "errors": ["Moved"]}]});
    assert_eq!(rank_errors(&moved), Some("Moved".into()), "anything but a 2xx is refused");
}

/// A rate limit is waited out twice when Jira says how long, then given up;
/// a wait past half a minute is not waited at all.
#[tokio::test]
async fn a_rate_limit_is_retried_twice_and_a_long_one_not_at_all() {
    let jira = fake_jira(None).await;
    let client = Client::new(&jira.url, "Basic dGVzdA==");
    let hits =
        |path: &str| jira.seen.lock().unwrap().iter().filter(|r| r.starts_with(path)).count();
    let limited = client.get::<serde_json::Value>("/limited/0", &[]).await;
    assert!(matches!(limited, Err(DomainError::RateLimited { .. })), "{limited:?}");
    assert_eq!(hits("/limited/0"), 3, "the first try and two more");
    let long = client.get::<serde_json::Value>("/limited/31", &[]).await;
    assert!(matches!(long, Err(DomainError::RateLimited { .. })));
    assert_eq!(hits("/limited/31"), 1);
}

#[test]
fn a_page_with_no_issues_is_the_last() {
    let empty = OffsetPage::<IssueDto> { start_at: 0, total: 5, issues: vec![] };
    assert_eq!(offset_page(&empty), None, "nothing came: no next page");
}

#[test]
fn the_estimate_is_a_custom_number_field_by_its_name() {
    let field = |id: &str, name: &str, custom: bool, kind: &str| FieldDto {
        id: id.into(),
        name: name.into(),
        custom,
        schema: Some(FieldSchemaDto { kind: kind.into(), items: None, custom: None }),
    };
    let estimate = |f: FieldDto| map::detect_fields(&[f], &map::FieldIds::default()).estimate;
    let points = field("customfield_1", "Story Points", true, "number");
    assert_eq!(estimate(points).as_deref(), Some("customfield_1"));
    assert_eq!(estimate(field("customfield_2", "Story Points", true, "string")), None, "text");
    assert_eq!(estimate(field("points", "Story Points", false, "number")), None, "not custom");
    assert_eq!(estimate(field("customfield_3", "Points", true, "number")), None, "another name");
}

/// Jira keeps the pinned fields as a JSON list in a string.
#[test]
fn pinned_fields_read_from_their_list() {
    let mut response: serde_json::Value =
        serde_json::from_str(fixture!("field_layout.json")).unwrap();
    response["data"]["jira"]["userPreferences"]["issueViewPinnedFields"] =
        "[\"labels\",  \"duedate\"]".into();
    let layout = map::field_layout(&response, &ctx().fields).unwrap();
    let side: Vec<&str> = layout.side.iter().take(2).map(|f| f.id.as_str()).collect();
    assert_eq!(side, ["labels", "due"]);
}

/// A link to an issue, as copied from the browser: its own page, or the
/// board with it open; of this site only.
#[test]
fn a_link_to_this_site_names_its_issue() {
    let base = "https://acme.atlassian.net";
    let at = |url: &str| map::issue_at(base, url).map(|k| k.to_string());
    let key = Some("PROJ-123".to_string());
    assert_eq!(at("https://acme.atlassian.net/browse/PROJ-123"), key);
    assert_eq!(at("https://acme.atlassian.net/browse/PROJ-123?focusedCommentId=9#c"), key);
    assert_eq!(
        at(
            "https://acme.atlassian.net/jira/software/projects/PROJ/boards/1?selectedIssue=PROJ-123"
        ),
        key
    );
    assert_eq!(
        map::issue_at("https://acme.atlassian.net/", "https://acme.atlassian.net/browse/PROJ-123")
            .map(|k| k.to_string()),
        key,
        "a base with a slash"
    );
    assert_eq!(at("https://other.atlassian.net/browse/PROJ-123"), None, "another site");
    assert_eq!(at("https://acme.atlassian.net.evil.io/browse/PROJ-123"), None, "a longer host");
    assert_eq!(at("https://acme.atlassian.net/jira/dashboards"), None, "no issue");
    assert_eq!(at("https://acme.atlassian.net/browse/nope"), None, "no key");
    assert_eq!(at("https://acme.atlassian.net/jira/software/projects/PROJ/issues/PROJ-123"), key);
    assert_eq!(
        at("https://acme.atlassian.net/jira/servicedesk/projects/SD/queues/custom/1/PROJ-123/"),
        key
    );
    assert_eq!(at("https://acme.atlassian.net/browse/proj-123"), key, "any case");
    let dc = |url: &str| map::issue_at("https://host/jira", url).map(|k| k.to_string());
    assert_eq!(dc("https://host/jira/browse/PROJ-123"), key, "Data Center under a path");
}

#[tokio::test]
async fn the_provider_reads_links_to_its_own_site() {
    let jira = fake_jira(None).await;
    let link = format!("{}/browse/PROJ-7", jira.url);
    assert_eq!(provider(&jira).issue_at(&link), Some(IssueKey::parse("PROJ-7")));
}

/// The link types, each with its two phrasings; a link made either way
/// round, as Jira reads it back (`inwardIssue` <outward> `outwardIssue`);
/// and one removed by its id.
#[tokio::test]
async fn links_are_made_either_way_round_and_removed_by_their_id() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    assert!(p.capabilities().supports(Capability::Links));
    let types = p.link_types().await.unwrap();
    let blocks = LinkType {
        name: "Blocks".into(),
        inward: "is blocked by".into(),
        outward: "blocks".into(),
    };
    assert_eq!(types[0], blocks);
    assert_eq!(types.len(), 2);
    let key = IssueKey::parse("ACME-5");
    let other = IssueKey::parse("ACME-34");
    p.link(&key, &NewLink { kind: blocks.clone(), outward: true, other: other.clone() })
        .await
        .unwrap();
    p.link(&key, &NewLink { kind: blocks, outward: false, other }).await.unwrap();
    p.unlink(&key, &LinkId::new("10001")).await.unwrap();
    let seen = jira.seen.lock().unwrap().clone();
    let bodies: Vec<serde_json::Value> = seen
        .iter()
        .filter_map(|r| r.strip_prefix("POST /rest/api/3/issueLink\n"))
        .map(|r| serde_json::from_str(r.rsplit_once('\n').unwrap().0).unwrap())
        .collect();
    let body = |inward: &str, outward: &str| {
        serde_json::json!({
            "type": { "name": "Blocks" },
            "inwardIssue": { "key": inward },
            "outwardIssue": { "key": outward },
        })
    };
    assert_eq!(bodies, [body("ACME-5", "ACME-34"), body("ACME-34", "ACME-5")]);
    let removed = |r: &&String| r.starts_with("DELETE /rest/api/3/issueLink/10001\n\n");
    assert!(seen.iter().any(|r| removed(&r)), "with no body: {seen:?}");
}

#[test]
fn comments_whose_parents_loop_are_all_kept() {
    let dto = |id: &str, parent: Option<u64>| CommentDto {
        id: id.into(),
        author: None,
        body: json!({ "type": "doc", "version": 1, "content": [] }),
        created: "2026-09-03T08:00:00.000+0000".into(),
        parent_id: parent,
    };
    let read = map::comments(&[dto("1", Some(2)), dto("2", Some(1)), dto("3", Some(1))]);
    let mut ids: Vec<&str> = read
        .iter()
        .flat_map(|c| std::iter::once(c).chain(c.thread.iter().flat_map(|t| &t.replies)))
        .map(|c| c.id.as_str())
        .collect();
    ids.sort();
    assert_eq!(ids, ["1", "2", "3"], "each comment once, none lost");
}

#[tokio::test]
async fn actions_are_read_in_one_go_and_the_session_once() {
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    assert!(p.capabilities().supports(Capability::Actions));
    let key = IssueKey::parse("ACME-5");
    let subtasks = vec![IssueKey::parse("ACME-50"), IssueKey::parse("ACME-51")];
    let open = [IssueAction::Watch, IssueAction::Vote, IssueAction::Delete { subtasks }];
    for _ in 0..2 {
        assert_eq!(p.actions(&key).await.unwrap(), open);
    }
    let asked =
        |path: &str| jira.seen.lock().unwrap().iter().filter(|r| r.starts_with(path)).count();
    let permissions = "issueKey=ACME-5&permissions=DELETE_ISSUES%2CADMINISTER [";
    assert_eq!(asked(&format!("/rest/api/3/mypermissions?{permissions}")), 2);
    let fields = "watches%2Cvotes%2Csubtasks%2Cissuetype%2Creporter%2Cresolution%2CsoftArchived [";
    assert_eq!(asked(&format!("/rest/api/3/issue/ACME-5?fields={fields}")), 2);
    assert_eq!((asked("/rest/api/3/configuration"), asked("/rest/api/3/myself")), (1, 1));
    assert_eq!(asked(""), 6, "and nothing else");
    let gone = p.actions(&IssueKey::parse("ACME-404")).await;
    assert_eq!(gone, Err(DomainError::NotFound("No such thing".into())));
}

/// The writes `actions` sent, each with its body, the credentials left out.
async fn acted(flavor: JiraFlavor, actions: &[IssueAction]) -> Vec<String> {
    let jira = fake_jira(None).await;
    let p = JiraProvider::new(JiraSettings { flavor, ..settings(&jira) });
    for action in actions {
        p.act(&IssueKey::parse("ACME-5"), action).await.unwrap();
    }
    let seen = jira.seen.lock().unwrap().clone();
    let writes = seen.iter().filter(|r| !r.starts_with('/'));
    writes.map(|r| r.rsplit_once('\n').unwrap().0.trim_end().to_string()).collect()
}

#[tokio::test]
async fn each_action_sends_what_jira_expects() {
    use IssueAction::*;
    let subtasks = vec![IssueKey::parse("ACME-50")];
    let all = [
        Watch,
        Unwatch,
        Vote,
        Unvote,
        Archive { subtasks: subtasks.clone() },
        Unarchive,
        Delete { subtasks: vec![] },
        Delete { subtasks },
    ];
    let issue = "/rest/api/3/issue";
    assert_eq!(
        acted(JiraFlavor::Cloud, &all).await,
        [
            format!("POST {issue}/ACME-5/watchers\n\"557058:colin\""),
            format!("DELETE {issue}/ACME-5/watchers?accountId=557058%3Acolin"),
            format!("POST {issue}/ACME-5/votes"),
            format!("DELETE {issue}/ACME-5/votes"),
            format!("PUT {issue}/archive\n{{\"issueIdsOrKeys\":[\"ACME-5\"]}}"),
            format!("PUT {issue}/unarchive\n{{\"issueIdsOrKeys\":[\"ACME-5\"]}}"),
            format!("DELETE {issue}/ACME-5"),
            format!("DELETE {issue}/ACME-5?deleteSubtasks=true"),
        ]
    );
    assert_eq!(
        acted(JiraFlavor::DataCenter, &[Watch, Unwatch]).await,
        [
            "POST /rest/api/2/issue/ACME-5/watchers\n\"colin\"",
            "DELETE /rest/api/2/issue/ACME-5/watchers?username=colin",
        ]
    );
}

#[tokio::test]
async fn an_archive_refused_inside_a_200_is_a_failure() {
    let jira = fake_jira(None).await;
    let archive = IssueAction::Archive { subtasks: vec![] };
    let refused = provider(&jira).act(&IssueKey::parse("ACME-50"), &archive).await;
    assert_eq!(refused, Err(DomainError::Conflict("Issue is subtask.".into())));
}

#[tokio::test]
async fn what_jira_never_does_is_unsupported() {
    use IssueAction::*;
    let jira = fake_jira(None).await;
    let p = provider(&jira);
    for never in [Close(None), Reopen, Lock, Unlock, Pin, Unpin] {
        let refused = p.act(&IssueKey::parse("ACME-5"), &never).await;
        assert_eq!(refused, Err(DomainError::Unsupported(Capability::Actions)), "{never:?}");
    }
    assert_eq!(jira.seen.lock().unwrap().len(), 0, "nothing sent");
}
