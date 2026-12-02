//! What a Jira issue points at outside Jira: the remote links anyone adds,
//! and the development panel the GitLab, GitHub and Bitbucket apps fill.
//! The panel's API (`/rest/dev-status/1.0`) is the web app's own,
//! undocumented: a summary counts what each app sent, by kind, under the
//! app's instance type, and one detail call per pair gives the items.

use kolum_domain::{ExternalKind, ExternalLink};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct RemoteLink {
    application: Option<Named>,
    object: RemoteObject,
}

#[derive(Deserialize)]
struct Named {
    name: Option<String>,
}

#[derive(Deserialize)]
struct RemoteObject {
    url: String,
    title: String,
    status: Option<RemoteStatus>,
}

#[derive(Deserialize)]
struct RemoteStatus {
    #[serde(default)]
    resolved: bool,
}

/// The remote links, as web links: what they point at, Jira does not say.
pub fn remote(links: &[RemoteLink]) -> Vec<ExternalLink> {
    let link = |l: &RemoteLink| ExternalLink {
        url: l.object.url.clone(),
        title: l.object.title.clone(),
        kind: ExternalKind::Web,
        state: l.object.status.as_ref().filter(|s| s.resolved).map(|_| "resolved".into()),
        source: l.application.as_ref().and_then(|a| a.name.clone()),
    };
    links.iter().map(link).collect()
}

/// The panel's summary: by kind, how many items each instance type sent.
#[derive(Deserialize)]
pub struct Summary {
    #[serde(default)]
    summary: BTreeMap<String, Counted>,
}

#[derive(Deserialize)]
struct Counted {
    #[serde(default, rename = "byInstanceType")]
    by_instance: BTreeMap<String, Count>,
}

#[derive(Deserialize)]
struct Count {
    #[serde(default)]
    count: u64,
}

/// The kinds of the panel kolum shows; `repository` is where the commits are.
const SHOWN: [&str; 3] = ["pullrequest", "branch", "repository"];

/// The (instance type, kind) pairs that have something, each worth a
/// detail call. The instance type goes back exactly as given: any other
/// spelling gets an empty answer, not an error.
pub fn wanted(summary: &Summary) -> Vec<(String, &'static str)> {
    let mut out = vec![];
    for kind in SHOWN {
        let Some(counted) = summary.summary.get(kind) else { continue };
        let some = counted.by_instance.iter().filter(|(_, c)| c.count > 0);
        out.extend(some.map(|(instance, _)| (instance.clone(), kind)));
    }
    out
}

/// One detail call's answer: what each instance holds.
#[derive(Deserialize)]
pub struct Detail {
    #[serde(default)]
    detail: Vec<Held>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Held {
    #[serde(default)]
    pull_requests: Vec<PullRequest>,
    #[serde(default)]
    branches: Vec<Branch>,
    #[serde(default)]
    repositories: Vec<Repository>,
    #[serde(rename = "_instance")]
    instance: Option<Named>,
}

// Each item's fields are loose: one without its address is left out
// rather than failing the call, which would cost the others.
#[derive(Deserialize)]
struct PullRequest {
    #[serde(default)]
    name: String,
    url: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
struct Branch {
    #[serde(default)]
    name: String,
    url: Option<String>,
}

#[derive(Deserialize)]
struct Repository {
    #[serde(default)]
    commits: Vec<Commit>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    #[serde(default)]
    display_id: String,
    #[serde(default)]
    message: String,
    url: Option<String>,
}

/// The merge requests, branches and commits of a detail call, each named
/// after the app that sent it; one with no address, none.
pub fn development(detail: &Detail) -> Vec<ExternalLink> {
    let mut out = vec![];
    for held in &detail.detail {
        let source = held.instance.as_ref().and_then(|i| i.name.clone());
        let link = |kind, title: String, url: &Option<String>, state: Option<String>| {
            Some(ExternalLink { url: url.clone()?, title, kind, state, source: source.clone() })
        };
        for pr in &held.pull_requests {
            let state = pr.status.as_ref().map(|s| s.to_lowercase());
            out.extend(link(ExternalKind::PullRequest, pr.name.clone(), &pr.url, state));
        }
        for branch in &held.branches {
            out.extend(link(ExternalKind::Branch, branch.name.clone(), &branch.url, None));
        }
        for commit in held.repositories.iter().flat_map(|r| &r.commits) {
            let line = commit.message.lines().next().unwrap_or_default();
            let title = format!("{} {line}", commit.display_id);
            out.extend(link(ExternalKind::Commit, title, &commit.url, None));
        }
    }
    out
}

/// What the browser is to open, each once by URL, the first kept; merge
/// requests first, then branches, commits and web links. Anyone who can
/// edit the issue adds a remote link: one that is not a web page (a
/// `file://` app, an option for the opener) is left out.
pub fn shown(links: Vec<ExternalLink>) -> Vec<ExternalLink> {
    let web = |l: &ExternalLink| l.url.starts_with("https://") || l.url.starts_with("http://");
    let mut out: Vec<ExternalLink> = vec![];
    for link in links.into_iter().filter(web) {
        if !out.iter().any(|l| l.url == link.url) {
            out.push(link);
        }
    }
    out.sort_by_key(|l| l.kind);
    out
}
