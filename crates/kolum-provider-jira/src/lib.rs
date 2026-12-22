//! The Jira adapter: Cloud's REST v3 and Agile 1.0 APIs, with the paths and
//! authentication switching to v2 and a Bearer token on Data Center.
//!
//! Reads and writes: transitions, assigning, comments, edits, creating
//! and cloning. Data Center's rich text is wiki markup, read by `wiki` and
//! written as Markdown until it has a writer of its own.

mod actions;
mod adf;
mod client;
mod dto;
mod external;
pub mod jql;
mod map;
mod settings;
mod wiki;

pub use settings::{JiraFlavor, JiraSettings};

use async_trait::async_trait;
use client::{Client, Method};
use dto::*;
use kolum_domain::*;
use map::Ctx;
use serde_json::json;
use time::OffsetDateTime;
use tokio::sync::OnceCell;

const AGILE: &str = "/rest/agile/1.0";
const PAGE: u64 = 100;
const SEARCH_PAGE: u64 = 50;
/// How long an extra may hold back what it comes with: the development
/// panel an issue's opening, the starred filters the list of boards.
const EXTRA_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// What a card, the picker and the detail need. Custom fields are added
/// once known; `*all` would also bring every plugin's fields on every card.
const FIELDS: &str = "summary,issuetype,status,priority,assignee,reporter,labels,parent,subtasks,\
                      issuelinks,created,updated,duedate,description,timeoriginalestimate,attachment";

pub struct JiraProvider {
    client: Client,
    settings: JiraSettings,
    ctx: OnceCell<Ctx>,
    /// The site's id for Atlassian's GraphQL gateway.
    cloud: OnceCell<String>,
    session: OnceCell<actions::Session>,
    /// What each board shows of its filter, by board id, as last read.
    scopes: std::sync::Mutex<std::collections::HashMap<String, jql::Scope>>,
    /// Each board's cutoff for completed issues, by board id, once the
    /// private API answered or refused it.
    cutoffs: std::sync::Mutex<std::collections::HashMap<String, Option<String>>>,
    /// Each filter's JQL, by its id, as last read.
    filters: std::sync::Mutex<std::collections::HashMap<String, String>>,
}

/// The web issue view's field layout for one issue, and the fields its
/// user pinned in the project: Atlassian's GraphQL, the only place they are.
const LAYOUT_QUERY: &str = "query KolumFieldLayout($cloudId: ID!, $key: String!, $project: String!) { jira { issueByKey(key: $key, cloudId: $cloudId) { fieldsByContainerTypes(containerTypes: [CONTENT, PRIMARY, SECONDARY]) @optIn(to: \"JiraIssueFieldsByContainerTypes\") { ... on JiraIssueFieldsByContainerTypes { containerFields { containerType fields { edges { node { fieldId name type } } } } } ... on QueryError { message } } } userPreferences(cloudId: $cloudId) { issueViewPinnedFields(projectKey: $project) } } }";

impl JiraProvider {
    pub fn new(settings: JiraSettings) -> Self {
        JiraProvider {
            client: Client::new(&settings.base_url, &settings.auth),
            settings,
            ctx: OnceCell::new(),
            cloud: OnceCell::new(),
            session: OnceCell::new(),
            scopes: Default::default(),
            cutoffs: Default::default(),
            filters: Default::default(),
        }
    }

    /// From a profile's settings, the token resolved from the file, the
    /// command or `$KOLUM_TOKEN`.
    pub fn from_profile(table: &toml::Table) -> std::result::Result<Self, String> {
        let settings = settings::parse(table, std::env::var("KOLUM_TOKEN").ok())?;
        Ok(Self::new(settings))
    }

    /// The board the profile names, if it names one.
    pub fn board_id(&self) -> Option<BoardId> {
        self.settings.board.map(|b| BoardId::new(b.to_string()))
    }

    /// Rich text as this Jira takes it: ADF on Cloud, wiki markup on Data
    /// Center.
    fn rich(&self, rt: &RichText) -> serde_json::Value {
        match self.settings.flavor {
            JiraFlavor::Cloud => adf::from_rich_text(rt),
            JiraFlavor::DataCenter => json!(wiki::from_rich_text(rt)),
        }
    }

    /// A comment sent to `path`, a new one or an edit, and the comment
    /// Jira sends back.
    async fn send_comment(
        &self,
        method: Method,
        path: &str,
        payload: &serde_json::Value,
    ) -> Result<Comment> {
        let dto = self.client.send(method, path, payload).await?;
        let dto: CommentDto =
            serde_json::from_value(dto).map_err(|e| DomainError::Transport(e.to_string()))?;
        map::comment(&dto)
            .ok_or_else(|| DomainError::Transport("Jira sent back an unreadable comment".into()))
    }

    /// How this Jira names a user: Cloud by account id, Data Center by
    /// user name, called `server` there: `name` in a body, `username` in a
    /// query.
    fn user_key(&self, server: &'static str) -> &'static str {
        match self.settings.flavor {
            JiraFlavor::Cloud => "accountId",
            JiraFlavor::DataCenter => server,
        }
    }

    /// The members of an edit, each in the field Jira writes it by.
    fn member_fields(&self, update: &IssueUpdate) -> serde_json::Map<String, serde_json::Value> {
        let mut fields = serde_json::Map::new();
        if let Some(title) = &update.title {
            fields.insert("summary".into(), json!(title));
        }
        if let Some(description) = &update.description {
            fields.insert("description".into(), self.rich(description));
        }
        if let Some(labels) = &update.labels {
            fields.insert("labels".into(), json!(labels));
        }
        if let Some(priority) = &update.priority {
            fields.insert("priority".into(), json!({ "name": priority.name }));
        }
        fields
    }

    fn api(&self) -> &'static str {
        self.settings.flavor.api()
    }

    /// What the GitLab, GitHub and Bitbucket apps sent Jira about the
    /// issue: the panel's summary, then a detail call for each app and
    /// kind it counts. The panel knows an issue by its number only.
    async fn development(&self, key: &IssueKey) -> Result<Vec<ExternalLink>> {
        const PANEL: &str = "/rest/dev-status/1.0/issue";
        let issue: IdOnly = self
            .client
            .get(&format!("{}/issue/{key}", self.api()), &[("fields", "id".into())])
            .await?;
        let summary: external::Summary =
            self.client.get(&format!("{PANEL}/summary"), &[("issueId", issue.id.clone())]).await?;
        let path = format!("{PANEL}/detail");
        // All at once; one that fails costs only what it would have brought.
        let details = external::wanted(&summary).into_iter().map(|(instance, kind)| {
            let query = [
                ("issueId", issue.id.clone()),
                ("applicationType", instance),
                ("dataType", kind.to_string()),
            ];
            let path = &path;
            async move {
                let detail = self.client.get::<external::Detail>(path, &query).await;
                detail.inspect_err(|e| tracing::warn!("{kind} of {key}: {e}")).ok()
            }
        });
        let details = futures_util::future::join_all(details).await;
        Ok(details.iter().flatten().flat_map(external::development).collect())
    }

    /// The custom field ids and names, and the priorities' order, read
    /// once per session.
    async fn ctx(&self) -> Result<&Ctx> {
        self.ctx
            .get_or_try_init(|| async {
                let paths = (format!("{}/field", self.api()), format!("{}/priority", self.api()));
                let (fields, priorities) = tokio::join!(
                    self.client.get::<Vec<FieldDto>>(&paths.0, &[]),
                    self.client.get::<Vec<NamedDto>>(&paths.1, &[]),
                );
                let fields = fields?;
                Ok(Ctx {
                    base_url: self.settings.base_url.clone(),
                    fields: map::detect_fields(&fields, &self.settings.fields),
                    names: map::custom_names(&fields),
                    schemas: map::schemas(&fields),
                    priorities: map::priorities(
                        priorities.inspect_err(|e| {
                            tracing::info!("priorities: {e}; ranked by their names")
                        }),
                    ),
                })
            })
            .await
    }

    /// The fields read into the issue's members, without failing: what the
    /// profile forces when Jira's list of fields cannot be read, so moving a
    /// card or `E` still work.
    async fn known(&self) -> map::FieldIds {
        match self.ctx().await {
            Ok(ctx) => ctx.fields.clone(),
            Err(_) => map::detect_fields(&[], &self.settings.fields),
        }
    }

    /// What the board shows of its filter: as last read with the board, or
    /// read now when the board itself was not.
    async fn scope(&self, id: &BoardId) -> Result<jql::Scope> {
        let known = self.scopes.lock().unwrap().get(id.as_str()).cloned();
        if let Some(scope) = known {
            return Ok(scope);
        }
        let config_path = format!("{AGILE}/board/{id}/configuration");
        let (config, done_cutoff) = tokio::join!(
            self.client.get::<BoardConfigDto>(&config_path, &[]),
            self.known_done_cutoff(id),
        );
        Ok(self.remember_scope(id, &config?, done_cutoff))
    }

    fn remember_scope(
        &self,
        id: &BoardId,
        config: &BoardConfigDto,
        done_cutoff: Option<String>,
    ) -> jql::Scope {
        let last = config.column_config.columns.last();
        let scope = jql::Scope {
            sub_query: config.sub_query.as_ref().map(|q| q.query.clone()),
            done_cutoff,
            done_statuses: last
                .map_or(vec![], |c| c.statuses.iter().map(|s| s.id.clone()).collect()),
        };
        self.scopes.lock().unwrap().insert(id.to_string(), scope.clone());
        scope
    }

    async fn filter(&self, id: &str) -> Result<FilterDto> {
        let dto: FilterDto = self.client.get(&format!("{}/filter/{id}", self.api()), &[]).await?;
        self.filters.lock().unwrap().insert(id.into(), dto.jql.clone());
        Ok(dto)
    }

    /// The filter's JQL: as last read with the filter, or read now.
    async fn filter_jql(&self, id: &str) -> Result<String> {
        let known = self.filters.lock().unwrap().get(id).cloned();
        match known {
            Some(jql) => Ok(jql),
            None => Ok(self.filter(id).await?.jql),
        }
    }

    /// The keys of the filter's issues, in the order of its JQL: the first
    /// `FILTER_MAX`, all that is loaded of it.
    async fn filter_keys(&self, id: &str) -> Result<Vec<IssueKey>> {
        let jql = self.filter_jql(id).await?;
        let mut keys = vec![];
        let mut token = None;
        loop {
            let (page, next) =
                self.search_page::<KeyOnly>(&jql, "key".into(), KEY_PAGE, token).await?;
            keys.extend(page.into_iter().map(|i| IssueKey::parse(i.key)));
            token = next;
            if token.is_none() || keys.len() >= FILTER_MAX {
                return Ok(keys);
            }
        }
    }

    /// The filters the user starred; none when Jira does not give them, or
    /// not in time.
    async fn starred_filters(&self) -> Vec<FilterDto> {
        let path = format!("{}/filter/favourite", self.api());
        let read = tokio::time::timeout(EXTRA_WAIT, self.client.get(&path, &[])).await;
        read.unwrap_or_else(|_| Err(DomainError::Transport("no answer in time".into())))
            .inspect_err(|e| tracing::warn!("the starred filters: {e}"))
            .unwrap_or_default()
    }

    /// A page of the board's issues; with `changed`, those updated from
    /// its first time to its second.
    async fn board_page(
        &self,
        id: &BoardId,
        changed: Option<(OffsetDateTime, OffsetDateTime)>,
        token: Option<PageToken>,
    ) -> Result<Page<Issue>> {
        if let Some(filter) = map::filter_id(id) {
            let jql = match changed {
                Some((since, now)) => jql::filter_since(filter, since, now),
                None => self.filter_jql(filter).await?,
            };
            return self.issue_page(&jql, PAGE, token).await;
        }
        let mut query = vec![
            ("startAt", start_at(&token)),
            ("maxResults", PAGE.to_string()),
            ("fields", self.board_fields().await?),
        ];
        let scope = self.scope(id).await?;
        let changed = changed.map(|(since, now)| jql::updated_since(since, now));
        query.extend(jql::board_issues(&scope, changed).map(|jql| ("jql", jql)));
        let page: OffsetPage =
            self.client.get(&format!("{AGILE}/board/{id}/issue"), &query).await?;
        Ok(Page { next: offset_page(&page), items: self.issues(&page.issues).await? })
    }

    async fn agile_boards(&self) -> Result<Vec<BoardSummary>> {
        let mut out = vec![];
        loop {
            let query = [("startAt", out.len().to_string()), ("maxResults", "50".to_string())];
            let page: BoardPage = self.client.get(&format!("{AGILE}/board"), &query).await?;
            let last = page.is_last || page.values.is_empty();
            out.extend(page.values.iter().map(map::summary));
            if last {
                return Ok(out);
            }
        }
    }

    /// The board's cutoff: the private API is asked until it answers or
    /// refuses, then not again in the session; a failure that may pass is
    /// asked again on the next sync.
    async fn known_done_cutoff(&self, id: &BoardId) -> Option<String> {
        let known = self.cutoffs.lock().unwrap().get(id.as_str()).cloned();
        if let Some(cutoff) = known {
            return cutoff;
        }
        let cutoff = self.done_cutoff(id).await.ok()?;
        self.cutoffs.lock().unwrap().insert(id.to_string(), cutoff.clone());
        cutoff
    }

    /// shortcut: "hide completed issues older than" is only in the private
    /// greenhopper API; read at best, the sub-filter alone when it does not
    /// answer. Read it from the public API if Atlassian ever puts it there.
    /// `Ok(None)` when it has none, or the API refuses (401, 403, 404).
    async fn done_cutoff(&self, id: &BoardId) -> Result<Option<String>> {
        let query = [("rapidViewId", id.to_string())];
        let path = "/rest/greenhopper/1.0/rapidviewconfig/editmodel.json";
        match self.client.get::<EditModelDto>(path, &query).await {
            Ok(model) => Ok(model.old_done_issues_cutoff),
            Err(e @ (DomainError::Unauthorized(_) | DomainError::NotFound(_))) => {
                tracing::info!("{path}: {e}; completed issues kept");
                Ok(None)
            }
            Err(e) => {
                tracing::info!("{path}: {e}; asked again on the next sync");
                Err(e)
            }
        }
    }

    /// A board page's fields: on Cloud without the description, which the
    /// Agile API sends as wiki markup; the issue's own read and the bulk read
    /// bring it whole.
    async fn board_fields(&self) -> Result<String> {
        let all = self.fields_param().await?;
        Ok(match self.settings.flavor {
            JiraFlavor::Cloud => {
                all.split(',').filter(|f| *f != "description").collect::<Vec<_>>().join(",")
            }
            JiraFlavor::DataCenter => all,
        })
    }

    async fn fields_param(&self) -> Result<String> {
        let ids = &self.ctx().await?.fields;
        let extra = [&ids.estimate, &ids.sprint, &ids.epic_link].into_iter().flatten();
        Ok(std::iter::once(FIELDS.to_string()).chain(extra.cloned()).collect::<Vec<_>>().join(","))
    }

    async fn issues(&self, dtos: &[IssueDto]) -> Result<Vec<Issue>> {
        let ctx = self.ctx().await?;
        dtos.iter().map(|d| map::issue(d, ctx)).collect()
    }

    /// Every `@name` resolved to account ids, for JQL.
    async fn assignee_ids(&self, query: &Query) -> Result<Vec<String>> {
        let Query::Filter(filter) = query else { return Ok(vec![]) };
        let mut ids = vec![];
        for sel in &filter.assignees {
            if let UserSel::Named(name) = sel {
                ids.extend(self.find_users(name).await?.into_iter().map(|u| u.id.0));
            }
        }
        Ok(ids)
    }
}

/// The reasons in a 207 answer to a rank, if any issue was refused.
pub fn rank_errors(answer: &serde_json::Value) -> Option<String> {
    let refused: Vec<String> = answer["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["status"].as_u64().is_some_and(|s| s >= 300))
        .flat_map(|e| e["errors"].as_array().cloned().unwrap_or_default())
        .filter_map(|m| m.as_str().map(String::from))
        .collect();
    (!refused.is_empty()).then(|| refused.join("; "))
}

fn offset_page<I>(page: &OffsetPage<I>) -> Option<PageToken> {
    let next = page.start_at + page.issues.len() as u64;
    (!page.issues.is_empty() && next < page.total).then(|| PageToken(next.to_string()))
}

/// The time a page of changes is counted to, and Jira's own token: the
/// first page's time, carried in the tokens of the pages after it.
fn counted_to(token: Option<PageToken>) -> (OffsetDateTime, Option<PageToken>) {
    let carried = token.as_ref().and_then(|t| {
        let (at, jira) = t.0.split_once(':')?;
        let at = OffsetDateTime::from_unix_timestamp_nanos(at.parse().ok()?).ok()?;
        Some((at, PageToken(jira.into())))
    });
    match carried {
        Some((at, jira)) => (at, Some(jira)),
        None => (OffsetDateTime::now_utc(), token),
    }
}

/// Jira's token, carrying the time [`counted_to`] reads back, to the
/// nanosecond: a second less may count one minute less.
fn carrying(at: OffsetDateTime, next: PageToken) -> PageToken {
    PageToken(format!("{}:{}", at.unix_timestamp_nanos(), next.0))
}

fn start_at(token: &Option<PageToken>) -> String {
    token.as_ref().map_or("0".into(), |t| t.0.clone())
}

#[async_trait]
impl BoardSource for JiraProvider {
    /// The boards, then the filters the user starred: without those when
    /// Jira does not give them.
    async fn boards(&self) -> Result<Vec<BoardSummary>> {
        let (boards, starred) = tokio::join!(self.agile_boards(), self.starred_filters());
        let mut boards = boards?;
        boards.extend(starred.iter().map(map::filter_summary));
        Ok(boards)
    }

    async fn board(&self, id: &BoardId) -> Result<Board> {
        if let Some(filter) = map::filter_id(id) {
            return Ok(Board::of_filter(id.clone(), self.filter(filter).await?.name));
        }
        let (summary_path, config_path) =
            (format!("{AGILE}/board/{id}"), format!("{AGILE}/board/{id}/configuration"));
        let (summary, config, done_cutoff) = tokio::join!(
            self.client.get::<BoardDto>(&summary_path, &[]),
            self.client.get::<BoardConfigDto>(&config_path, &[]),
            self.known_done_cutoff(id),
        );
        let (summary, config) = (summary?, config?);
        self.remember_scope(id, &config, done_cutoff);
        Ok(map::board(&summary, &config))
    }

    /// shortcut: one page of 50, past which a board has more sprints planned
    /// than anyone picks from; page like `boards` if that changes.
    async fn sprints(&self, board: &BoardId) -> Result<Vec<Sprint>> {
        let query = [("state", "active,future".to_string()), ("maxResults", "50".to_string())];
        let page: SprintPage =
            self.client.get(&format!("{AGILE}/board/{board}/sprint"), &query).await?;
        Ok(page.values.into_iter().map(|s| Sprint { id: s.id.to_string(), name: s.name }).collect())
    }

    /// What changed since `since` is counted to the time of the first page,
    /// carried in the token: each page asks the same JQL, as Jira's cursor
    /// is the query's. A `since` still to come, a clock set back, tells
    /// nothing: the whole board is read.
    async fn board_issues(
        &self,
        id: &BoardId,
        since: Option<OffsetDateTime>,
        token: Option<PageToken>,
    ) -> Result<Page<Issue>> {
        let (at, token) = counted_to(token);
        let since = since.filter(|since| *since <= at);
        let mut page = self.board_page(id, since.map(|since| (since, at)), token).await?;
        // Back, so Jira counted the window before now: past the margin, it
        // may start after `since`.
        if since.is_some() && OffsetDateTime::now_utc() - at > jql::MARGIN {
            return Err(DomainError::Incomplete(format!(
                "the changes took over {} minutes to page through",
                jql::MARGIN.whole_minutes()
            )));
        }
        page.next = page.next.map(|next| carrying(at, next));
        Ok(page)
    }

    /// Only the keys, a thousand to a page, in the board's scope.
    async fn board_keys(&self, id: &BoardId) -> Result<Vec<IssueKey>> {
        if let Some(filter) = map::filter_id(id) {
            return self.filter_keys(filter).await;
        }
        let scope = self.scope(id).await?;
        let jql = jql::board_issues(&scope, None);
        let mut keys = vec![];
        loop {
            let mut query = vec![
                ("startAt", keys.len().to_string()),
                ("maxResults", KEY_PAGE.to_string()),
                ("fields", "key".to_string()),
            ];
            query.extend(jql.clone().map(|jql| ("jql", jql)));
            let page: OffsetPage<KeyOnly> =
                self.client.get(&format!("{AGILE}/board/{id}/issue"), &query).await?;
            let last = offset_page(&page).is_none();
            keys.extend(page.issues.into_iter().map(|i| IssueKey::parse(i.key)));
            if last {
                return Ok(keys);
            }
        }
    }
}

#[derive(serde::Deserialize)]
struct WithChangelog {
    changelog: Option<Histories>,
}

#[derive(serde::Deserialize)]
struct Histories {
    histories: Vec<HistoryDto>,
}

#[derive(serde::Deserialize)]
struct IdOnly {
    id: String,
}

/// The most keys Jira gives in one page of a board or of a search.
const KEY_PAGE: u64 = 1000;

/// The most keys Jira's bulkfetch takes in one request.
const BULK_FETCH_MAX: usize = 100;

/// Jira Cloud's bulk read: each issue with its `comment` field and its
/// changelog, read one by one; and the keys it refused.
#[derive(serde::Deserialize)]
struct BulkFetch {
    issues: Vec<serde_json::Value>,
    #[serde(default, rename = "issueErrors")]
    issue_errors: Vec<serde_json::Value>,
}

#[derive(serde::Deserialize)]
struct BulkIssue {
    #[serde(flatten)]
    issue: IssueDto,
    changelog: Option<Histories>,
}

#[async_trait]
impl IssueReader for JiraProvider {
    async fn issue(&self, key: &IssueKey) -> Result<Issue> {
        let ctx = self.ctx().await?;
        let dto: IssueDto = self
            .client
            .get(&format!("{}/issue/{key}", self.api()), &[("fields", "*all".into())])
            .await?;
        map::issue(&dto, ctx)
    }

    /// Every page of the issues whose parent it is, in the board's order.
    async fn children(&self, key: &IssueKey) -> Result<Vec<IssueRef>> {
        let query = Query::Native(format!("parent = {} ORDER BY rank", jql::quote(key.as_str())));
        let mut out = vec![];
        let mut token = None;
        loop {
            let page = self.search_jql(&query, token).await?;
            out.extend(page.items.iter().map(Issue::as_ref));
            match page.next {
                Some(next) => token = Some(next),
                None => return Ok(out),
            }
        }
    }

    /// The development panel's items, then the remote links, each source
    /// failing on its own: an error only when neither answers. The panel's
    /// API is undocumented, and the issue's opening waits on it: it gets
    /// `EXTRA_WAIT`.
    async fn external_links(&self, key: &IssueKey) -> Result<Vec<ExternalLink>> {
        let path = format!("{}/issue/{key}/remotelink", self.api());
        let (remote, development) = tokio::join!(
            self.client.get::<Vec<external::RemoteLink>>(&path, &[]),
            tokio::time::timeout(EXTRA_WAIT, self.development(key)),
        );
        let development =
            development.unwrap_or_else(|_| Err(DomainError::Transport("no answer in time".into())));
        let soft = |read: Result<Vec<ExternalLink>>, what: &str| {
            read.inspect_err(|e| tracing::warn!("{what} of {key}: {e}")).ok()
        };
        let remote = soft(remote.map(|r| external::remote(&r)), "the remote links");
        let development = soft(development, "the development panel");
        if remote.is_none() && development.is_none() {
            return Err(DomainError::Transport(format!("no external link of {key} could be read")));
        }
        let all = development.into_iter().flatten().chain(remote.into_iter().flatten());
        Ok(external::shown(all.collect()))
    }

    /// Cloud only: Data Center has no GraphQL gateway.
    async fn field_layout(&self, key: &IssueKey) -> Result<FieldLayout> {
        if self.settings.flavor == JiraFlavor::DataCenter {
            return Err(DomainError::Unsupported(Capability::CustomFields));
        }
        let cloud = self
            .cloud
            .get_or_try_init(|| async {
                let info: serde_json::Value = self.client.get("/_edge/tenant_info", &[]).await?;
                info["cloudId"].as_str().map(String::from).ok_or_else(|| {
                    DomainError::Transport("the site did not say its cloud id".into())
                })
            })
            .await?;
        let project = key.project().unwrap_or_default();
        let body = json!({
            "operationName": "KolumFieldLayout",
            "query": LAYOUT_QUERY,
            "variables": { "cloudId": cloud, "key": key.as_str(), "project": project },
        });
        let response = self.client.send(Method::POST, "/gateway/api/graphql", &body).await?;
        map::field_layout(&response, &self.ctx().await?.fields)
    }

    async fn comments(&self, key: &IssueKey) -> Result<Vec<Comment>> {
        let query = [("orderBy", "created".to_string()), ("maxResults", PAGE.to_string())];
        let page: CommentPage =
            self.client.get(&format!("{}/issue/{key}/comment", self.api()), &query).await?;
        Ok(map::comments(&page.comments))
    }

    /// `BULK_FETCH_MAX` at a time, in turns, each handed on as it comes.
    async fn issues_in_full(
        &self,
        keys: &[IssueKey],
        read: &mut (dyn FnMut(Vec<IssueInFull>) + Send),
    ) -> Result<()> {
        let ctx = self.ctx().await?;
        let path = format!("{}/issue/bulkfetch", self.api());
        for batch in keys.chunks(BULK_FETCH_MAX) {
            let body = json!({
                "issueIdsOrKeys": batch.iter().map(IssueKey::as_str).collect::<Vec<_>>(),
                "fields": ["*all"],
                "expand": ["changelog"],
            });
            read(read_bulk(self.client.send(Method::POST, &path, &body).await?, ctx)?);
        }
        Ok(())
    }

    async fn activity(&self, key: &IssueKey) -> Result<Vec<ActivityEntry>> {
        let query = [("fields", "summary".to_string()), ("expand", "changelog".to_string())];
        let dto: WithChangelog =
            self.client.get(&format!("{}/issue/{key}", self.api()), &query).await?;
        let histories = dto.changelog.map(|c| c.histories).unwrap_or_default();
        Ok(histories.iter().filter_map(map::activity).collect())
    }
}

#[async_trait]
impl IssueSearch for JiraProvider {
    /// Jira's `text ~` never matches a key: a query that is only a key also
    /// looks that issue up, and puts it first.
    async fn search(&self, query: &Query, token: Option<PageToken>) -> Result<Page<Issue>> {
        let key = match (query, &token) {
            (Query::Filter(f), None) if !f.has_fields() => {
                f.text.as_deref().and_then(jql::issue_key)
            }
            _ => None,
        };
        let mut page = self.search_jql(query, token).await?;
        let Some(key) = key else { return Ok(page) };
        match self.issue(&key).await {
            Ok(issue) => {
                page.items.retain(|i| i.key != issue.key);
                page.items.insert(0, issue);
            }
            Err(DomainError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        Ok(page)
    }
}

impl JiraProvider {
    async fn search_jql(&self, query: &Query, token: Option<PageToken>) -> Result<Page<Issue>> {
        match self.jql(query).await? {
            Some(jql) => self.issue_page(&jql, SEARCH_PAGE, token).await,
            None => Ok(Page { items: vec![], next: None }),
        }
    }

    async fn issue_page(
        &self,
        jql: &str,
        max: u64,
        token: Option<PageToken>,
    ) -> Result<Page<Issue>> {
        let (dtos, next) = self.search_page(jql, self.fields_param().await?, max, token).await?;
        Ok(Page { items: self.issues(&dtos).await?, next })
    }

    /// One page of a JQL search, `max` issues at most, each with `fields`.
    async fn search_page<I: serde::de::DeserializeOwned>(
        &self,
        jql: &str,
        fields: String,
        max: u64,
        token: Option<PageToken>,
    ) -> Result<(Vec<I>, Option<PageToken>)> {
        let mut params =
            vec![("jql", jql.to_string()), ("maxResults", max.to_string()), ("fields", fields)];
        match self.settings.flavor {
            JiraFlavor::Cloud => {
                params.extend(token.map(|t| ("nextPageToken", t.0)));
                let page: TokenPage<I> =
                    self.client.get(&format!("{}/search/jql", self.api()), &params).await?;
                Ok((page.issues, page.next_page_token.map(PageToken)))
            }
            JiraFlavor::DataCenter => {
                params.push(("startAt", start_at(&token)));
                let page: OffsetPage<I> =
                    self.client.get(&format!("{}/search", self.api()), &params).await?;
                let next = offset_page(&page);
                Ok((page.issues, next))
            }
        }
    }

    /// The query in JQL; none when it names only people who are nobody,
    /// so nothing can match.
    async fn jql(&self, query: &Query) -> Result<Option<String>> {
        let filter = match query {
            Query::Native(jql) => return Ok(Some(jql.clone())),
            Query::Filter(filter) => filter,
        };
        let ids = self.assignee_ids(query).await?;
        let only_names = !filter.assignees.is_empty()
            && filter.assignees.iter().all(|s| matches!(s, UserSel::Named(_)));
        Ok((!only_names || !ids.is_empty()).then(|| jql::filter(filter, &ids)))
    }
}

#[async_trait]
impl IssueWriter for JiraProvider {
    async fn editable_fields(&self, key: &IssueKey) -> Result<Vec<EditableField>> {
        let meta: EditMetaDto =
            self.client.get(&format!("{}/issue/{key}/editmeta", self.api()), &[]).await?;
        let ctx = self.ctx().await.ok();
        let order = ctx.map_or(&[][..], |c| &c.priorities);
        Ok(map::editable_fields(&meta, &self.known().await, self.settings.flavor, order))
    }

    async fn transitions(&self, key: &IssueKey) -> Result<Vec<Transition>> {
        let query = [("expand", "transitions.fields".to_string())];
        let page: TransitionPage =
            self.client.get(&format!("{}/issue/{key}/transitions", self.api()), &query).await?;
        let known = self.known().await;
        Ok(page.transitions.iter().map(|t| map::transition(t, &known)).collect())
    }

    async fn transition(&self, key: &IssueKey, transition: &TransitionId) -> Result<()> {
        let body = json!({ "transition": { "id": transition.as_str() } });
        self.client
            .send(Method::POST, &format!("{}/issue/{key}/transitions", self.api()), &body)
            .await
            .map(drop)
    }

    /// Cloud names a user by account id, Data Center by user name; `null`
    /// unassigns either way.
    async fn assign(&self, key: &IssueKey, user: Option<&UserId>) -> Result<()> {
        let body = json!({ self.user_key("name"): user.map(|u| u.as_str()) });
        self.client
            .send(Method::PUT, &format!("{}/issue/{key}/assignee", self.api()), &body)
            .await
            .map(drop)
    }

    async fn comment(&self, key: &IssueKey, body: RichText) -> Result<Comment> {
        let payload = json!({ "body": self.rich(&body) });
        self.send_comment(Method::POST, &format!("{}/issue/{key}/comment", self.api()), &payload)
            .await
    }

    /// Whom the comment is shown to is read first and sent again: an
    /// update without it may show a restricted comment to everyone.
    async fn edit_comment(&self, key: &IssueKey, id: &str, body: &str) -> Result<Comment> {
        let path = format!("{}/issue/{key}/comment/{id}", self.api());
        let now: serde_json::Value = self.client.get(&path, &[]).await?;
        let mut payload = json!({ "body": self.rich(&RichText::from_markdown(body)) });
        if let Some(visibility) = now.get("visibility").filter(|v| !v.is_null()) {
            payload["visibility"] = visibility.clone();
        }
        self.send_comment(Method::PUT, &path, &payload).await
    }

    async fn update(&self, key: &IssueKey, update: IssueUpdate) -> Result<()> {
        let mut fields = self.member_fields(&update);
        let ctx = self.ctx().await?;
        let user_key = self.user_key("name");
        for edit in &update.fields {
            let id = edit.provider_id.to_string();
            let schema = ctx
                .schemas
                .get(&id)
                .ok_or_else(|| DomainError::Transport(format!("Jira lists no field {id}")))?;
            let rich = |t: &RichText| self.rich(t);
            fields.insert(id, map::field_json(schema, edit.value.as_ref(), user_key, &rich));
        }
        if fields.is_empty() {
            return Ok(());
        }
        let body = json!({ "fields": fields });
        self.client.send(Method::PUT, &format!("{}/issue/{key}", self.api()), &body).await.map(drop)
    }

    async fn create(&self, new: NewIssue) -> Result<Issue> {
        let mut fields = json!({
            "project": { "key": new.project },
            "issuetype": { "name": new.kind.name },
            "summary": new.title,
        });
        if !new.description.is_empty() {
            fields["description"] = self.rich(&new.description);
        }
        if let Some(parent) = new.parent {
            fields["parent"] = json!({ "key": parent.as_str() });
        }
        let created = self
            .client
            .send(Method::POST, &format!("{}/issue", self.api()), &json!({ "fields": fields }))
            .await?;
        let key = created["key"]
            .as_str()
            .ok_or_else(|| DomainError::Transport("Jira created an issue with no key".into()))?;
        self.issue(&IssueKey::parse(key)).await
    }

    /// Jira's own rank, the board's order. It answers 207 when it refuses
    /// an issue, with the reason inside: that is a failure, not a success.
    async fn rank(&self, key: &IssueKey, rank: &Rank) -> Result<()> {
        let body = match rank {
            Rank::Before(other) => {
                json!({ "issues": [key.as_str()], "rankBeforeIssue": other.as_str() })
            }
            Rank::After(other) => {
                json!({ "issues": [key.as_str()], "rankAfterIssue": other.as_str() })
            }
        };
        let answer = self.client.send(Method::PUT, &format!("{AGILE}/issue/rank"), &body).await?;
        match rank_errors(&answer) {
            Some(why) => Err(DomainError::Conflict(why)),
            None => Ok(()),
        }
    }

    async fn link_types(&self) -> Result<Vec<LinkType>> {
        let page: LinkTypePage =
            self.client.get(&format!("{}/issueLinkType", self.api()), &[]).await?;
        Ok(page.issue_link_types.iter().map(map::link_type).collect())
    }

    async fn link(&self, key: &IssueKey, link: &NewLink) -> Result<()> {
        let path = format!("{}/issueLink", self.api());
        self.client.send(Method::POST, &path, &map::new_link(key, link)).await.map(|_| ())
    }

    async fn unlink(&self, _key: &IssueKey, id: &LinkId) -> Result<()> {
        let path = format!("{}/issueLink/{id}", self.api());
        self.client.delete(&path, &[]).await.map(|_| ())
    }

    async fn clone_issue(&self, key: &IssueKey) -> Result<Issue> {
        let source = self.issue(key).await?;
        let new = NewIssue {
            project: key.project().unwrap_or_default().into(),
            kind: source.kind,
            title: format!("CLONE - {}", source.title),
            description: source.description.unwrap_or_default(),
            parent: source.parent.map(|p| p.key),
        };
        self.create(new).await
    }
}

#[async_trait]
impl UserDirectory for JiraProvider {
    async fn me(&self) -> Result<User> {
        let dto: UserDto = self.client.get(&format!("{}/myself", self.api()), &[]).await?;
        Ok(map::user(&dto))
    }

    async fn find_users(&self, query: &str) -> Result<Vec<User>> {
        let param = match self.settings.flavor {
            JiraFlavor::Cloud => "query",
            JiraFlavor::DataCenter => "username",
        };
        let users: Vec<UserDto> = self
            .client
            .get(&format!("{}/user/search", self.api()), &[(param, query.to_string())])
            .await?;
        Ok(users.iter().map(map::user).collect())
    }

    async fn image(&self, url: &str) -> Result<Vec<u8>> {
        self.client.bytes(url).await
    }
}

impl Provider for JiraProvider {
    fn name(&self) -> &str {
        "jira"
    }

    fn issue_at(&self, url: &str) -> Option<IssueKey> {
        map::issue_at(&self.settings.base_url, url)
    }

    fn capabilities(&self) -> Capabilities {
        use Capability::*;
        Capabilities::new(
            [
                Sprints,
                Epics,
                Estimates,
                WipLimits,
                NativeQuery,
                CustomFields,
                Comments,
                Activity,
                Write,
                Images,
                Rank,
                ChangedSince,
                Links,
                ExternalLinks,
                Actions,
            ]
            .into_iter()
            // shortcut: Data Center's bulk read is not known; declare it there once one is.
            .chain((self.settings.flavor == JiraFlavor::Cloud).then_some(BulkRead))
            // shortcut: Data Center's `[~name]` mention is not written yet; declare it there once it is.
            .chain((self.settings.flavor == JiraFlavor::Cloud).then_some(Mentions)),
        )
    }
}

/// A bulkfetch's answer, one issue at a time: one of an odd shape, or one
/// Jira refused, costs only itself.
fn read_bulk(answer: serde_json::Value, ctx: &Ctx) -> Result<Vec<IssueInFull>> {
    let read: BulkFetch = serde_json::from_value(answer)
        .map_err(|e| DomainError::Transport(format!("bulkfetch: {e}")))?;
    for refused in &read.issue_errors {
        tracing::info!("not read in bulk: {refused}");
    }
    let one = |issue: serde_json::Value| {
        let bulk: BulkIssue = serde_json::from_value(issue).map_err(|e| e.to_string())?;
        in_full(&bulk, ctx).map_err(|e| format!("{}: {e}", bulk.issue.key))
    };
    let read = read.issues.into_iter().map(one);
    Ok(read
        .filter_map(|r| r.inspect_err(|e| tracing::warn!("left out of a bulk read: {e}")).ok())
        .collect())
}

/// One issue of a bulk read: its comments from its `comment` field, its
/// history from its changelog; the first page of each.
fn in_full(bulk: &BulkIssue, ctx: &Ctx) -> Result<IssueInFull> {
    let key = &bulk.issue.key;
    let comments = bulk.issue.fields.get("comment").and_then(|c| c["comments"].as_array());
    // One by one: a comment of an odd shape costs only itself.
    let comments = comments.into_iter().flatten().filter_map(|c| {
        serde_json::from_value::<CommentDto>(c.clone())
            .inspect_err(|e| tracing::warn!("a comment of {key} left out: {e}"))
            .ok()
    });
    let histories = bulk.changelog.as_ref().map_or(&[][..], |c| &c.histories[..]);
    Ok(IssueInFull {
        issue: map::issue(&bulk.issue, ctx)?,
        comments: map::comments(&comments.collect::<Vec<_>>()),
        activity: histories.iter().filter_map(map::activity).collect(),
    })
}

#[cfg(test)]
mod tests;
