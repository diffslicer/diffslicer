//! The Gitea adapter: the [`GitProvider`] trait over Gitea's REST API
//! v1, on `gitea.com` or a self-hosted instance.
//!
//! The client rides the workspace's reqwest transport directly, the
//! way the GitLab adapter does — Gitea's API is plain JSON over a
//! personal access token (`Authorization: token …`), and the base URL
//! is a field, not a constant: [`RepoRef::api_base`] spells
//! `https://{host}/api/v1` for whatever host the remote names, so a
//! self-hosted instance joins by storing a sign-in for its host.
//!
//! Normalization into the common model happens here, at the
//! boundary: Gitea's Actions jobs become [`CheckRun`]s (commit
//! statuses stand behind them for instances without the Actions
//! runs endpoint), its review comments — grouped by their
//! `in_reply_to_id` parentage — become [`ReviewThread`]s, and its
//! pull requests become [`PullRequest`]s. What Gitea cannot
//! express degrades honestly: there is no computed review decision
//! (an empty list), no fork-approval gate (an empty pending
//! list), and no thread resolution (an error naming the gap,
//! never a faked stand).

use reqwest::Method;
use secrecy::{ExposeSecret as _, SecretString};

use crate::provider::{
    CheckRun, GitProvider, MergeMethod, PendingWorkflowRun, ProviderKind, ProviderUser,
    PullRequest, PullRequestComment, PullRequestDiscussion, PullRequestReview, RepoRef,
    ReviewComment, ReviewCommentSide, ReviewDecision, ReviewEvent, ReviewState, ReviewThread,
    ReviewThreadComment, ThreadComment, WorkflowJobLog, provider_error,
};
use diffslicer_core::{DiffslicerError, DiffslicerResult};

/// The default API base: `gitea.com`'s REST API v1.
pub const GITEA_COM_API_BASE: &str = "https://gitea.com/api/v1";

/// One page of a paginated Gitea list.
const PAGE_SIZE: u32 = 100;

/// The Gitea API client: one token, one base URL, every call
/// authenticated with `Authorization: token …`.
pub struct GiteaClient {
    http: reqwest::Client,
    /// The API root, without a trailing slash — e.g.
    /// `https://gitea.com/api/v1` or a self-hosted instance's.
    base_url: String,
    token: SecretString,
}

impl GiteaClient {
    /// The client for `token` against `gitea.com`.
    pub fn try_new(token: SecretString) -> DiffslicerResult<Self> {
        Self::with_base_url(token, GITEA_COM_API_BASE)
    }

    /// The client for `token` against `base_url` — the seam a
    /// self-hosted instance uses: any Gitea REST API root, trailing
    /// slash trimmed.
    pub fn with_base_url(token: SecretString, base_url: &str) -> DiffslicerResult<Self> {
        let http = reqwest::Client::builder()
            .user_agent(format!("diffslicer/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| {
                DiffslicerError::Provider(format!("cannot build the Gitea client: {err}"))
            })?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
        })
    }

    /// The `owner/repo` segment for `repo` — Gitea keys every
    /// repository endpoint on exactly two segments.
    fn repo_segment(repo: &RepoRef) -> DiffslicerResult<(String, String)> {
        if repo.kind != ProviderKind::Gitea {
            return Err(provider_error(
                repo.kind,
                "a Gitea client cannot serve a non-Gitea repository",
            ));
        }
        let Some((owner, name)) = repo.owner_and_name() else {
            return Err(provider_error(
                ProviderKind::Gitea,
                format!(
                    "a Gitea client cannot serve the repository path `{}`",
                    repo.path
                ),
            ));
        };
        Ok((
            urlencoding::encode(owner).into_owned(),
            urlencoding::encode(name).into_owned(),
        ))
    }

    /// `repos/{owner}/{repo}/…` — the repository prefix every
    /// repository-scoped call rides.
    fn repos_prefix(repo: &RepoRef) -> DiffslicerResult<String> {
        let (owner, name) = Self::repo_segment(repo)?;
        Ok(format!("repos/{owner}/{name}"))
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url, path.trim_start_matches('/'))
    }

    /// Send `method` to `path` (relative to the API root) and read
    /// the answer as JSON into `T`.
    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> DiffslicerResult<T> {
        let text = self.request_text(method, path, body).await?;
        serde_json::from_str(&text).map_err(|err| {
            DiffslicerError::Provider(format!("the Gitea API's answer is not JSON: {err}"))
        })
    }

    /// Send `method` to `path` and read the answer as text: a
    /// failure names itself (a rejected sign-in in as many words,
    /// any other status with the body's first line), success hands
    /// the body back.
    async fn request_text(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> DiffslicerResult<String> {
        let mut builder = self.http.request(method.clone(), self.url(path)).header(
            "Authorization",
            format!("token {}", self.token.expose_secret()),
        );
        if let Some(body) = body {
            builder = builder.json(body);
        }
        let response = builder.send().await.map_err(|err| {
            DiffslicerError::Provider(format!("cannot reach the Gitea API: {err}"))
        })?;
        let status = response.status();
        let text = response.text().await.map_err(|err| {
            DiffslicerError::Provider(format!("the Gitea API's answer could not be read: {err}"))
        })?;
        if status.is_success() {
            return Ok(text);
        }
        Err(status_error(status, method.as_str(), path, &text))
    }

    /// Send `method` to `path` for an answer whose body carries
    /// nothing the caller reads — the status is the whole story.
    /// A `404` stands as success when `tolerate_404`: deleting a
    /// comment already gone is the deletion landing, not a failure.
    async fn request_unit(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
        tolerate_404: bool,
    ) -> DiffslicerResult<()> {
        let mut builder = self.http.request(method.clone(), self.url(path)).header(
            "Authorization",
            format!("token {}", self.token.expose_secret()),
        );
        if let Some(body) = body {
            builder = builder.json(body);
        }
        let response = builder.send().await.map_err(|err| {
            DiffslicerError::Provider(format!("cannot reach the Gitea API: {err}"))
        })?;
        let status = response.status();
        if status.is_success() || (tolerate_404 && status == reqwest::StatusCode::NOT_FOUND) {
            return Ok(());
        }
        let text = response.text().await.unwrap_or_default();
        Err(status_error(status, method.as_str(), path, &text))
    }

    /// Every page of the list at `path`, in the API's order. Gitea
    /// paginates with `limit`/`page` (GitLab's `per_page` spelling
    /// is ignored), so the separator is picked from the path.
    async fn get_all<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> DiffslicerResult<Vec<T>> {
        let mut all = Vec::new();
        let mut page = 1u32;
        loop {
            let separator = if path.contains('?') { '&' } else { '?' };
            let page_items: Vec<T> = self
                .request(
                    Method::GET,
                    &format!("{path}{separator}limit={PAGE_SIZE}&page={page}"),
                    None,
                )
                .await?;
            let last = page_items.len() < usize::try_from(PAGE_SIZE).unwrap_or(usize::MAX);
            all.extend(page_items);
            if last {
                break;
            }
            page += 1;
        }
        Ok(all)
    }

    /// One pull request, by number — the head SHA and the overview
    /// both read it.
    async fn pull(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<ApiPull> {
        self.request(
            Method::GET,
            &format!("{}/pulls/{number}", Self::repos_prefix(repo)?),
            None,
        )
        .await
    }

    /// The review threads assembled from the reviews and their
    /// comments — the route instances without the flat
    /// `pulls/{index}/comments` endpoint take. Pending reviews'
    /// comments stay out, the way the flat route excludes them;
    /// a review whose comments fail to read stands out rather
    /// than losing the whole list.
    async fn review_threads_via_reviews(
        &self,
        prefix: &str,
        number: u64,
    ) -> DiffslicerResult<Vec<ReviewThread>> {
        let reviews: Vec<ApiReview> = self
            .request(
                Method::GET,
                &format!("{prefix}/pulls/{number}/reviews"),
                None,
            )
            .await?;
        let mut comments = Vec::new();
        for review in reviews {
            if review
                .state
                .as_deref()
                .is_some_and(|state| state.trim().eq_ignore_ascii_case("pending"))
            {
                continue;
            }
            comments.extend(
                self.get_all(&format!(
                    "{prefix}/pulls/{number}/reviews/{}/comments",
                    review.id
                ))
                .await
                .unwrap_or_default(),
            );
        }
        Ok(threads_from_review_comments(&comments))
    }

    /// The commit's workflow jobs from the Actions API — every run
    /// on `head_sha`, each one's jobs in API order. An instance
    /// without the runs endpoint (older Gitea) errors here, and
    /// the caller falls back to commit statuses.
    async fn actions_checks(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Vec<CheckRun>> {
        let prefix = Self::repos_prefix(repo)?;
        let runs: ApiWorkflowRuns = self
            .request(
                Method::GET,
                &format!(
                    "{prefix}/actions/runs?head_sha={}",
                    urlencoding::encode(head_sha)
                ),
                None,
            )
            .await?;
        let mut checks = Vec::new();
        for run in runs.workflow_runs {
            let jobs: ApiWorkflowJobs = self
                .request(
                    Method::GET,
                    &format!("{prefix}/actions/runs/{}/jobs", run.id),
                    None,
                )
                .await?;
            checks.extend(jobs.jobs.into_iter().map(|job| job_to_check(job, &run)));
        }
        Ok(checks)
    }

    /// The commit's checks from its commit statuses — the fallback
    /// for instances without the Actions runs endpoint and for CI
    /// that only posts statuses. The endpoint reports every status
    /// ever posted for the commit — one per CI re-run of a context
    /// — so only the latest report per context stands, the way
    /// GitHub's `filter=latest` reads it.
    async fn status_checks(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Vec<CheckRun>> {
        let statuses: Vec<ApiStatus> = self
            .get_all(&format!(
                "{}/commits/{}/statuses",
                Self::repos_prefix(repo)?,
                urlencoding::encode(head_sha)
            ))
            .await?;
        let web_base = format!("https://{}", repo.host);
        Ok(latest_statuses(statuses)
            .into_iter()
            .map(|status| status_to_check(status, &web_base))
            .collect())
    }
}

#[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
impl GitProvider for GiteaClient {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gitea
    }

    async fn list_open_pull_requests(&self, repo: &RepoRef) -> DiffslicerResult<Vec<PullRequest>> {
        let pulls: Vec<ApiPull> = self
            .get_all(&format!("{}/pulls?state=open", Self::repos_prefix(repo)?))
            .await?;
        Ok(pulls.into_iter().map(to_pull_request).collect())
    }

    async fn fetch_review_decisions(
        &self,
        _repo: &RepoRef,
    ) -> DiffslicerResult<Vec<(u64, ReviewDecision)>> {
        // Gitea computes no review decision: the rows stand badge-less.
        Ok(Vec::new())
    }

    async fn pull_request_head_sha(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<String> {
        let pull = self.pull(repo, number).await?;
        pull.head
            .map(|head| head.sha.trim().to_owned())
            .filter(|sha| !sha.is_empty())
            .ok_or_else(|| {
                DiffslicerError::Provider(format!("pull request #{number} reports no head commit"))
            })
    }

    async fn fetch_pull_request_discussion(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<PullRequestDiscussion> {
        let pull = self.pull(repo, number).await?;
        let comments: Vec<ApiIssueComment> = self
            .get_all(&format!(
                "{}/issues/{number}/comments",
                Self::repos_prefix(repo)?
            ))
            .await?;
        Ok(to_pull_request_discussion(pull, comments))
    }

    async fn fetch_pull_request_reviews(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<Vec<PullRequestReview>> {
        let prefix = Self::repos_prefix(repo)?;
        let reviews: Vec<ApiReview> = self
            .request(
                Method::GET,
                &format!("{prefix}/pulls/{number}/reviews"),
                None,
            )
            .await?;
        let mut out = Vec::with_capacity(reviews.len());
        for review in reviews {
            // A review's comments ride their own endpoint; a failed
            // read stands the review without them rather than losing
            // the whole list.
            let comments = self
                .get_all(&format!(
                    "{prefix}/pulls/{number}/reviews/{}/comments",
                    review.id
                ))
                .await
                .unwrap_or_default()
                .into_iter()
                .map(review_comment_from_api)
                .collect();
            out.push(to_pull_request_review(review, comments));
        }
        Ok(out)
    }

    async fn fetch_review_threads(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<Vec<ReviewThread>> {
        let prefix = Self::repos_prefix(repo)?;
        match self
            .get_all::<ApiReviewComment>(&format!("{prefix}/pulls/{number}/comments"))
            .await
        {
            Ok(comments) => Ok(threads_from_review_comments(&comments)),
            // Older Gitea has no flat `pulls/{index}/comments` route
            // (it 404s): assemble the threads from the reviews and
            // their comments instead — the same reads the reviews
            // list rides.
            Err(err) if err.to_string().contains("404") => {
                self.review_threads_via_reviews(&prefix, number).await
            }
            Err(err) => Err(err),
        }
    }

    async fn fetch_check_runs(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Vec<CheckRun>> {
        // The Actions API is the source of truth: a job's status
        // there settles when the job settles. Commit statuses lag
        // behind — Gitea posts a fresh `pending` row per transition
        // and its `updated_at` is just `created_at`, so the latest
        // report per context is a guess, not a fact. Instances too
        // old for the runs endpoint, and non-Actions CI that only
        // ever posts statuses, fall back to the statuses read.
        match self.actions_checks(repo, head_sha).await {
            Ok(checks) if !checks.is_empty() => Ok(checks),
            Ok(_) => self.status_checks(repo, head_sha).await,
            Err(err) => {
                tracing::debug!("the Actions runs read fell back to commit statuses: {err}");
                self.status_checks(repo, head_sha).await
            }
        }
    }

    async fn fetch_pending_approvals(
        &self,
        _repo: &RepoRef,
        _head_sha: &str,
    ) -> DiffslicerResult<Vec<PendingWorkflowRun>> {
        // Gitea has no fork-approval gate for commit statuses.
        Ok(Vec::new())
    }

    async fn fetch_check_logs(
        &self,
        repo: &RepoRef,
        check: &CheckRun,
    ) -> DiffslicerResult<WorkflowJobLog> {
        // The job's steps ride its detail read — best effort: a
        // failed read leaves the log text standing alone.
        let steps = match self
            .request::<ApiWorkflowJob>(
                Method::GET,
                &format!("{}/actions/jobs/{}", Self::repos_prefix(repo)?, check.id),
                None,
            )
            .await
        {
            Ok(job) => job.steps.into_iter().map(step_to_log_step).collect(),
            Err(_) => Vec::new(),
        };
        // The log serves once the job settles; mid-run there is no
        // log to read yet, and the sheet stands its wait.
        let (text, error) = if check.status.eq_ignore_ascii_case("completed") {
            match self
                .request_text(
                    Method::GET,
                    &format!(
                        "{}/actions/jobs/{}/logs",
                        Self::repos_prefix(repo)?,
                        check.id
                    ),
                    None,
                )
                .await
            {
                Ok(text) => (Some(text), None),
                Err(err) => (None, Some(err.to_string())),
            }
        } else {
            (None, None)
        };
        Ok(WorkflowJobLog {
            workflow_name: None,
            name: check.name.clone(),
            status: check.status.clone(),
            conclusion: check.conclusion.clone(),
            started_at: check.started_at.clone(),
            completed_at: check.completed_at.clone(),
            text,
            error,
            steps,
        })
    }

    async fn approve_workflow_run(&self, _repo: &RepoRef, _run_id: u64) -> DiffslicerResult<()> {
        Err(provider_error(
            ProviderKind::Gitea,
            "Gitea has no workflow-run approval to post",
        ))
    }

    async fn rerun_checks(
        &self,
        repo: &RepoRef,
        checks: &[CheckRun],
        failed_only: bool,
    ) -> DiffslicerResult<()> {
        // The run's ID anchors the re-run (`check_suite_id` on an
        // Actions check); checks from the statuses fallback carry
        // none and cannot be re-run through the API.
        let mut run_ids: Vec<u64> = Vec::new();
        for check in checks {
            if let Some(run_id) = check.check_suite_id
                && !run_ids.contains(&run_id)
            {
                run_ids.push(run_id);
            }
        }
        if run_ids.is_empty() {
            return Err(provider_error(
                ProviderKind::Gitea,
                "these checks carry no workflow run to re-run",
            ));
        }
        let endpoint = if failed_only {
            "rerun-failed-jobs"
        } else {
            "rerun"
        };
        for run_id in run_ids {
            self.request_unit(
                Method::POST,
                &format!(
                    "{}/actions/runs/{run_id}/{endpoint}",
                    Self::repos_prefix(repo)?
                ),
                None,
                false,
            )
            .await?;
        }
        Ok(())
    }

    async fn submit_review(
        &self,
        repo: &RepoRef,
        number: u64,
        commit_id: &str,
        event: ReviewEvent,
        body: Option<&str>,
        comments: &[ReviewComment],
    ) -> DiffslicerResult<()> {
        let payload = serde_json::json!({
            "commit_id": commit_id,
            "event": event.as_str(),
            "body": body.unwrap_or(""),
            "comments": comments.iter().map(review_comment_payload).collect::<Vec<_>>(),
        });
        self.request_unit(
            Method::POST,
            &format!("{}/pulls/{number}/reviews", Self::repos_prefix(repo)?),
            Some(&payload),
            false,
        )
        .await
    }

    async fn create_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        commit_id: &str,
        comment: &ReviewComment,
    ) -> DiffslicerResult<u64> {
        let mut payload = review_comment_payload(comment);
        payload["commit_id"] = serde_json::json!(commit_id);
        let answer: serde_json::Value = self
            .request(
                Method::POST,
                &format!("{}/pulls/{number}/comments", Self::repos_prefix(repo)?),
                Some(&payload),
            )
            .await?;
        answer
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                DiffslicerError::Provider("the Gitea API's answer carries no comment id".to_owned())
            })
    }

    async fn reply_to_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<u64> {
        let answer: serde_json::Value = self
            .request(
                Method::POST,
                &format!(
                    "{}/pulls/{number}/comments/{comment_id}/replies",
                    Self::repos_prefix(repo)?
                ),
                Some(&serde_json::json!({ "body": body })),
            )
            .await?;
        answer
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                DiffslicerError::Provider("the Gitea API's answer carries no comment id".to_owned())
            })
    }

    async fn delete_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
    ) -> DiffslicerResult<()> {
        self.request_unit(
            Method::DELETE,
            &format!(
                "{}/pulls/{number}/comments/{comment_id}",
                Self::repos_prefix(repo)?
            ),
            None,
            true,
        )
        .await
    }

    async fn update_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<()> {
        self.request_unit(
            Method::PATCH,
            &format!(
                "{}/pulls/{number}/comments/{comment_id}",
                Self::repos_prefix(repo)?
            ),
            Some(&serde_json::json!({ "body": body })),
            false,
        )
        .await
    }

    async fn post_pull_request_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        body: &str,
    ) -> DiffslicerResult<()> {
        self.request_unit(
            Method::POST,
            &format!("{}/issues/{number}/comments", Self::repos_prefix(repo)?),
            Some(&serde_json::json!({ "body": body })),
            false,
        )
        .await
    }

    async fn delete_conversation_comment(
        &self,
        repo: &RepoRef,
        _number: u64,
        comment_id: u64,
    ) -> DiffslicerResult<()> {
        self.request_unit(
            Method::DELETE,
            &format!("{}/issues/comments/{comment_id}", Self::repos_prefix(repo)?),
            None,
            true,
        )
        .await
    }

    async fn update_conversation_comment(
        &self,
        repo: &RepoRef,
        _number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<()> {
        self.request_unit(
            Method::PATCH,
            &format!("{}/issues/comments/{comment_id}", Self::repos_prefix(repo)?),
            Some(&serde_json::json!({ "body": body })),
            false,
        )
        .await
    }

    async fn fetch_merge_method(
        &self,
        _repo: &RepoRef,
        _number: u64,
    ) -> DiffslicerResult<Option<MergeMethod>> {
        // Gitea reports no per-request merge-method proposal the
        // merge endpoint would override; its own default rides.
        Ok(None)
    }

    async fn merge_pull_request(
        &self,
        repo: &RepoRef,
        number: u64,
        method: Option<MergeMethod>,
    ) -> DiffslicerResult<()> {
        let payload = match method {
            Some(MergeMethod::Merge) => serde_json::json!({ "do": "merge" }),
            Some(MergeMethod::Squash) => serde_json::json!({ "do": "squash" }),
            Some(MergeMethod::Rebase) => serde_json::json!({ "do": "rebase" }),
            None => serde_json::json!({}),
        };
        self.request_unit(
            Method::POST,
            &format!("{}/pulls/{number}/merge", Self::repos_prefix(repo)?),
            Some(&payload),
            false,
        )
        .await
    }

    async fn close_pull_request(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<()> {
        self.request_unit(
            Method::PATCH,
            &format!("{}/pulls/{number}", Self::repos_prefix(repo)?),
            Some(&serde_json::json!({ "state": "closed" })),
            false,
        )
        .await
    }

    async fn set_review_thread_resolved(
        &self,
        _repo: &RepoRef,
        _number: u64,
        _thread_id: &str,
        _resolved: bool,
    ) -> DiffslicerResult<()> {
        Err(provider_error(
            ProviderKind::Gitea,
            "Gitea review comments cannot be resolved through the API",
        ))
    }

    async fn current_user(&self) -> DiffslicerResult<ProviderUser> {
        let user: ApiUser = self.request(Method::GET, "user", None).await?;
        Ok(ProviderUser {
            login: author_login(&user),
            avatar_url: user.avatar_url.filter(|url| !url.trim().is_empty()),
        })
    }
}

// ----------------------------------------------------------------------
// The API's shapes — lenient: a field Gitea may omit or misspell
// degrades to its default, never rejects the whole answer.
// ----------------------------------------------------------------------

fn null_as_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(<Option<String> as serde::Deserialize>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(serde::Deserialize)]
struct ApiUser {
    #[serde(default, deserialize_with = "null_as_empty")]
    login: String,
    #[serde(default)]
    avatar_url: Option<String>,
}

fn author_login(user: &ApiUser) -> String {
    user.login.trim().to_owned()
}

#[derive(serde::Deserialize)]
struct ApiRepoRef {
    #[serde(default, deserialize_with = "null_as_empty")]
    full_name: String,
}

#[derive(serde::Deserialize)]
struct ApiHead {
    #[serde(default, rename = "ref", deserialize_with = "null_as_empty")]
    ref_: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    sha: String,
    #[serde(default)]
    repo: Option<ApiRepoRef>,
}

#[derive(serde::Deserialize)]
struct ApiPull {
    number: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    title: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    body: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    created_at: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    updated_at: String,
    #[serde(default)]
    user: Option<ApiUser>,
    #[serde(default)]
    head: Option<ApiHead>,
    #[serde(default)]
    base: Option<ApiHead>,
}

#[derive(serde::Deserialize)]
struct ApiIssueComment {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    body: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    created_at: String,
    #[serde(default)]
    user: Option<ApiUser>,
}

#[derive(serde::Deserialize)]
struct ApiReview {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    body: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    submitted_at: String,
    #[serde(default)]
    user: Option<ApiUser>,
}

#[derive(serde::Deserialize)]
struct ApiReviewComment {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    body: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    created_at: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    path: String,
    #[serde(default)]
    new_line: Option<u32>,
    #[serde(default)]
    old_line: Option<u32>,
    #[serde(default)]
    line: Option<u32>,
    side: Option<String>,
    start_line: Option<u32>,
    start_side: Option<String>,
    original_line: Option<u32>,
    position: Option<u32>,
    original_position: Option<u32>,
    #[serde(default)]
    in_reply_to_id: Option<u64>,
    #[serde(default)]
    user: Option<ApiUser>,
}

#[derive(serde::Deserialize)]
struct ApiStatus {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    context: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    state: String,
    #[serde(default)]
    target_url: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    created_at: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    updated_at: String,
}

/// One workflow run as the Actions API lists it — only the fields
/// the checks read.
#[derive(serde::Deserialize)]
struct ApiWorkflowRun {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    display_title: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    event: String,
}

/// The runs list's envelope: `workflow_runs`, never a bare array.
#[derive(serde::Deserialize)]
struct ApiWorkflowRuns {
    #[serde(default)]
    workflow_runs: Vec<ApiWorkflowRun>,
}

/// One workflow job as the Actions API lists it. `status` is the
/// GitHub-shaped spelling the server folds its own states into
/// (`queued` / `pending` / `requested` / `in_progress` /
/// `completed`), `conclusion` standing only when completed.
#[derive(serde::Deserialize)]
struct ApiWorkflowJob {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    name: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    status: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    conclusion: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    run_id: u64,
    #[serde(default)]
    steps: Vec<ApiWorkflowStep>,
    #[serde(default, deserialize_with = "null_as_empty")]
    started_at: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    completed_at: String,
}

/// The jobs list's envelope: `jobs`, never a bare array.
#[derive(serde::Deserialize)]
struct ApiWorkflowJobs {
    #[serde(default)]
    jobs: Vec<ApiWorkflowJob>,
}

/// One step of a workflow job, as the job detail carries it.
#[derive(serde::Deserialize)]
struct ApiWorkflowStep {
    #[serde(default, deserialize_with = "null_as_empty")]
    name: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    status: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    conclusion: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    started_at: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    completed_at: String,
}

// ----------------------------------------------------------------------
// Normalization into the common model
// ----------------------------------------------------------------------

fn to_pull_request(pull: ApiPull) -> PullRequest {
    let head_repo = pull
        .head
        .as_ref()
        .and_then(|head| head.repo.as_ref())
        .map(|repo| repo.full_name.trim().to_owned())
        .filter(|name| !name.is_empty());
    PullRequest {
        number: pull.number,
        title: pull.title.trim().to_owned(),
        author: pull.user.as_ref().map_or_else(String::new, author_login),
        head_repo,
        fork: match pull.head.as_ref().and_then(|head| head.repo.as_ref()) {
            None => true,
            Some(head_repo) => pull
                .base
                .as_ref()
                .and_then(|base| base.repo.as_ref())
                .is_some_and(|base_repo| {
                    !head_repo.full_name.trim().is_empty()
                        && head_repo.full_name.trim() != base_repo.full_name.trim()
                }),
        },
        head_ref: pull
            .head
            .as_ref()
            .map_or_else(String::new, |head| head.ref_.trim().to_owned()),
        base_ref: pull
            .base
            .as_ref()
            .map_or_else(String::new, |base| base.ref_.trim().to_owned()),
        head_sha: pull
            .head
            .as_ref()
            .map(|head| head.sha.trim().to_owned())
            .filter(|sha| !sha.is_empty()),
        updated_at: pull.updated_at,
        review_decision: None,
    }
}

fn to_pull_request_discussion(
    pull: ApiPull,
    comments: Vec<ApiIssueComment>,
) -> PullRequestDiscussion {
    let head_repo = pull
        .head
        .as_ref()
        .and_then(|head| head.repo.as_ref())
        .map(|repo| repo.full_name.trim().to_owned())
        .filter(|name| !name.is_empty());
    PullRequestDiscussion {
        body: pull.body,
        author: pull.user.as_ref().map_or_else(String::new, author_login),
        author_avatar: pull
            .user
            .and_then(|user| user.avatar_url.filter(|url| !url.trim().is_empty())),
        created_at: pull.created_at,
        head_repo,
        head_ref: pull
            .head
            .as_ref()
            .map_or_else(String::new, |head| head.ref_.trim().to_owned()),
        base_ref: pull
            .base
            .as_ref()
            .map_or_else(String::new, |base| base.ref_.trim().to_owned()),
        fork: pull
            .head
            .as_ref()
            .and_then(|head| head.repo.as_ref())
            .is_none(),
        comments: comments.into_iter().map(to_pull_request_comment).collect(),
    }
}

fn to_pull_request_comment(comment: ApiIssueComment) -> PullRequestComment {
    PullRequestComment {
        id: comment.id,
        author: comment.user.as_ref().map_or_else(String::new, author_login),
        avatar_url: comment
            .user
            .and_then(|user| user.avatar_url.filter(|url| !url.trim().is_empty())),
        body: comment.body,
        created_at: comment.created_at,
    }
}

fn review_state_from_api(state: Option<&str>) -> ReviewState {
    match state
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "approved" => ReviewState::Approved,
        "changes_requested" => ReviewState::ChangesRequested,
        "dismissed" => ReviewState::Dismissed,
        "pending" => ReviewState::Pending,
        _ => ReviewState::Commented,
    }
}

fn to_pull_request_review(
    review: ApiReview,
    comments: Vec<ReviewThreadComment>,
) -> PullRequestReview {
    PullRequestReview {
        id: review.id,
        author: review.user.as_ref().map_or_else(String::new, author_login),
        avatar_url: review
            .user
            .and_then(|user| user.avatar_url.filter(|url| !url.trim().is_empty())),
        state: review_state_from_api(review.state.as_deref()),
        body: review.body,
        submitted_at: (!review.submitted_at.trim().is_empty()).then_some(review.submitted_at),
        comments,
    }
}

fn comment_side(comment: &ApiReviewComment) -> ReviewCommentSide {
    match comment.side.as_deref() {
        Some("LEFT") => ReviewCommentSide::Original,
        Some("RIGHT") => ReviewCommentSide::Modified,
        _ if comment.new_line.is_some() => ReviewCommentSide::Modified,
        _ if comment.old_line.is_some() => ReviewCommentSide::Original,
        _ if comment.original_position.is_some_and(|n| n > 0) => ReviewCommentSide::Original,
        _ => ReviewCommentSide::Modified,
    }
}

fn comment_line(comment: &ApiReviewComment) -> Option<u32> {
    // Older versions use position and original_position for the two
    // sides. On newer versions an absent line can mean a lost anchor.
    let line = comment.line.or(comment.new_line).or(comment.old_line);
    if comment.original_line.is_some_and(|n| n > 0) {
        return line;
    }
    line.or_else(|| comment.position.filter(|&n| n > 0))
        .or_else(|| comment.original_position.filter(|&n| n > 0))
}

fn review_comment_from_api(comment: ApiReviewComment) -> ReviewThreadComment {
    let line = comment_line(&comment);
    let side = comment_side(&comment);
    ReviewThreadComment {
        id: comment.id,
        author: comment.user.as_ref().map_or_else(String::new, author_login),
        avatar_url: comment
            .user
            .and_then(|user| user.avatar_url.filter(|url| !url.trim().is_empty())),
        body: comment.body,
        created_at: comment.created_at,
        path: comment.path,
        line,
        start_line: comment.start_line.filter(|_| {
            comment
                .start_side
                .as_deref()
                .is_none_or(|start| start == side.as_str())
        }),
        file_level: line.is_none() && comment.original_line.unwrap_or_default() == 0,
        side,
    }
}

fn thread_comment_from_api(comment: &ApiReviewComment) -> ThreadComment {
    ThreadComment {
        database_id: comment.id,
        node_id: format!("gitea:{}", comment.id),
        author: comment.user.as_ref().map_or_else(String::new, author_login),
        avatar_url: comment
            .user
            .as_ref()
            .and_then(|user| user.avatar_url.clone().filter(|url| !url.trim().is_empty())),
        body: comment.body.clone(),
        created_at: comment.created_at.clone(),
        path: comment.path.clone(),
        line: comment_line(comment),
        side: comment_side(comment),
        reply_to: comment
            .in_reply_to_id
            .map(|parent| format!("gitea:{parent}")),
    }
}

/// The review threads Gitea's flat comment list stands for: every
/// root comment (no `in_reply_to_id`) heads a thread, and every
/// reply joins the thread of its ancestor root. Roots stand in API
/// order; replies in theirs. Gitea carries no resolved stand, so
/// every thread stands unresolved.
fn threads_from_review_comments(comments: &[ApiReviewComment]) -> Vec<ReviewThread> {
    let by_id: std::collections::HashMap<u64, &ApiReviewComment> = comments
        .iter()
        .map(|comment| (comment.id, comment))
        .collect();
    let mut threads: Vec<ReviewThread> = Vec::new();
    let mut thread_of: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    for comment in comments {
        if comment.in_reply_to_id.is_some() {
            continue;
        }
        thread_of.insert(comment.id, threads.len());
        threads.push(ReviewThread {
            node_id: format!("gitea:{}", comment.id),
            resolved: false,
            comments: Vec::new(),
        });
    }
    for comment in comments {
        // Walk the reply chain to its root; an orphan reply whose
        // parent the fetch never carried stands its own thread.
        let mut root = comment.id;
        let mut seen = std::collections::HashSet::new();
        while let Some(parent) = by_id.get(&root).and_then(|c| c.in_reply_to_id) {
            if !seen.insert(parent) {
                break;
            }
            root = parent;
        }
        let index = *thread_of.entry(root).or_insert_with(|| {
            threads.push(ReviewThread {
                node_id: format!("gitea:{root}"),
                resolved: false,
                comments: Vec::new(),
            });
            threads.len() - 1
        });
        threads[index]
            .comments
            .push(thread_comment_from_api(comment));
    }
    threads
}

/// An Actions job as a check run: the job's own ID anchors its
/// logs, the run's ID anchors its re-run (`check_suite_id`).
fn job_to_check(job: ApiWorkflowJob, run: &ApiWorkflowRun) -> CheckRun {
    let (status, conclusion) = normalize_job_status(&job.status, &job.conclusion);
    let mut name = job.name.trim().to_owned();
    if !run.display_title.trim().is_empty() {
        name = format!("{} / {name}", run.display_title.trim());
        if !run.event.trim().is_empty() {
            name = format!("{name} ({})", run.event.trim());
        }
    }
    CheckRun {
        id: job.id,
        name,
        status,
        conclusion: conclusion.clone(),
        html_url: job.html_url.filter(|url| !url.trim().is_empty()),
        app_slug: Some("gitea-actions".to_owned()),
        check_suite_id: Some(job.run_id),
        started_at: (!job.started_at.trim().is_empty()).then_some(job.started_at),
        completed_at: (!job.completed_at.trim().is_empty() && conclusion.is_some())
            .then_some(job.completed_at),
    }
}

/// The Actions job's status and conclusion folded into the common
/// vocabulary the UI folds: the server already spells the states
/// GitHub-shaped, so this only guards the open ends — a completed
/// job without a conclusion stands no conclusion, an unspelled
/// state stands as itself.
fn normalize_job_status(status: &str, conclusion: &str) -> (String, Option<String>) {
    let status = status.trim().to_ascii_lowercase();
    match status.as_str() {
        "completed" => (
            "completed".to_owned(),
            (!conclusion.trim().is_empty()).then(|| conclusion.trim().to_owned()),
        ),
        "queued" | "pending" | "requested" | "waiting" | "in_progress" | "running" => {
            (status, None)
        }
        other => (other.to_owned(), None),
    }
}

/// One Actions step as a log step — the server spells its states
/// the same GitHub-shaped way, so the fields ride as sent.
fn step_to_log_step(step: ApiWorkflowStep) -> crate::provider::WorkflowJobStep {
    crate::provider::WorkflowJobStep {
        name: step.name.trim().to_owned(),
        status: step.status.trim().to_ascii_lowercase(),
        conclusion: (!step.conclusion.trim().is_empty()).then(|| step.conclusion.trim().to_owned()),
        started_at: (!step.started_at.trim().is_empty()).then_some(step.started_at),
        completed_at: (!step.completed_at.trim().is_empty()).then_some(step.completed_at),
    }
}

/// The latest report per context, in first-seen context order:
/// `/statuses` lists every report a CI posted for the commit, and
/// only the newest one per context describes the commit's check.
/// Newest by `updated_at`, then `created_at` — both RFC 3339
/// stamps, so their string order is their time order; an equal
/// stamp keeps the later report in the list.
fn latest_statuses(statuses: Vec<ApiStatus>) -> Vec<ApiStatus> {
    let mut latest: Vec<ApiStatus> = Vec::new();
    for status in statuses {
        match latest
            .iter()
            .position(|kept| kept.context.trim() == status.context.trim())
        {
            Some(index) => {
                if (status.updated_at.as_str(), status.created_at.as_str())
                    >= (
                        latest[index].updated_at.as_str(),
                        latest[index].created_at.as_str(),
                    )
                {
                    latest[index] = status;
                }
            }
            None => latest.push(status),
        }
    }
    latest
}

fn status_to_check(status: ApiStatus, web_base: &str) -> CheckRun {
    let (check_status, conclusion) = match status.state.trim().to_ascii_lowercase().as_str() {
        "pending" | "waiting" | "queued" | "running" => ("in_progress".to_owned(), None),
        "success" => ("completed".to_owned(), Some("success".to_owned())),
        "failure" => ("completed".to_owned(), Some("failure".to_owned())),
        "error" => ("completed".to_owned(), Some("error".to_owned())),
        "cancelled" | "canceled" => ("completed".to_owned(), Some("cancelled".to_owned())),
        // An unspelled state stands as itself, pending its own
        // conclusion — the UI folds raw strings.
        other => (other.to_owned(), None),
    };
    CheckRun {
        id: status.id,
        name: status.context.trim().to_owned(),
        status: check_status,
        conclusion: conclusion.clone(),
        html_url: status
            .target_url
            .filter(|url| !url.trim().is_empty())
            .map(|url| absolute_target_url(&url, web_base)),
        app_slug: None,
        check_suite_id: None,
        started_at: (!status.created_at.trim().is_empty()).then_some(status.created_at),
        completed_at: (!status.updated_at.trim().is_empty() && conclusion.is_some())
            .then_some(status.updated_at),
    }
}

/// `target_url` as an absolute URL: Gitea's Actions post a path
/// (`/owner/repo/actions/runs/1`) as often as a full URL, and a
/// scheme-less value opens nowhere. A URL already carrying a
/// scheme stands as sent.
fn absolute_target_url(target_url: &str, web_base: &str) -> String {
    let url = target_url.trim();
    if url.contains("://") || url.starts_with("//") {
        return url.to_owned();
    }
    format!(
        "{}/{}",
        web_base.trim_end_matches('/'),
        url.trim_start_matches('/')
    )
}

/// One inline comment as the review APIs carry it: the anchor
/// rides both spellings — `line` and the side's own `new_line` /
/// `old_line` — so an older server that reads one and a newer one
/// that reads the other both land the comment.
fn review_comment_payload(comment: &ReviewComment) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "path": comment.path,
        "body": comment.body,
        "line": comment.line,
    });
    match comment.side {
        ReviewCommentSide::Modified => {
            payload["new_line"] = serde_json::json!(comment.line);
            if comment.start_line != comment.line {
                payload["start_line"] = serde_json::json!(comment.start_line);
            }
        }
        ReviewCommentSide::Original => {
            payload["old_line"] = serde_json::json!(comment.line);
        }
    }
    payload
}

fn status_error(
    status: reqwest::StatusCode,
    method: &str,
    path: &str,
    body: &str,
) -> DiffslicerError {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return DiffslicerError::Provider(
            "the Gitea API rejected the stored sign-in (401) — sign in again from Settings → Gitea"
                .to_owned(),
        );
    }
    let complaint = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if complaint.is_empty() {
        DiffslicerError::Provider(format!(
            "the Gitea API answered {status} for {method} {path}"
        ))
    } else {
        DiffslicerError::Provider(format!(
            "the Gitea API answered {status} for {method} {path}: {complaint}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_becomes_a_pull_request() {
        let pull: ApiPull = serde_json::from_value(serde_json::json!({
            "number": 12,
            "title": "Add a thing",
            "body": "description",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-02T00:00:00Z",
            "user": { "login": "octo", "avatar_url": "https://example.test/a.png" },
            "head": { "ref": "feature", "sha": "abc123", "repo": { "full_name": "octo/repo" } },
            "base": { "ref": "main", "sha": "def456" }
        }))
        .expect("the pull parses");
        let pr = to_pull_request(pull);
        assert_eq!(pr.number, 12);
        assert_eq!(pr.title, "Add a thing");
        assert_eq!(pr.author, "octo");
        assert_eq!(pr.head_ref, "feature");
        assert_eq!(pr.base_ref, "main");
        assert_eq!(pr.head_sha.as_deref(), Some("abc123"));
        assert!(!pr.fork);
        assert_eq!(pr.head_repo.as_deref(), Some("octo/repo"));
    }

    #[test]
    fn a_fork_pull_names_its_head_repository() {
        let pull: ApiPull = serde_json::from_value(serde_json::json!({
            "number": 3,
            "title": "Fork work",
            "head": { "ref": "feature", "sha": "abc123", "repo": { "full_name": "fork/repo" } },
            "base": { "ref": "main", "sha": "def456", "repo": { "full_name": "octo/repo" } }
        }))
        .expect("the pull parses");
        let pr = to_pull_request(pull);
        assert!(pr.fork, "a head in another repository is a fork");
        assert_eq!(pr.head_repo.as_deref(), Some("fork/repo"));
    }

    #[test]
    fn a_missing_user_and_nulls_degrade() {
        let pull: ApiPull = serde_json::from_value(serde_json::json!({
            "number": 1,
            "title": null,
            "user": null,
            "head": { "ref": "feature", "sha": null, "repo": null },
            "base": null
        }))
        .expect("the pull parses without rejecting");
        let pr = to_pull_request(pull);
        assert_eq!(pr.title, "");
        assert_eq!(pr.author, "");
        assert_eq!(pr.head_sha, None);
        assert_eq!(pr.head_repo, None);
    }

    #[test]
    fn review_states_map_and_unknowns_comment() {
        assert_eq!(
            review_state_from_api(Some("approved")),
            ReviewState::Approved
        );
        assert_eq!(
            review_state_from_api(Some("changes_requested")),
            ReviewState::ChangesRequested
        );
        assert_eq!(review_state_from_api(Some("pending")), ReviewState::Pending);
        assert_eq!(
            review_state_from_api(Some("future-state")),
            ReviewState::Commented
        );
        assert_eq!(review_state_from_api(None), ReviewState::Commented);
    }

    #[test]
    fn an_old_line_comment_is_the_original_side() {
        let comment: ApiReviewComment = serde_json::from_value(serde_json::json!({
            "id": 9, "body": "see base", "path": "f.rs", "old_line": 4
        }))
        .expect("parses");
        let converted = review_comment_from_api(comment);
        assert_eq!(converted.side, ReviewCommentSide::Original);
        assert_eq!(converted.line, Some(4));
    }

    #[test]
    fn review_ranges_use_the_current_side_and_ignore_stale_positions() {
        let comments: Vec<ApiReviewComment> = serde_json::from_str(
            r#"[
                {"id": 1, "line": 8, "start_line": 3, "side": "LEFT", "start_side": "LEFT"},
                {"id": 2, "line": null, "original_line": 5, "position": 5},
                {"id": 3, "position": 0, "original_position": 6},
                {"id": 4, "path": "f.rs"}
            ]"#,
        )
        .expect("review comments");
        let comments: Vec<_> = comments.into_iter().map(review_comment_from_api).collect();
        assert_eq!(comments[0].side, ReviewCommentSide::Original);
        assert_eq!(comments[0].start_line, Some(3));
        assert_eq!(comments[0].line, Some(8));
        assert_eq!(comments[1].line, None);
        assert!(!comments[1].file_level);
        assert_eq!(comments[2].line, Some(6));
        assert_eq!(comments[2].side, ReviewCommentSide::Original);
        assert!(comments[3].file_level);
    }

    #[test]
    fn replies_group_under_their_root() {
        let comments: Vec<ApiReviewComment> = serde_json::from_value(serde_json::json!([
            { "id": 1, "body": "root", "path": "f.rs", "new_line": 10 },
            { "id": 2, "body": "reply", "path": "f.rs", "new_line": 10, "in_reply_to_id": 1 },
            { "id": 3, "body": "other root", "path": "g.rs", "new_line": 2 }
        ]))
        .expect("comments parse");
        let threads = threads_from_review_comments(&comments);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].node_id, "gitea:1");
        assert_eq!(threads[0].comments.len(), 2);
        assert_eq!(threads[0].comments[1].reply_to.as_deref(), Some("gitea:1"));
        assert!(!threads[0].resolved);
    }

    #[test]
    fn statuses_normalize_into_the_common_check_states() {
        let pending: ApiStatus = serde_json::from_value(serde_json::json!({
            "id": 1, "context": "ci/tests", "state": "pending",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
        }))
        .expect("parses");
        let check = status_to_check(pending, "https://git.example.com");
        assert_eq!(check.status, "in_progress");
        assert_eq!(check.conclusion, None);
        assert_eq!(check.completed_at, None);

        let failed: ApiStatus = serde_json::from_value(serde_json::json!({
            "id": 2, "context": "ci/tests", "state": "failure",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T01:00:00Z",
            "target_url": "https://example.test/run/2"
        }))
        .expect("parses");
        let check = status_to_check(failed, "https://git.example.com");
        assert_eq!(check.status, "completed");
        assert_eq!(check.conclusion.as_deref(), Some("failure"));
        assert_eq!(
            check.html_url.as_deref(),
            Some("https://example.test/run/2")
        );
    }

    #[test]
    fn repeated_reports_keep_only_the_latest_per_context() {
        // The `/statuses` answer lists every report: an Actions
        // re-run posts the same context again. Only the newest
        // report per context stands — an older success must not
        // resurrect beside its newer failure.
        let statuses: Vec<ApiStatus> = serde_json::from_value(serde_json::json!([
            { "id": 1, "context": "Format / ruff-format", "state": "pending",
              "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:01:00Z" },
            { "id": 2, "context": "Format / ruff-format", "state": "success",
              "created_at": "2026-01-01T00:02:00Z", "updated_at": "2026-01-01T00:03:00Z" },
            { "id": 3, "context": "Format / ruff-format", "state": "failure",
              "created_at": "2026-01-01T00:04:00Z", "updated_at": "2026-01-01T00:05:00Z" },
            { "id": 4, "context": "Test / pytest", "state": "success",
              "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:01:00Z" }
        ]))
        .expect("statuses parse");
        let latest = latest_statuses(statuses);
        assert_eq!(latest.len(), 2);
        assert_eq!(latest[0].id, 3);
        assert_eq!(latest[0].state, "failure");
        assert_eq!(latest[1].id, 4);
    }

    #[test]
    fn an_actions_job_becomes_a_check_with_its_run_anchor() {
        let run: ApiWorkflowRun = serde_json::from_value(serde_json::json!({
            "id": 7, "display_title": "Format", "event": "pull_request"
        }))
        .expect("run parses");
        let job: ApiWorkflowJob = serde_json::from_value(serde_json::json!({
            "id": 42, "name": "ruff-format", "status": "completed", "conclusion": "success",
            "html_url": "https://git.example.com/o/r/actions/runs/7/jobs/42",
            "run_id": 7,
            "started_at": "2026-01-01T00:00:00Z", "completed_at": "2026-01-01T00:02:00Z"
        }))
        .expect("job parses");
        let check = job_to_check(job, &run);
        assert_eq!(check.id, 42);
        assert_eq!(check.name, "Format / ruff-format (pull_request)");
        assert_eq!(check.status, "completed");
        assert_eq!(check.conclusion.as_deref(), Some("success"));
        assert_eq!(check.app_slug.as_deref(), Some("gitea-actions"));
        // The run ID anchors the re-run; the job ID anchors the logs.
        assert_eq!(check.check_suite_id, Some(7));
        assert_eq!(check.completed_at.as_deref(), Some("2026-01-01T00:02:00Z"));
    }

    #[test]
    fn an_in_progress_actions_job_carries_no_conclusion() {
        let run: ApiWorkflowRun = serde_json::from_value(serde_json::json!({
            "id": 7, "display_title": "", "event": ""
        }))
        .expect("run parses");
        let job: ApiWorkflowJob = serde_json::from_value(serde_json::json!({
            "id": 43, "name": "pytest", "status": "in_progress",
            "run_id": 7, "started_at": "2026-01-01T00:00:00Z"
        }))
        .expect("job parses");
        let check = job_to_check(job, &run);
        assert_eq!(check.name, "pytest");
        assert_eq!(check.status, "in_progress");
        assert_eq!(check.conclusion, None);
        assert_eq!(check.completed_at, None);
        // Queued spellings fold to the queued display state.
        assert_eq!(
            normalize_job_status("queued", ""),
            ("queued".to_owned(), None)
        );
        assert_eq!(
            normalize_job_status("requested", ""),
            ("requested".to_owned(), None)
        );
    }

    #[test]
    fn a_relative_target_url_resolves_against_the_instance() {
        // Gitea's Actions report the run as a path; a scheme-less
        // URL opens nowhere, so it resolves against the web root.
        let status: ApiStatus = serde_json::from_value(serde_json::json!({
            "id": 1, "context": "ci/tests", "state": "success",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:01:00Z",
            "target_url": "/owner/repo/actions/runs/9"
        }))
        .expect("parses");
        let check = status_to_check(status, "https://git.example.com:8443");
        assert_eq!(
            check.html_url.as_deref(),
            Some("https://git.example.com:8443/owner/repo/actions/runs/9")
        );
    }

    #[test]
    fn a_range_comment_carries_its_start_line() {
        let payload = review_comment_payload(&ReviewComment {
            path: "f.rs".to_owned(),
            side: ReviewCommentSide::Modified,
            line: 12,
            start_line: 10,
            body: "range".to_owned(),
        });
        assert_eq!(payload["new_line"], 12);
        assert_eq!(payload["start_line"], 10);
        let single = review_comment_payload(&ReviewComment {
            path: "f.rs".to_owned(),
            side: ReviewCommentSide::Original,
            line: 3,
            start_line: 3,
            body: "one".to_owned(),
        });
        assert_eq!(single["old_line"], 3);
        assert!(single.get("new_line").is_none());
    }

    #[test]
    fn a_401_names_the_sign_in() {
        let err = status_error(reqwest::StatusCode::UNAUTHORIZED, "GET", "user", "");
        assert!(err.to_string().contains("sign in again"), "{err}");
    }
}
