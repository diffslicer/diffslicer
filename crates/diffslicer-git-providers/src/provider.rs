//! The git-provider interface: one minimal, provider-neutral surface
//! over the forges diffslicer talks to — GitHub, GitLab, and Gitea.
//!
//! The desktop never names a provider's API. It resolves a repository's
//! `origin` remote into a [`RepoRef`], builds the matching client, and
//! calls the [`GitProvider`] trait: the open-request list, the overview,
//! the reviews and threads, the checks and their logs, and the writes
//! (reviews, comments, resolves, merges). Every adapter normalizes its
//! provider's spellings into this module's shapes at its boundary —
//! GitLab's `running`/`success` jobs become the common `in_progress` /
//! `completed`+`success` checks, GitLab's discussions become
//! [`ReviewThread`]s, GitLab's discussions grouped by author with
//! their approvals become [`PullRequestReview`]s —
//! so the UI folds one set of states and never branches on a provider.
//!
//! What a provider cannot express degrades honestly instead of faking
//! a stand: GitLab has no "changes requested" verdict, so its
//! decisions read empty and its review verdicts come from approvals
//! alone; GitLab has no fork-approval gate, so its pending-approval
//! list holds only manual CI jobs. The trait is the whole contract —
//! a provider that cannot do an operation says so in its error.
//!
//! Hosts: [`parse_remote`] recognizes the three preconfigured
//! instances — `github.com`, `gitlab.com`, and `gitea.com`. The
//! desktop additionally names custom instances (a GitHub Enterprise
//! host, a self-hosted GitLab or Gitea) and
//! [`parse_remote_with_instances`] maps those too: a remote classifies
//! only against an instance the desktop knows, by host. Per-repository
//! selection decides which instances a repository may use — the
//! desktop's `git_providers` module owns that policy; this module owns
//! the shapes it classifies against.

use diffslicer_core::{DiffslicerError, DiffslicerResult};
use secrecy::SecretString;

/// Which forge a [`RepoRef`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// GitHub — `github.com` for now, GitHub Enterprise later.
    Github,
    /// GitLab — `gitlab.com` for now, self-hosted instances later.
    Gitlab,
    /// Gitea — `gitea.com` plus the self-hosted instances the desktop
    /// has a stored sign-in for.
    Gitea,
}

impl ProviderKind {
    /// The provider's name, as error messages and logs spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitlab => "GitLab",
            Self::Gitea => "Gitea",
        }
    }

    /// The web profile URL for `username` on this provider's host —
    /// the author's page a username link opens. Each forge spells it
    /// after its own host; never build one from another forge's.
    #[must_use]
    pub fn profile_url(self, username: &str) -> String {
        self.profile_url_on(self.default_host(), username)
    }

    /// The web profile URL for `username` on `host` — the author's
    /// page a username link opens. Self-hosted Gitea instances spell
    /// their profiles after their own host, so callers that know the
    /// repository's [`RepoRef`] use this one.
    #[must_use]
    pub fn profile_url_on(self, host: &str, username: &str) -> String {
        format!("https://{host}/{username}")
    }

    /// The canonical public host for this provider, when it has one:
    /// Gitea's public instance behind a host-less call. Self-hosted
    /// instances answer their own host through [`RepoRef`] instead.
    #[must_use]
    pub const fn default_host(self) -> &'static str {
        match self {
            Self::Github => "github.com",
            Self::Gitlab => "gitlab.com",
            Self::Gitea => "gitea.com",
        }
    }
}

/// One forge instance diffslicer can serve: a provider kind on one
/// host.
///
/// `github.com`, a GitHub Enterprise host, `gitlab.com`, a
/// self-hosted GitLab, `gitea.com`, a self-hosted Gitea. The three
/// public hosts are preconfigured ([`ProviderInstance::default_instances`]);
/// every other instance is one the user names in Settings.
///
/// An instance's identity is its host: two instances never share one,
/// and a remote classifies against exactly the instance whose host it
/// names. The API base derives from the kind and host — GitHub
/// Enterprise's `/api/v3`, every GitLab's `/api/v4`, every Gitea's
/// `/api/v1` — so an instance carries no URL beyond the host itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderInstance {
    /// The instance's stable key — `github` / `gitlab` / `gitea` for
    /// the preconfigured three, `custom-<host-slug>` for the rest.
    /// Per-repository selection names an instance by this.
    pub id: String,
    pub kind: ProviderKind,
    /// The display name — "GitHub", "GitHub Enterprise", … — as the
    /// Settings list and the per-repo selector spell it.
    pub name: String,
    /// The web host, lowercased, port included when the instance
    /// carries one (`git.example.com:8443`).
    pub host: String,
}

impl ProviderInstance {
    /// The three preconfigured instances, in Settings order. Their
    /// hosts classify without any user configuration — the defaults
    /// the per-repo auto-detection stands on (GitHub and GitLab;
    /// Gitea's public instance needs an explicit selection, like any
    /// other instance).
    #[must_use]
    pub fn default_instances() -> Vec<Self> {
        vec![
            Self {
                id: "github".to_owned(),
                kind: ProviderKind::Github,
                name: "GitHub".to_owned(),
                host: "github.com".to_owned(),
            },
            Self {
                id: "gitlab".to_owned(),
                kind: ProviderKind::Gitlab,
                name: "GitLab".to_owned(),
                host: "gitlab.com".to_owned(),
            },
            Self {
                id: "gitea".to_owned(),
                kind: ProviderKind::Gitea,
                name: "Gitea".to_owned(),
                host: "gitea.com".to_owned(),
            },
        ]
    }

    /// The preconfigured instance of `kind`, when one stands.
    #[must_use]
    pub fn default_for(kind: ProviderKind) -> Option<Self> {
        Self::default_instances()
            .into_iter()
            .find(|i| i.kind == kind)
    }

    /// Whether `host` is this instance's host — case-insensitive, the
    /// port included: a ported instance and its port-less twin are
    /// different servers.
    #[must_use]
    pub fn matches_host(&self, host: &str) -> bool {
        self.host.eq_ignore_ascii_case(host)
    }

    /// The web root: `https://{host}`.
    #[must_use]
    pub fn web_url(&self) -> String {
        format!("https://{}", self.host)
    }

    /// The API root the kind's client talks to on this host.
    #[must_use]
    pub fn api_base(&self) -> String {
        api_base_for(self.kind, &self.host)
    }

    /// A custom instance from a web URL — `https://git.example.com`
    /// (a path, when one stands, is dropped: an instance is its host).
    /// The `name` is the display name as the user gave it. An
    /// `http(s)` URL with a host is the only shape that names one.
    pub fn from_web_url(kind: ProviderKind, name: &str, url: &str) -> Result<Self, String> {
        let url = url.trim();
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .ok_or_else(|| {
                format!("the instance URL `{url}` needs an http:// or https:// scheme")
            })?;
        let host = rest.split('/').next().unwrap_or("");
        let host = host.rsplit('@').next().unwrap_or("");
        if host.is_empty() {
            return Err(format!("the instance URL `{url}` names no host"));
        }
        let host = host.to_ascii_lowercase();
        Ok(Self {
            id: format!("custom-{}", host_slug(&host)),
            kind,
            name: if name.trim().is_empty() {
                format!("{} ({host})", kind.as_str())
            } else {
                name.trim().to_owned()
            },
            host,
        })
    }
}

/// The API root for `kind` on `host`: the public instance's canonical
/// root, or the self-hosted shape behind it — GitHub Enterprise's
/// `/api/v3`, any GitLab's `/api/v4`, any Gitea's `/api/v1`.
#[must_use]
pub fn api_base_for(kind: ProviderKind, host: &str) -> String {
    match kind {
        ProviderKind::Github if host.eq_ignore_ascii_case("github.com") => {
            "https://api.github.com".to_owned()
        }
        ProviderKind::Github => format!("https://{host}/api/v3"),
        ProviderKind::Gitlab => format!("https://{host}/api/v4"),
        ProviderKind::Gitea => format!("https://{host}/api/v1"),
    }
}

/// The host as an ID slug: lowercased, every run of non-alphanumerics
/// folded to one `-`.
fn host_slug(host: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for c in host.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    slug.trim_end_matches('-').to_owned()
}

/// A repository on a forge: the provider, the host, and the path.
///
/// The path is `owner/name` for GitHub and Gitea, the full namespace
/// path (`group/subgroup/repo`) for GitLab — exactly what the
/// provider's API keys on, URL-encoded at the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub kind: ProviderKind,
    /// The instance that classified the remote — [`ProviderInstance`]'s
    /// `id`. The credential a client rides is chosen by this, not by
    /// the kind alone: GitHub Enterprise and `github.com` are different
    /// sign-ins.
    pub instance_id: String,
    /// The remote's host, as the URL spelled it (case preserved).
    pub host: String,
    /// The repository's path on the host, `.git` stripped, no leading
    /// or trailing slash.
    pub path: String,
}

impl RepoRef {
    /// The repository's `owner/name` — GitHub's and Gitea's
    /// two-segment shape. `None` for any other shape (a GitLab
    /// namespace path, or a malformed one): those adapters refuse
    /// rather than guess.
    #[must_use]
    pub fn owner_and_name(&self) -> Option<(&str, &str)> {
        let mut segments = self.path.split('/');
        let owner = segments.next().filter(|s| !s.is_empty())?;
        let name = segments.next().filter(|s| !s.is_empty())?;
        if segments.next().is_some() {
            return None;
        }
        Some((owner, name))
    }
}

/// A git remote URL as a forge repository, `None` when the URL is no
/// forge diffslicer serves: every shape a remote takes parses —
///
/// * `git@github.com:owner/repo.git` (the scp-like ssh syntax),
/// * `ssh://git@gitlab.com/group/sub/repo.git`,
/// * `https://gitlab.com/group/repo[.git]`,
///
/// with the host classified against the three preconfigured
/// instances and a trailing `.git` stripped. Anything else — another
/// forge, an unconfigured enterprise or self-hosted instance, a
/// malformed URL — answers `None`: the provider integration stays
/// off for it, silently.
#[must_use]
pub fn parse_remote(url: &str) -> Option<RepoRef> {
    parse_remote_with_instances(url, &ProviderInstance::default_instances())
}

impl RepoRef {
    /// The API base URL the adapter for this repository talks to:
    /// the kind's root on the remote's own host — the public
    /// instance's canonical root, or a self-hosted instance's
    /// `/api/v3` / `/api/v4` / `/api/v1` behind it.
    #[must_use]
    pub fn api_base(&self) -> String {
        api_base_for(self.kind, &self.host)
    }
}

/// A git remote URL as a forge repository against exactly
/// `instances`.
///
/// The caller's whole known set, in priority order: a host
/// classifies as the first instance naming it, and a host no
/// instance names answers `None`. The caller decides which
/// instances a repository may use (the preconfigured three, the
/// auto-detected GitHub/GitLab pair, or one named instance);
/// this function classifies and nothing more. An instance with
/// no credential stays unserved at the caller's sign-in check,
/// like any other host without one.
#[must_use]
pub fn parse_remote_with_instances(url: &str, instances: &[ProviderInstance]) -> Option<RepoRef> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    // Split the URL into host and path: the scheme forms carry the
    // host after `scheme://[user@]`, the scp-like form after
    // `[user@]host:`.
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if !matches!(scheme, "http" | "https" | "ssh" | "git") {
            return None;
        }
        split_host_path(rest)?
    } else {
        let (host, path) = url.split_once(':')?;
        (host.rsplit('@').next()?, path)
    };
    let instance = instances
        .iter()
        .find(|instance| instance.matches_host(host))?;
    let kind = instance.kind;
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .count()
        < 2
    {
        return None;
    }
    // GitHub's and Gitea's repositories are exactly two segments; a
    // deeper path on either is not a repository root.
    if matches!(kind, ProviderKind::Github | ProviderKind::Gitea) && path.split('/').count() != 2 {
        return None;
    }
    Some(RepoRef {
        kind,
        instance_id: instance.id.clone(),
        host: host.to_owned(),
        path: path.to_owned(),
    })
}

/// `[user@]host/path` — the host without its user, the path as it
/// stands. A URL with no path carries no repository.
fn split_host_path(rest: &str) -> Option<(&str, &str)> {
    let (host, path) = rest.split_once('/')?;
    let host = host.rsplit('@').next()?;
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some((host, path))
}

/// One open pull request, as the review flow and the picker read it.
/// The serde derives carry the picker's cache: the last fetched list
/// stands on disk between entries (see the desktop's `cache::pr`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PullRequest {
    /// The repository-scoped number: `#123` on the screen.
    pub number: u64,
    /// The PR's title; empty when the provider reports none.
    pub title: String,
    /// The author's login; empty when the provider reports no user (a
    /// deleted account).
    pub author: String,
    /// `owner/name` of the repository holding the head commits — the
    /// fork, for a fork PR. `None` when the provider reports no head
    /// repository (a deleted fork): the PR is still reviewable, the
    /// row just cannot name where its commits live.
    pub head_repo: Option<String>,
    /// The head branch's name in its repository.
    pub head_ref: String,
    /// The branch the PR merges into.
    pub base_ref: String,
    /// Whether the head lives outside the base repository — a fork —
    /// or the provider reports no head repository at all.
    pub fork: bool,
    /// The head commit's SHA — where the PR's head stands. Commits
    /// pushed to the PR move it: the pull-request watcher compares it
    /// against the last fetched list to notice the move. `None` when
    /// the provider reports no head commit.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// When GitHub last updated the PR — the API's `updated_at`, ISO
    /// 8601. A new comment, a review, a label change: anything that
    /// touches the PR moves it. The watcher reads the movement as
    /// activity the head alone does not tell of.
    #[serde(default)]
    pub updated_at: String,
    /// The verdict GitHub computes for the request — approved, or
    /// changes requested — `None` when no verdict stands (no review
    /// yet, reviews carrying none, or the decisions' read failed):
    /// the picker's row carries no badge then. The REST list itself
    /// carries none — the decisions' GraphQL read fills it in; the
    /// serde default stands the cache's older files up without it.
    #[serde(default)]
    pub review_decision: Option<ReviewDecision>,
}

impl PullRequest {
    /// The label the picker's row leads with: `#123 the title`, or
    /// just `#123` when the PR carries no title.
    #[must_use]
    pub fn label(&self) -> String {
        if self.title.trim().is_empty() {
            format!("#{}", self.number)
        } else {
            format!("#{} {}", self.number, self.title)
        }
    }
}

/// The review verdict GitHub computes for a pull request — the answer
/// the picker's row reads at a glance: approved, or changes requested.
///
/// GitHub's own decision, not a derivation from the raw reviews: the
/// dismissals, the stale reviews (commits pushed after the review
/// landed), and the repository's required-review rules all stand
/// behind it. The serde derive rides the picker's cache with the row's
/// own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewDecision {
    /// An approving review stands and no outstanding one requests
    /// changes.
    Approved,
    /// An outstanding review requests changes.
    ChangesRequested,
}

/// The event a submitted pull-request review carries: the verdict the
/// reviewer renders — approve, request changes (the API's rejection),
/// or comment without a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewEvent {
    /// Approve the pull request.
    Approve,
    /// Request changes — the API's word for rejecting a review.
    RequestChanges,
    /// Comment without a verdict — the review body and its comments
    /// stand alone, approving nothing.
    Comment,
}

impl ReviewEvent {
    /// The event as the API spells it: `APPROVE` / `REQUEST_CHANGES` /
    /// `COMMENT`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
            Self::Comment => "COMMENT",
        }
    }
}

/// The method a pull request merges by — GitHub's own three: a merge
/// commit, a squash, or a rebase.
///
/// The REST merge endpoint's `merge_method`, the GraphQL repository's
/// merge flags (`mergeCommitAllowed`, `squashMergeAllowed`,
/// `rebaseMergeAllowed`), and the viewer's default spell the same
/// three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    /// A merge commit — the branch's whole history stands.
    Merge,
    /// The head's commits squashed into one on the base.
    Squash,
    /// The head rebased onto the base branch.
    Rebase,
}

impl MergeMethod {
    /// The method as the REST merge endpoint spells it: `merge` /
    /// `squash` / `rebase`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }

    /// The first of `methods` GitHub's own order prefers — the merge
    /// commit before the squash before the rebase, the order GitHub's
    /// merge box lists the allowed methods in. `None` when no method
    /// stands: the merge endpoint's own default rides then, and
    /// GitHub's refusal names what it stands against.
    #[must_use]
    pub fn preferred(methods: &[Self]) -> Option<Self> {
        [Self::Merge, Self::Squash, Self::Rebase]
            .into_iter()
            .find(|method| methods.contains(method))
    }

    /// The GraphQL read's spelling — `MERGE`, `SQUASH`, `REBASE` —
    /// into the method; a spelling GitHub has not stood stands
    /// nothing.
    pub(crate) fn from_graphql(spelling: &str) -> Option<Self> {
        match spelling.trim().to_uppercase().as_str() {
            "MERGE" => Some(Self::Merge),
            "SQUASH" => Some(Self::Squash),
            "REBASE" => Some(Self::Rebase),
            _ => None,
        }
    }
}

/// The side of a diff an inline review comment rides: the original
/// (the PR's base side, the API's `LEFT`) or the modified (the head
/// side, `RIGHT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReviewCommentSide {
    /// The comment sits on a line of the original side.
    #[serde(rename = "LEFT")]
    Original,
    /// The comment sits on a line of the modified side.
    #[serde(rename = "RIGHT")]
    Modified,
}

impl ReviewCommentSide {
    /// The side as the API spells it: `LEFT` / `RIGHT`.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Original => "LEFT",
            Self::Modified => "RIGHT",
        }
    }
}

/// One inline review comment: the file it speaks to, the side and
/// the line it anchors at, and the comment's text.
///
/// The line is the range's last line — GitHub's own anchor for a
/// multi-line comment — and `start_line` its first; a single-line
/// comment carries both alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewComment {
    /// The repository-relative file path.
    pub path: String,
    /// The diff side the comment rides.
    pub side: ReviewCommentSide,
    /// The one-based line in that side's blob — the anchored line, the
    /// range's last.
    pub line: u32,
    /// The one-based first line of the range on `side`; equal to
    /// `line` for a single-line comment. GitLab's `line_range` rides
    /// it; GitHub's anchor does not.
    pub start_line: u32,
    /// The comment's text.
    pub body: String,
}

/// One conversation comment on a pull request — posted on the request
/// itself rather than on a line of its diff.
///
/// A bot's summary, a reviewer's question, anything the conversation
/// carries: the comments the API's issue endpoint lists for the
/// request. They stand apart from the diff's inline comments and the
/// review threads, which ride lines and ride their own fetches. The
/// serde derives ride the discussion's own.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PullRequestComment {
    /// The comment's ID — GitHub's own, stable across edits.
    pub id: u64,
    /// The author's login; empty when the provider reports no user (a
    /// deleted account).
    pub author: String,
    /// The author's avatar image URL, when the provider reports one.
    pub avatar_url: Option<String>,
    /// The comment's text — Markdown, as GitHub carries it.
    pub body: String,
    /// When the comment was posted — the API's `created_at`, ISO 8601.
    pub created_at: String,
}

/// A pull request's own page — the review screen's Overview sheet
/// reads it: the request's opening, the two ends it stands between,
/// and the conversation comments posted on the request itself.
///
/// The description carries its author, the time it was posted, and
/// the Markdown body; the ends carry the head repository, both
/// branches' names, and the fork flag the picker's row reads. The
/// reviews and the review threads ride their own fetches — the
/// discussion carries none of their feedback.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PullRequestDiscussion {
    /// The pull request's description — Markdown, as GitHub carries it;
    /// empty when the author left it blank.
    pub body: String,
    /// The author's login; empty when the provider reports no user (a
    /// deleted account).
    pub author: String,
    /// The author's avatar image URL, when the provider reports one.
    pub author_avatar: Option<String>,
    /// When the pull request was opened — the API's `created_at`,
    /// ISO 8601. The description's timestamp reads it.
    pub created_at: String,
    /// `owner/name` of the repository holding the head commits — the
    /// fork, for a fork PR. `None` when the provider reports no head
    /// repository (a deleted fork): the sheet simply cannot name where
    /// the commits live.
    pub head_repo: Option<String>,
    /// The head branch's name in its repository.
    pub head_ref: String,
    /// The branch the PR merges into.
    pub base_ref: String,
    /// Whether the head lives outside the base repository — a fork —
    /// or the provider reports no head repository at all.
    pub fork: bool,
    /// The conversation comments, oldest first — the ones posted on
    /// the request itself.
    pub comments: Vec<PullRequestComment>,
}

/// The state a submitted review carries — the API's own spelling.
///
/// The verdict the reviewer left: [`ReviewState::Approved`] or
/// [`ReviewState::ChangesRequested`]; a review that only commented
/// carries neither. A dismissed review stood once but its verdict no
/// longer counts; a pending one has not landed yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewState {
    /// Approve the pull request.
    Approved,
    /// Request changes — the API's word for rejecting a review.
    ChangesRequested,
    /// Comment without a verdict.
    Commented,
    /// The review was dismissed — its verdict no longer stands.
    Dismissed,
    /// The review has not been submitted yet.
    Pending,
}

impl ReviewState {
    /// The state read from the API's own string: the five spellings
    /// map themselves, and any state the API has not spelled yet stands
    /// as [`ReviewState::Commented`] — a state we cannot name carries
    /// no verdict we could render, and one review's unknown must not
    /// fail the whole list.
    pub(crate) fn from_api(state: &str) -> Self {
        match state.trim().to_uppercase().as_str() {
            "APPROVED" => Self::Approved,
            "CHANGES_REQUESTED" => Self::ChangesRequested,
            "DISMISSED" => Self::Dismissed,
            "PENDING" => Self::Pending,
            // COMMENTED — and anything unspelled — stands as a comment.
            _ => Self::Commented,
        }
    }

    /// Whether the state carries a verdict: an approval or a request
    /// for changes. A comment, a dismissal, and a pending review carry
    /// none — the verdict they stood has gone or has not landed.
    #[must_use]
    pub const fn is_verdict(self) -> bool {
        matches!(self, Self::Approved | Self::ChangesRequested)
    }
}

/// The verdict a pull request's reviews stand — the answer the header
/// gives at a glance: approved, or changes requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestVerdict {
    /// An outstanding approval stands — and no outstanding request for
    /// changes.
    Approved,
    /// An outstanding request for changes stands: the blocking verdict
    /// outranks the approving one, GitHub's merge box doing the same.
    ChangesRequested,
}

/// The verdict `reviews` stand: a request for changes when an
/// outstanding one does, an approval when an outstanding one does and
/// no request stands.
///
/// Dismissed reviews carry no verdict — theirs was withdrawn — and
/// neither do comments or pending reviews. An empty list, or one
/// carrying no verdict, stands nothing.
#[must_use]
pub fn review_verdict(reviews: &[PullRequestReview]) -> Option<PullRequestVerdict> {
    let mut approved = false;
    let mut changes_requested = false;
    for review in reviews {
        match review.state {
            ReviewState::Approved => approved = true,
            ReviewState::ChangesRequested => changes_requested = true,
            _ => {}
        }
    }
    match (approved, changes_requested) {
        (_, true) => Some(PullRequestVerdict::ChangesRequested),
        (true, false) => Some(PullRequestVerdict::Approved),
        _ => None,
    }
}

/// One submitted review comment on a file or a range of its diff.
///
/// The review page's threads carry the pull request's inline feedback:
/// each thread's comments ride lines, unlike the issue and conversation
/// comments, which appear nowhere on the page. The serde derives ride
/// the review's own: the cache stands reviews between sessions (see the
/// desktop's `cache::reviews`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReviewThreadComment {
    /// The comment's ID — GitHub's own, stable across edits.
    pub id: u64,
    /// The author's login; empty when the provider reports no user (a
    /// deleted account).
    pub author: String,
    /// The author's avatar image URL, when the provider reports one.
    pub avatar_url: Option<String>,
    /// The comment's text — Markdown, as GitHub carries it.
    pub body: String,
    /// When the comment was posted — the API's `created_at`, ISO 8601.
    pub created_at: String,
    /// The repository-relative file path the comment speaks to.
    pub path: String,
    /// The last line of the range, absent for file comments and lost anchors.
    pub line: Option<u32>,
    /// The first line of a multi-line comment on the same side.
    #[serde(default)]
    pub start_line: Option<u32>,
    /// A file comment remains valid without a line. Older caches do not
    /// distinguish lost anchors, so only export confirmed file comments.
    #[serde(default)]
    pub file_level: bool,
    /// The side of the diff the comment rides.
    pub side: ReviewCommentSide,
}

/// One submitted review of a pull request: the verdict the reviewer
/// left, the optional message that rode it, and the review's inline
/// comments — oldest first.
///
/// The serde derives carry the review cache: the last fetched reviews
/// stand on disk between sessions (see the desktop's `cache::reviews`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PullRequestReview {
    /// The review's ID — GitHub's own; the review comments key under
    /// it.
    pub id: u64,
    /// The reviewer's login; empty when the provider reports no user (a
    /// deleted account).
    pub author: String,
    /// The reviewer's avatar image URL, when the provider reports one.
    pub avatar_url: Option<String>,
    /// The verdict the review carries.
    pub state: ReviewState,
    /// The review's message — Markdown, as GitHub carries it; empty
    /// when the reviewer left the body blank.
    pub body: String,
    /// When the review was submitted — the API's `submitted_at`, ISO
    /// 8601; `None` while the review stands pending (the list endpoint
    /// answers submitted ones, but the shape allows it).
    pub submitted_at: Option<String>,
    /// The review's inline comments, oldest first — the ones anchored
    /// at lines of the request's diff.
    pub comments: Vec<ReviewThreadComment>,
}

/// One GitHub review thread: the resolved state and the comments it
/// carries — the shape the GraphQL `reviewThreads` read answers with,
/// and the one the review screen renders its feedback in.
///
/// A thread is GitHub's own grouping: the root comment and every reply
/// beneath it, standing or un-resolved as a whole. The review screen
/// renders each thread at its anchor line; the resolve mutations key on
/// the node ID, the replies on the comments' database IDs.
///
/// The serde derives carry the thread cache: the last fetched threads
/// stand on disk between sessions (see the desktop's `cache::threads`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReviewThread {
    /// The thread's GraphQL node ID — the resolve and unresolve
    /// mutations key on it.
    pub node_id: String,
    /// Whether GitHub marks the thread resolved.
    pub resolved: bool,
    /// The thread's comments in the order GitHub sent them — the root
    /// first, its replies beneath.
    pub comments: Vec<ThreadComment>,
}

/// One comment inside a [`ReviewThread`] — the GraphQL shape of a
/// review comment, carrying both IDs the API's operations key on.
///
/// The [`ThreadComment::database_id`] is the REST side's key — the
/// replies endpoint posts under it — and the [`ThreadComment::node_id`]
/// is the GraphQL side's, which the reply nesting reads. The comment
/// rides the thread's side: GraphQL carries no side per comment, the
/// thread's own `diffSide` standing for every comment in it.
///
/// The serde derives ride the thread's: the cache stands threads
/// between sessions exactly as they fell.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ThreadComment {
    /// The comment's REST database ID — the replies endpoint's key.
    pub database_id: u64,
    /// The comment's GraphQL node ID — the reply nesting's key.
    pub node_id: String,
    /// The author's login; empty when the provider reports no user (a
    /// deleted account).
    pub author: String,
    /// The author's avatar image URL, when the provider reports one.
    pub avatar_url: Option<String>,
    /// The comment's text — Markdown, as GitHub carries it.
    pub body: String,
    /// When the comment was posted — GraphQL's `createdAt`, ISO 8601.
    pub created_at: String,
    /// The repository-relative file path the comment speaks to.
    pub path: String,
    /// The anchor line — the range's last line for a multi-line
    /// comment, `None` for a file-level thread (the provider reports neither
    /// side's line for those).
    pub line: Option<u32>,
    /// The side of the diff the comment rides — the thread's own side.
    pub side: ReviewCommentSide,
    /// The node ID of the comment this one replies to; `None` for a
    /// thread's root comment.
    pub reply_to: Option<String>,
}

/// A review's inline-comment counts for the sidebar's row.
///
/// How many of the review's comments stand in threads GitHub marks
/// resolved, and how many it carries altogether — replies included. A
/// review without inline comments stands `0/0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReviewCounters {
    /// The comments whose thread stands resolved.
    pub resolved: usize,
    /// Every comment the review carries, replies included.
    pub total: usize,
}

/// The resolution index the attribution join rides on: each thread
/// comment's database ID mapped to whether the thread carrying it
/// stands resolved.
///
/// A comment rides exactly one thread, so the map carries one entry
/// per comment every thread answers with; a comment no thread carries
/// stands out of it — the readers count it unresolved, the honest
/// default for a thread the fetch never answered.
#[must_use]
pub fn thread_resolution_index(threads: &[ReviewThread]) -> std::collections::HashMap<u64, bool> {
    threads
        .iter()
        .flat_map(|thread| {
            thread
                .comments
                .iter()
                .map(move |comment| (comment.database_id, thread.resolved))
        })
        .collect()
}

/// The comment counters for each of `reviews`, keyed by the review's
/// ID — the join the sidebar's rows read.
///
/// The attribution rides the REST side: each review stands with the
/// comments its own post carried (`pull_request_review_id`, joined at
/// fetch time), replies included — and each comment's database ID
/// finds its thread's resolved stand in [`thread_resolution_index`]. A
/// comment whose thread the threads' answer never carried counts toward
/// the total alone. The GraphQL side carries no review attribution of
/// its own worth the join's keep — the REST list runs beside the
/// threads' fetch every poll cycle anyway — so the join is the chosen
/// path, both answers fetched per cycle.
#[must_use]
pub fn review_counters(
    reviews: &[PullRequestReview],
    threads: &[ReviewThread],
) -> std::collections::HashMap<u64, ReviewCounters> {
    let resolution = thread_resolution_index(threads);
    reviews
        .iter()
        .map(|review| {
            let total = review.comments.len();
            let resolved = review
                .comments
                .iter()
                .filter(|comment| resolution.get(&comment.id).copied().unwrap_or(false))
                .count();
            (review.id, ReviewCounters { resolved, total })
        })
        .collect()
}

/// One check run on a commit, as the review sidebar reads it.
///
/// Lenient: every field GitHub may omit or misspell degrades silently —
/// the raw strings stand as the API sent them, and the UI folds them
/// into the display states its icons name.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CheckRun {
    /// The check run's ID — the row's identity.
    pub id: u64,
    /// The check's name — for Actions jobs, the job name ("build").
    pub name: String,
    /// GitHub's raw `status`: `queued` | `waiting` | `requested` |
    /// `pending` | `in_progress` | `completed`. Kept raw; the UI maps
    /// it.
    pub status: String,
    /// GitHub's raw `conclusion` when completed: `success` |
    /// `failure` | `neutral` | `cancelled` | `skipped` | `timed_out` |
    /// `action_required` | `stale`. `None` while the check runs.
    pub conclusion: Option<String>,
    /// The check page on GitHub — the URL routing opens.
    pub html_url: Option<String>,
    /// `app.slug` — "github-actions" routes to the log sheet,
    /// anything else (or absent) to the URL alone.
    pub app_slug: Option<String>,
    /// The check suite the run belongs to — the log chain's anchor.
    pub check_suite_id: Option<u64>,
    /// When the check started — ISO 8601; `None` while it waits.
    pub started_at: Option<String>,
    /// When the check completed — ISO 8601; `None` while it runs.
    pub completed_at: Option<String>,
}

/// A workflow run awaiting approval — the fork and first-time-
/// contributor gate GitHub sets before a run from a public fork starts.
///
/// A waiting run is a workflow run, not a check run: its jobs — and
/// therefore its check runs — do not exist until it is approved, so the
/// Checks API never carries it and the Checks section would not stand
/// it but for this. The sidebar stands one as a row over an approve
/// action; the run's ID keys the approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWorkflowRun {
    /// The run's ID — the approval's key.
    pub id: u64,
    /// The run's name — the workflow's own name when it carries one,
    /// the run's title behind it, and a bare fallback behind that.
    pub name: String,
    /// The run's GitHub page — the URL the row opens.
    pub html_url: Option<String>,
}

/// One check's job logs: the job GitHub carries behind the clicked
/// check run, over its log text when it could be had — the checks
/// sheet's whole content.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowJobLog {
    /// The workflow's name ("CI") — the sheet's title prefix.
    pub workflow_name: Option<String>,
    /// The job's own name — Actions spells the check's name after it.
    pub name: String,
    /// Raw job status: `queued` | `in_progress` | `completed` |
    /// `waiting` | …
    pub status: String,
    /// GitHub's raw `conclusion` when the job completed.
    pub conclusion: Option<String>,
    /// When the job started — ISO 8601; `None` while it waits. The
    /// sheet header's duration reads it.
    pub started_at: Option<String>,
    /// When the job completed — ISO 8601; `None` while it runs.
    pub completed_at: Option<String>,
    /// The job's log text — `None` when the job has not completed or
    /// GitHub would not serve it; `error` says which.
    pub text: Option<String>,
    /// The complaint when the job's logs could not be had.
    pub error: Option<String>,
    /// The job's steps — GitHub's own sections over the log's lines.
    /// The sheet stands the log's text as itself — groups and lines,
    /// nothing over them — so the steps ride as data alone: an old
    /// cache standing no steps reads as none.
    #[serde(default)]
    pub steps: Vec<WorkflowJobStep>,
}

/// One step of a workflow job: GitHub's own section over the job's
/// log — the step's name, its raw state, and its stamps.
///
/// The sheet does not read them: the log's text carries its own
/// structure, and the rendering stands exactly it. The steps ride as
/// data — fetched, cached, faithful to what GitHub served.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkflowJobStep {
    /// The step's name ("Set up job", "Run pytest check", …).
    #[serde(default)]
    pub name: String,
    /// GitHub's raw `status`: `in_progress` | `completed` | …
    #[serde(default)]
    pub status: String,
    /// GitHub's raw `conclusion` when the step completed; `None` while
    /// it runs or stands skipped.
    #[serde(default)]
    pub conclusion: Option<String>,
    /// When the step started — ISO 8601.
    #[serde(default)]
    pub started_at: Option<String>,
    /// When the step completed — ISO 8601; `None` while it runs.
    #[serde(default)]
    pub completed_at: Option<String>,
}
/// The signed-in account's face: the login every surface greets by, and
/// the avatar image the API reports — `None` when the provider reports none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderUser {
    /// The account's login.
    pub login: String,
    /// The avatar image's URL, when the account carries one.
    pub avatar_url: Option<String>,
}

// ----------------------------------------------------------------------
// The pull-request watcher's diff
// ----------------------------------------------------------------------

/// What moved between two fetches of a repository's open pull-request
/// list: the updates the watcher toasts. A request is matched by its
/// number across the two lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestUpdate {
    /// The PR's head commit moved — commits were pushed to it.
    HeadMoved { number: u64 },
    /// The PR's `updated_at` moved without its head: activity the head
    /// does not tell of — a new comment, a review, a label change.
    Updated { number: u64 },
    /// The PR stands in the fresh list alone: it was opened.
    Opened { number: u64 },
    /// The PR stood in the previous list alone: it was merged or
    /// closed — the open-list fetch no longer carries it.
    NoLongerOpen { number: u64 },
}

/// The updates between `previous` and `fresh` — two fetches of the
/// open pull-request list, either's order standing as the API sent it.
///
/// Every PR the fresh list carries is judged against the previous one
/// by its number: a head that moved answers [`PullRequestUpdate::HeadMoved`],
/// an `updated_at` that moved without the head
/// [`PullRequestUpdate::Updated`], a PR the previous list did not carry
/// [`PullRequestUpdate::Opened`]. Every PR the fresh list dropped
/// answers [`PullRequestUpdate::NoLongerOpen`]. The fresh list's order
/// leads; the dropped ones follow in the previous list's order.
#[must_use]
pub fn diff_pull_requests(
    previous: &[PullRequest],
    fresh: &[PullRequest],
) -> Vec<PullRequestUpdate> {
    let mut updates = Vec::new();
    for pr in fresh {
        match previous.iter().find(|old| old.number == pr.number) {
            None => updates.push(PullRequestUpdate::Opened { number: pr.number }),
            Some(old) if old.head_sha != pr.head_sha => {
                updates.push(PullRequestUpdate::HeadMoved { number: pr.number });
            }
            // The head stands: the activity stamp decides — a moved
            // one is activity the head does not tell of.
            Some(old) if old.updated_at != pr.updated_at => {
                updates.push(PullRequestUpdate::Updated { number: pr.number });
            }
            Some(_) => {}
        }
    }
    for pr in previous {
        if !fresh.iter().any(|new| new.number == pr.number) {
            updates.push(PullRequestUpdate::NoLongerOpen { number: pr.number });
        }
    }
    updates
}

// ----------------------------------------------------------------------
// The provider interface
// ----------------------------------------------------------------------

/// The git-provider interface the desktop rides.
///
/// The reads (the open request list, the overview, the reviews and
/// threads, the checks and their logs) and the writes (reviews,
/// comments, thread resolves, approvals, merges, closes), in the
/// common shapes above.
///
/// A request is identified by its repository-scoped number (`#123`):
/// GitHub's pull-request number, GitLab's merge-request `iid`. Every
/// method takes the [`RepoRef`] it operates on — a provider that
/// keys an operation on something global (GitHub's GraphQL thread
/// node ID) ignores the fields it does not need, but no call ever
/// goes out without a repository in scope.
///
/// Adapters normalize at the boundary: statuses, conclusions, and
/// verdict spellings arrive in the common forms the UI folds, and a
/// capability a provider lacks degrades (an empty list, `None`)
/// rather than erroring — only a genuinely failed call errors.
#[allow(async_fn_in_trait)]
pub trait GitProvider {
    /// The provider this client speaks for.
    fn kind(&self) -> ProviderKind;

    /// The repository's open pull/merge requests, newest first.
    async fn list_open_pull_requests(&self, repo: &RepoRef) -> DiffslicerResult<Vec<PullRequest>>;

    /// The provider-computed review verdict per open request, by
    /// number — the picker's badges. Providers without a computed
    /// verdict answer an empty list; the rows stand badge-less.
    async fn fetch_review_decisions(
        &self,
        repo: &RepoRef,
    ) -> DiffslicerResult<Vec<(u64, ReviewDecision)>>;

    /// The head commit SHA of request `number` — the anchor a review
    /// or an inline comment is weighed against.
    async fn pull_request_head_sha(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<String>;

    /// The request's overview page: its description over the
    /// conversation comments posted on the request itself. Reviews
    /// and threads ride their own fetches.
    async fn fetch_pull_request_discussion(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<PullRequestDiscussion>;

    /// The submitted reviews of request `number`, oldest first, each
    /// over the inline comments it carries.
    async fn fetch_pull_request_reviews(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<Vec<PullRequestReview>>;

    /// The request's review threads: the provider's own grouping of
    /// the inline feedback, each over its resolved stand and comments.
    async fn fetch_review_threads(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<Vec<ReviewThread>>;

    /// Every check on commit `head_sha`, latest per check name.
    async fn fetch_check_runs(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Vec<CheckRun>>;

    /// The runs on `head_sha` awaiting a human approval before they
    /// start — GitHub's fork gate, GitLab's manual jobs. Empty when
    /// nothing waits.
    async fn fetch_pending_approvals(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Vec<PendingWorkflowRun>>;

    /// The log text of the job behind `check` — the checks sheet's
    /// fetch. A job whose logs cannot be had stands its complaint in
    /// the log's place, not an error.
    async fn fetch_check_logs(
        &self,
        repo: &RepoRef,
        check: &CheckRun,
    ) -> DiffslicerResult<WorkflowJobLog>;

    /// Approve the run `run_id` carries — the fork gate's approval,
    /// a manual job's start.
    async fn approve_workflow_run(&self, repo: &RepoRef, run_id: u64) -> DiffslicerResult<()>;

    /// Re-run the checks `checks` carries: every job of the runs
    /// standing behind them, or only the failed ones when
    /// `failed_only`. The caller passes the failed or cancelled
    /// checks it wants re-run; the provider resolves whatever scope
    /// its API re-runs in (GitHub's workflow runs, GitLab's jobs).
    async fn rerun_checks(
        &self,
        repo: &RepoRef,
        checks: &[CheckRun],
        failed_only: bool,
    ) -> DiffslicerResult<()>;

    /// Submit a review for request `number`: the event, the optional
    /// body, and the inline comments, published as one against
    /// `commit_id`.
    async fn submit_review(
        &self,
        repo: &RepoRef,
        number: u64,
        commit_id: &str,
        event: ReviewEvent,
        body: Option<&str>,
        comments: &[ReviewComment],
    ) -> DiffslicerResult<()>;

    /// Post one inline review comment on request `number` on its own,
    /// anchored at `commit_id`. Answers with the new comment's ID.
    async fn create_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        commit_id: &str,
        comment: &ReviewComment,
    ) -> DiffslicerResult<u64>;

    /// Post a reply under the review comment `comment_id` carries.
    /// Answers with the new comment's ID.
    async fn reply_to_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<u64>;

    /// Delete the review comment `comment_id` carries. A comment
    /// already gone stands as deleted.
    async fn delete_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
    ) -> DiffslicerResult<()>;

    /// Rewrite the review comment `comment_id` carries' body.
    async fn update_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<()>;

    /// Post one conversation comment on request `number` — on the
    /// request itself, not on a line of its diff.
    async fn post_pull_request_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        body: &str,
    ) -> DiffslicerResult<()>;

    /// Delete the conversation comment `comment_id` carries. A
    /// comment already gone stands as deleted.
    async fn delete_conversation_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
    ) -> DiffslicerResult<()>;

    /// Rewrite the conversation comment `comment_id` carries' body.
    async fn update_conversation_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<()>;

    /// The merge method the provider proposes for request `number`,
    /// `None` when it proposes none: the merge endpoint's own default
    /// rides then.
    async fn fetch_merge_method(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<Option<MergeMethod>>;

    /// Merge request `number` into the branch it merges into, by
    /// `method` (`None` standing the endpoint's own default).
    async fn merge_pull_request(
        &self,
        repo: &RepoRef,
        number: u64,
        method: Option<MergeMethod>,
    ) -> DiffslicerResult<()>;

    /// Close request `number` without merging it.
    async fn close_pull_request(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<()>;

    /// Set the thread `thread_id` carries resolved or unresolved —
    /// the whole thread stands or falls together.
    async fn set_review_thread_resolved(
        &self,
        repo: &RepoRef,
        number: u64,
        thread_id: &str,
        resolved: bool,
    ) -> DiffslicerResult<()>;

    /// The signed-in account: the login every surface greets by and
    /// the avatar image the API reports.
    async fn current_user(&self) -> DiffslicerResult<ProviderUser>;
}

/// The forge client for one repository: the adapter picked for its
/// kind, built from the token the caller holds. Callers build one
/// when they enter a repository — the kind and host come from the
/// resolved [`RepoRef`], the credential from wherever the caller
/// keeps it — and then ride only [`GitProvider`].
#[allow(clippy::large_enum_variant)]
pub enum GitProviderClient {
    Github(crate::github::GithubClient),
    Gitlab(crate::gitlab::GitlabClient),
    Gitea(crate::gitea::GiteaClient),
}

impl GitProviderClient {
    /// Build the client for `repo` from `token`: the kind's adapter
    /// against the remote's own API base.
    pub fn for_repo(repo: &RepoRef, token: SecretString) -> DiffslicerResult<Self> {
        Ok(match repo.kind {
            ProviderKind::Github => Self::Github(crate::github::GithubClient::with_api_base(
                token,
                &repo.api_base(),
            )?),
            ProviderKind::Gitlab => Self::Gitlab(crate::gitlab::GitlabClient::with_base_url(
                token,
                &repo.api_base(),
            )?),
            ProviderKind::Gitea => Self::Gitea(crate::gitea::GiteaClient::with_base_url(
                token,
                &repo.api_base(),
            )?),
        })
    }

    /// Build the client for `instance` from `token` — the same pick,
    /// keyed on the instance instead of a resolved remote.
    pub fn for_instance(
        instance: &ProviderInstance,
        token: SecretString,
    ) -> DiffslicerResult<Self> {
        Ok(match instance.kind {
            ProviderKind::Github => Self::Github(crate::github::GithubClient::with_api_base(
                token,
                &instance.api_base(),
            )?),
            ProviderKind::Gitlab => Self::Gitlab(crate::gitlab::GitlabClient::with_base_url(
                token,
                &instance.api_base(),
            )?),
            ProviderKind::Gitea => Self::Gitea(crate::gitea::GiteaClient::with_base_url(
                token,
                &instance.api_base(),
            )?),
        })
    }
}

macro_rules! forward {
    ($name:ident($($arg:ident : $ty:ty),* $(,)?) -> $ret:ty) => {
        async fn $name(&self, $($arg: $ty),*) -> $ret {
            match self {
                Self::Github(client) => {
                    <crate::github::GithubClient as GitProvider>::$name(client, $($arg),*).await
                }
                Self::Gitlab(client) => {
                    <crate::gitlab::GitlabClient as GitProvider>::$name(client, $($arg),*).await
                }
                Self::Gitea(client) => {
                    <crate::gitea::GiteaClient as GitProvider>::$name(client, $($arg),*).await
                }
            }
        }
    };
}

impl GitProvider for GitProviderClient {
    fn kind(&self) -> ProviderKind {
        match self {
            Self::Github(_) => ProviderKind::Github,
            Self::Gitlab(_) => ProviderKind::Gitlab,
            Self::Gitea(_) => ProviderKind::Gitea,
        }
    }
    forward!(list_open_pull_requests(repo: &RepoRef) -> DiffslicerResult<Vec<PullRequest>>);
    forward!(
        fetch_review_decisions(repo: &RepoRef) -> DiffslicerResult<Vec<(u64, ReviewDecision)>>
    );
    forward!(pull_request_head_sha(repo: &RepoRef, number: u64) -> DiffslicerResult<String>);
    forward!(
        fetch_pull_request_discussion(
            repo: &RepoRef,
            number: u64,
        ) -> DiffslicerResult<PullRequestDiscussion>
    );
    forward!(
        fetch_pull_request_reviews(
            repo: &RepoRef,
            number: u64,
        ) -> DiffslicerResult<Vec<PullRequestReview>>
    );
    forward!(
        fetch_review_threads(repo: &RepoRef, number: u64) -> DiffslicerResult<Vec<ReviewThread>>
    );
    forward!(fetch_check_runs(repo: &RepoRef, head_sha: &str) -> DiffslicerResult<Vec<CheckRun>>);
    forward!(
        fetch_pending_approvals(
            repo: &RepoRef,
            head_sha: &str,
        ) -> DiffslicerResult<Vec<PendingWorkflowRun>>
    );
    forward!(
        fetch_check_logs(repo: &RepoRef, check: &CheckRun) -> DiffslicerResult<WorkflowJobLog>
    );
    forward!(approve_workflow_run(repo: &RepoRef, run_id: u64) -> DiffslicerResult<()>);
    forward!(
        rerun_checks(
            repo: &RepoRef,
            checks: &[CheckRun],
            failed_only: bool,
        ) -> DiffslicerResult<()>
    );
    forward!(
        submit_review(
            repo: &RepoRef,
            number: u64,
            commit_id: &str,
            event: ReviewEvent,
            body: Option<&str>,
            comments: &[ReviewComment],
        ) -> DiffslicerResult<()>
    );
    forward!(
        create_review_comment(
            repo: &RepoRef,
            number: u64,
            commit_id: &str,
            comment: &ReviewComment,
        ) -> DiffslicerResult<u64>
    );
    forward!(
        reply_to_review_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
            body: &str,
        ) -> DiffslicerResult<u64>
    );
    forward!(
        delete_review_comment(repo: &RepoRef, number: u64, comment_id: u64) -> DiffslicerResult<()>
    );
    forward!(
        update_review_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
            body: &str,
        ) -> DiffslicerResult<()>
    );
    forward!(
        post_pull_request_comment(repo: &RepoRef, number: u64, body: &str) -> DiffslicerResult<()>
    );
    forward!(
        delete_conversation_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
        ) -> DiffslicerResult<()>
    );
    forward!(
        update_conversation_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
            body: &str,
        ) -> DiffslicerResult<()>
    );
    forward!(
        fetch_merge_method(repo: &RepoRef, number: u64) -> DiffslicerResult<Option<MergeMethod>>
    );
    forward!(
        merge_pull_request(
            repo: &RepoRef,
            number: u64,
            method: Option<MergeMethod>,
        ) -> DiffslicerResult<()>
    );
    forward!(close_pull_request(repo: &RepoRef, number: u64) -> DiffslicerResult<()>);
    forward!(
        set_review_thread_resolved(
            repo: &RepoRef,
            number: u64,
            thread_id: &str,
            resolved: bool,
        ) -> DiffslicerResult<()>
    );
    forward!(current_user() -> DiffslicerResult<ProviderUser>);
}

/// An error naming a provider call that would not stand — used by
/// adapters whose own error plumbing differs from the GitHub
/// client's. The message names the provider and the failure.
pub fn provider_error(kind: ProviderKind, message: impl Into<String>) -> DiffslicerError {
    DiffslicerError::Provider(format!("{}: {}", kind.as_str(), message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_remotes() {
        let repo = parse_remote("git@github.com:owner/repo.git").expect("the remote");
        assert_eq!(repo.kind, ProviderKind::Github);
        assert_eq!(repo.host, "github.com");
        assert_eq!(repo.path, "owner/repo");
        assert_eq!(repo.owner_and_name(), Some(("owner", "repo")));
        assert_eq!(
            parse_remote("https://github.com/owner/repo").unwrap().path,
            "owner/repo"
        );
        // Deeper paths on github.com are not repository roots.
        assert_eq!(parse_remote("https://github.com/owner/repo/sub"), None);
    }

    #[test]
    fn parses_gitlab_remotes_with_deep_namespaces() {
        let repo = parse_remote("git@gitlab.com:group/sub/repo.git").expect("the remote");
        assert_eq!(repo.kind, ProviderKind::Gitlab);
        assert_eq!(repo.path, "group/sub/repo");
        assert_eq!(repo.owner_and_name(), None);
        assert_eq!(
            parse_remote("ssh://git@gitlab.com/group/repo.git")
                .unwrap()
                .path,
            "group/repo"
        );
        assert_eq!(
            parse_remote("https://gitlab.com/group/repo/").unwrap().path,
            "group/repo"
        );
    }

    #[test]
    fn profile_urls_name_their_own_forge() {
        assert_eq!(
            ProviderKind::Github.profile_url("octo"),
            "https://github.com/octo"
        );
        assert_eq!(
            ProviderKind::Gitlab.profile_url("octo"),
            "https://gitlab.com/octo"
        );
        assert_eq!(
            ProviderKind::Gitea.profile_url("octo"),
            "https://gitea.com/octo"
        );
        assert_eq!(
            ProviderKind::Gitea.profile_url_on("git.example.com", "octo"),
            "https://git.example.com/octo"
        );
    }

    #[test]
    fn parses_gitea_remotes() {
        let repo = parse_remote("git@gitea.com:owner/repo.git").expect("the remote");
        assert_eq!(repo.kind, ProviderKind::Gitea);
        assert_eq!(repo.path, "owner/repo");
        assert_eq!(repo.owner_and_name(), Some(("owner", "repo")));
        assert_eq!(repo.api_base(), "https://gitea.com/api/v1");
        // Gitea repositories are exactly two segments.
        assert_eq!(parse_remote("https://gitea.com/owner/repo/sub"), None);
        // A self-hosted instance needs its host named as an instance.
        assert_eq!(parse_remote("https://git.example.com/owner/repo"), None);
        let instances = vec![
            ProviderInstance::from_web_url(
                ProviderKind::Gitea,
                "Self-hosted",
                "https://git.example.com:8443",
            )
            .expect("the instance"),
        ];
        let repo = parse_remote_with_instances(
            "ssh://git@git.example.com:8443/owner/repo.git",
            &instances,
        )
        .expect("the configured instance");
        assert_eq!(repo.kind, ProviderKind::Gitea);
        assert_eq!(repo.instance_id, instances[0].id);
        assert_eq!(repo.path, "owner/repo");
        assert_eq!(repo.api_base(), "https://git.example.com:8443/api/v1");
        // The port is part of the instance: the port-less twin is unserved.
        assert_eq!(
            parse_remote_with_instances("ssh://git@git.example.com/owner/repo.git", &instances),
            None
        );
    }

    #[test]
    fn parses_enterprise_and_self_hosted_instances() {
        let instances = vec![
            ProviderInstance::from_web_url(ProviderKind::Github, "EE", "https://gh.example.com")
                .expect("the EE instance"),
            ProviderInstance::from_web_url(
                ProviderKind::Gitlab,
                "GitLab",
                "https://gl.example.com/",
            )
            .expect("the GitLab instance"),
        ];
        let ee = parse_remote_with_instances("git@gh.example.com:owner/repo.git", &instances)
            .expect("the EE remote");
        assert_eq!(ee.kind, ProviderKind::Github);
        assert_eq!(ee.instance_id, "custom-gh-example-com");
        // GitHub Enterprise's API rides /api/v3 on the host itself.
        assert_eq!(ee.api_base(), "https://gh.example.com/api/v3");
        let gl = parse_remote_with_instances("git@gl.example.com:group/sub/repo.git", &instances)
            .expect("the self-hosted remote");
        assert_eq!(gl.kind, ProviderKind::Gitlab);
        assert_eq!(gl.path, "group/sub/repo");
        assert_eq!(gl.api_base(), "https://gl.example.com/api/v4");
        // The preconfigured hosts classify only when the caller
        // stands them: the list above names two custom instances
        // alone, so github.com stays unserved here.
        assert_eq!(
            parse_remote_with_instances("git@github.com:owner/repo.git", &instances),
            None
        );
        let mut all = instances.clone();
        all.extend(ProviderInstance::default_instances());
        assert_eq!(
            parse_remote_with_instances("git@github.com:owner/repo.git", &all)
                .unwrap()
                .instance_id,
            "github"
        );
        // Unnamed hosts stay unserved.
        assert_eq!(
            parse_remote_with_instances("git@other.example.com:owner/repo.git", &instances),
            None
        );
    }

    #[test]
    fn instances_come_from_web_urls_and_api_bases_derive() {
        let defaults = ProviderInstance::default_instances();
        assert_eq!(defaults.len(), 3);
        assert_eq!(defaults[0].id, "github");
        assert_eq!(defaults[0].api_base(), "https://api.github.com");
        assert_eq!(defaults[1].api_base(), "https://gitlab.com/api/v4");
        assert_eq!(defaults[2].api_base(), "https://gitea.com/api/v1");
        assert_eq!(
            ProviderInstance::from_web_url(ProviderKind::Gitlab, "", "https://GL.Example.com")
                .unwrap()
                .name,
            "GitLab (gl.example.com)"
        );
        assert!(
            ProviderInstance::from_web_url(ProviderKind::Github, "x", "gh.example.com").is_err()
        );
        assert!(ProviderInstance::from_web_url(ProviderKind::Github, "x", "https://").is_err());
    }

    #[test]
    fn unserved_hosts_and_malformed_urls_answer_none() {
        assert_eq!(parse_remote(""), None);
        assert_eq!(parse_remote("https://example.com/owner/repo.git"), None);
        // Self-hosted instances are not classified yet.
        assert_eq!(parse_remote("git@gitlab.example.com:owner/repo.git"), None);
        assert_eq!(parse_remote("https://github.com/owner"), None);
        assert_eq!(parse_remote("ftp://github.com/owner/repo"), None);
    }
}
