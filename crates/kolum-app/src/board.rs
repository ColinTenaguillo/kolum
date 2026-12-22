use kolum_domain::{
    Board, BoardId, Capability, DomainError, Issue, IssueKey, Provider, Query, Result,
};
use time::OffsetDateTime;

/// A board and its cards, as last loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardSnapshot {
    pub board: Board,
    /// In the provider's order (its rank), which is the order of a column.
    pub issues: Vec<Issue>,
}

impl BoardSnapshot {
    /// Takes in changed issues: each replaces the one with its key, or
    /// joins the end when it is new. A sync may repeat an issue (Jira's
    /// `updated >=` has minute grain), which this makes harmless.
    pub fn merge(&mut self, changed: Vec<Issue>) {
        for issue in changed {
            match self.issues.iter_mut().find(|i| i.key == issue.key) {
                Some(old) => *old = issue,
                None => self.issues.push(issue),
            }
        }
    }

    /// In the order of `keys`, without what is not among them.
    pub fn order_by(&mut self, keys: &[kolum_domain::IssueKey]) {
        let mut by_key: std::collections::HashMap<_, _> =
            std::mem::take(&mut self.issues).into_iter().map(|i| (i.key.clone(), i)).collect();
        self.issues = keys.iter().filter_map(|k| by_key.remove(k)).collect();
    }

    /// A number alone, `12983`, read as that issue of the board's project,
    /// `ACME-12983`, written as its cards' keys are. Only when the board's
    /// project numbers its cards: a Jira board's does, a GitHub project
    /// board (`owner/7`) numbers none, its cards are in their repositories.
    pub fn qualify(&self, query: Query) -> Query {
        let Query::Filter(mut filter) = query else { return query };
        let number = filter
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
            .and_then(|t| t.parse().ok());
        let project = self.board.project.as_ref().map(|p| p.key.as_str());
        let sibling = project
            .and_then(|p| self.issues.iter().map(|i| &i.key).find(|k| k.project() == Some(p)));
        if let Some(key) = number.zip(sibling).and_then(|(n, sibling)| sibling.with_number(n)) {
            filter.text = Some(key.to_string());
        }
        Query::Filter(filter)
    }

    /// The cards of each column, left to right, as places in `issues`. A
    /// card whose status is in no column is not on the board, as in the
    /// web app.
    pub fn columns(&self) -> Vec<Vec<usize>> {
        let mut columns = vec![Vec::new(); self.board.columns.len()];
        for (n, issue) in self.issues.iter().enumerate() {
            if let Some(c) = self.board.column_of(&issue.status.id) {
                columns[c].push(n);
            }
        }
        columns
    }
}

/// The board's configuration and every page of its cards. `None` opens the
/// first board the provider lists.
pub async fn load_board(provider: &dyn Provider, id: Option<BoardId>) -> Result<BoardSnapshot> {
    let id = match id {
        Some(id) => id,
        None => first_board(provider).await?,
    };
    let board = provider.board(&id).await?;
    let issues = all_issues(provider, &id, None, board.most_issues()).await?;
    Ok(BoardSnapshot { board, issues })
}

/// Brings a cached snapshot up to date: the configuration again (it is
/// small and columns do change), and the issues updated since in the
/// board's order now, or every issue when the provider cannot tell which
/// changed, says it could not read them whole, or they fill the board's
/// cap: some may have been cut.
///
/// The order is read apart: a rank changes no issue's `updated`. An issue
/// that left the board goes with it; one that entered it unchanged is in
/// the order alone, and has the whole board read again.
pub async fn sync_board(
    provider: &dyn Provider,
    mut cached: BoardSnapshot,
    since: OffsetDateTime,
) -> Result<BoardSnapshot> {
    let id = cached.board.id.clone();
    cached.board = provider.board(&id).await?;
    let most = cached.board.most_issues();
    if provider.capabilities().supports(Capability::ChangedSince) {
        let read = tokio::try_join!(
            all_issues(provider, &id, Some(since), most),
            provider.board_keys(&id)
        );
        match read {
            Ok((changed, order)) => {
                if merged(&mut cached, changed, order, most) {
                    return Ok(cached);
                }
            }
            // Read whole below.
            Err(DomainError::Incomplete(_)) => {}
            Err(error) => return Err(error),
        }
    }
    cached.issues = all_issues(provider, &id, None, most).await?;
    Ok(cached)
}

/// What changed, merged into the cached issues in the board's order; false
/// when that may not be the board: the order names a key the cache lacks,
/// or the changes fill `most`, so the oldest may have been cut. That one
/// errs on the safe side: exactly `most`, or changes ranked past the board's
/// `most`, read the board again for nothing.
fn merged(
    cached: &mut BoardSnapshot,
    changed: Vec<Issue>,
    mut order: Vec<IssueKey>,
    most: usize,
) -> bool {
    if changed.len() >= most {
        return false;
    }
    order.truncate(most);
    cached.merge(changed);
    cached.order_by(&order);
    cached.issues.len() == order.len()
}

/// Every page, up to `most` issues.
async fn all_issues(
    provider: &dyn Provider,
    id: &BoardId,
    since: Option<OffsetDateTime>,
    most: usize,
) -> Result<Vec<Issue>> {
    let mut issues = Vec::new();
    let mut token = None;
    loop {
        let page = provider.board_issues(id, since, token).await?;
        issues.extend(page.items);
        token = page.next;
        if token.is_none() || issues.len() >= most {
            issues.truncate(most);
            return Ok(issues);
        }
    }
}

async fn first_board(provider: &dyn Provider) -> Result<BoardId> {
    let first = provider.boards().await?.into_iter().next();
    first.map(|b| b.id).ok_or_else(|| DomainError::NotFound("any board".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kolum_provider_fake::FakeProvider;

    #[tokio::test]
    async fn every_page_is_loaded_and_cards_fall_into_their_columns() {
        let snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
        let columns = snapshot.columns();
        assert_eq!(columns.len(), 5);
        assert_eq!(columns.iter().map(Vec::len).sum::<usize>(), snapshot.issues.len());
        assert!(snapshot.issues.len() > 20, "more than one page of cards");
        // "In Progress" holds both In Progress and Blocked.
        let names: std::collections::BTreeSet<_> =
            columns[2].iter().map(|&n| snapshot.issues[n].status.name.as_str()).collect();
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["Blocked", "In Progress"]);
    }

    #[tokio::test]
    async fn a_bare_number_is_an_issue_of_the_board_project() {
        let mut snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
        let text = |s: &BoardSnapshot, q: &str| match s.qualify(crate::parse_query(q)) {
            Query::Filter(f) => f.text,
            Query::Native(n) => Some(format!("native {n}")),
        };
        assert_eq!(text(&snapshot, " 12983 "), Some("ACME-12983".into()));
        assert_eq!(text(&snapshot, "#bug 12"), Some("ACME-12".into()));
        assert_eq!(text(&snapshot, "login 12"), Some("login 12".into()), "a number among words");
        assert_eq!(text(&snapshot, "!12"), Some("native 12".into()));
        let mut no_project = snapshot.clone();
        no_project.board.project = None;
        assert_eq!(text(&no_project, "12"), Some("12".into()), "no project");
        for key in snapshot.issues.iter_mut() {
            key.key = kolum_domain::IssueKey::parse(format!("web#{}", key.key.as_str().len()));
        }
        assert_eq!(text(&snapshot, "12"), Some("12".into()), "keys not of the project's form");
    }

    #[tokio::test]
    async fn a_bare_number_on_a_github_project_board_is_left_as_typed() {
        let mut snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
        // An org's project board, as the GitHub adapter has it, with cards
        // of its repositories grafana and loki: 12 is both grafana#12 and
        // loki#12.
        let owner = kolum_domain::Project { key: "grafana/7".into(), name: "grafana".into() };
        snapshot.board.project = Some(owner);
        for (n, issue) in snapshot.issues.iter_mut().enumerate() {
            let repo = if n % 2 == 0 { "grafana" } else { "loki" };
            issue.key = kolum_domain::IssueKey::new(repo, "#", n as u64);
        }
        let qualified = match snapshot.qualify(crate::parse_query("12")) {
            Query::Filter(f) => f.text,
            Query::Native(n) => Some(n),
        };
        assert_eq!(qualified.as_deref(), Some("12"));
    }

    #[tokio::test]
    async fn a_status_in_no_column_keeps_the_card_off_the_board() {
        let mut snapshot = load_board(&FakeProvider::new(), None).await.unwrap();
        snapshot.board.columns.retain(|c| c.name != "Done");
        let shown: usize = snapshot.columns().iter().map(Vec::len).sum();
        let done = snapshot.issues.iter().filter(|i| i.status.name == "Done").count();
        assert!(done > 0);
        assert_eq!(shown, snapshot.issues.len() - done);
    }

    #[tokio::test]
    async fn a_sync_merges_only_what_changed_since() {
        use kolum_domain::{IssueKey, IssueReader, IssueUpdate, IssueWriter, NewIssue};
        let fake = FakeProvider::new();
        let cached = load_board(&fake, None).await.unwrap();
        let since = time::OffsetDateTime::now_utc();
        let key = IssueKey::parse("ACME-12");
        fake.update(
            &key,
            IssueUpdate { title: Some("Export as CSV and XLSX".into()), ..Default::default() },
        )
        .await
        .unwrap();
        let template = fake.issue(&key).await.unwrap();
        let created = fake
            .create(NewIssue {
                project: "ACME".into(),
                kind: template.kind,
                title: "Brand new".into(),
                description: template.description.unwrap_or_default(),
                parent: None,
            })
            .await
            .unwrap();

        let mut cached = cached;
        let mut gone = cached.issues[0].clone();
        gone.key = IssueKey::parse("ACME-999");
        cached.issues.push(gone);
        // A rank changed elsewhere: no issue is updated by it.
        cached.issues.reverse();
        let synced = sync_board(&fake, cached.clone(), since).await.unwrap();
        let keys = |s: &BoardSnapshot| s.issues.iter().map(|i| i.key.clone()).collect::<Vec<_>>();
        assert_eq!(
            keys(&synced),
            keys(&load_board(&fake, None).await.unwrap()),
            "the board's order"
        );
        assert!(
            !synced.issues.iter().any(|i| i.key.as_str() == "ACME-999"),
            "what left the board goes"
        );
        let title = |s: &BoardSnapshot, k: &IssueKey| {
            s.issues.iter().find(|i| &i.key == k).map(|i| i.title.clone())
        };
        assert_eq!(title(&synced, &key).as_deref(), Some("Export as CSV and XLSX"));
        assert_eq!(title(&synced, &created.key).as_deref(), Some("Brand new"));
    }

    /// An issue that comes to match with no edit of its own (a filter by
    /// date, a query changed in the tracker) is in the order and in no
    /// change: the sync reads the board again rather than leave it out.
    #[tokio::test]
    async fn a_sync_brings_an_issue_that_entered_the_board_unchanged() {
        let fake = FakeProvider::new();
        let whole = load_board(&fake, None).await.unwrap();
        let mut cached = whole.clone();
        cached.issues.remove(3);
        let synced = sync_board(&fake, cached, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(synced, whole);
    }

    /// What changed, read too slowly to be whole, is read again with the
    /// rest of the board, not left out nor told as a failure.
    #[tokio::test]
    async fn a_sync_whose_changes_come_incomplete_reads_the_whole_board() {
        let fake = FakeProvider::new();
        let whole = load_board(&fake, None).await.unwrap();
        let mut cached = whole.clone();
        cached.issues[0].title = "as it was".into();
        fake.leave_changes_incomplete();
        let synced = sync_board(&fake, cached, OffsetDateTime::now_utc()).await.unwrap();
        assert_eq!(synced, whole);
    }

    #[tokio::test]
    async fn no_more_than_asked_is_read_over_pages() {
        let fake = FakeProvider::new();
        let whole = load_board(&fake, None).await.unwrap();
        let first = |n| all_issues(&fake, &whole.board.id, None, n);
        assert_eq!(first(23).await.unwrap(), whole.issues[..23]);
        assert_eq!(first(usize::MAX).await.unwrap(), whole.issues);
    }

    /// Changes as many as the board holds at most may have been cut short,
    /// the oldest left out: the board is read whole rather than trusted.
    #[test]
    fn changes_that_fill_the_cap_are_not_taken_for_the_board() {
        let issue = |key: &str| Issue { key: IssueKey::parse(key), ..sample_issue() };
        let cached =
            BoardSnapshot { board: sample_board(), issues: vec![issue("A-1"), issue("A-2")] };
        let order = vec![IssueKey::parse("A-1"), IssueKey::parse("A-2")];
        assert!(merged(&mut cached.clone(), vec![issue("A-1")], order.clone(), 2));
        assert!(!merged(&mut cached.clone(), vec![issue("A-2"), issue("A-1")], order, 2));
    }

    #[test]
    fn merging_twice_is_merging_once() {
        let fake_issue = |key: &str, title: &str| {
            let mut i = sample_issue();
            i.key = kolum_domain::IssueKey::parse(key);
            i.title = title.into();
            i
        };
        let mut s = BoardSnapshot { board: sample_board(), issues: vec![fake_issue("A-1", "one")] };
        let changed = vec![fake_issue("A-1", "uno"), fake_issue("A-2", "two")];
        s.merge(changed.clone());
        let once = s.clone();
        s.merge(changed);
        assert_eq!(s, once);
        assert_eq!(s.issues.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["uno", "two"]);
    }

    fn sample_board() -> Board {
        Board {
            id: BoardId::new("1"),
            name: "b".into(),
            kind: kolum_domain::BoardKind::Kanban,
            project: None,
            columns: vec![],
        }
    }

    fn sample_issue() -> Issue {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            load_board(&FakeProvider::new(), None).await.unwrap().issues.remove(0)
        })
    }

    #[tokio::test]
    async fn an_unknown_board_is_not_found() {
        let missing = load_board(&FakeProvider::new(), Some(BoardId::new("nope"))).await;
        assert!(matches!(missing, Err(kolum_domain::DomainError::NotFound(_))));
    }
}
