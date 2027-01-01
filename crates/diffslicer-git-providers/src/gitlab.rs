//! The GitLab adapter: the [`GitProvider`] trait over the GitLab REST
//! API v4, on `gitlab.com` for now.
//!
//! The client rides the workspace's reqwest transport directly —
//! GitLab's API is plain JSON over an `Authorization: Bearer`
//! token, and the
//! conditional-request answer cache the GitHub client stands is a
//! GitHub-only optimization the poll does not need here. The base URL
//! is a field, not a constant: `gitlab.com` is the default, and a
//! self-hosted instance joins by naming its own base — the client
//! already speaks to whatever `base_url` it was built with.
//!
//! Normalization into the common model happens here, at the
//! boundary: CI job statuses become the check states the UI folds
//! (`running` → `in_progress`, a terminal job → `completed` over its
//! conclusion), discussions become review threads and — grouped by
//! author, with their approvals — reviews, and merge requests become
//! pull requests. What GitLab
//! cannot express degrades honestly — see the [`GitProvider`] docs.

use reqwest::Method;
use secrecy::{ExposeSecret as _, SecretString};

use crate::provider::{
    CheckRun, GitProvider, MergeMethod, PendingWorkflowRun, ProviderKind, ProviderUser,
    PullRequest, PullRequestComment, PullRequestDiscussion, PullRequestReview, RepoRef,
    ReviewComment, ReviewCommentSide, ReviewDecision, ReviewEvent, ReviewState, ReviewThread,
    ReviewThreadComment, ThreadComment, WorkflowJobLog, provider_error,
};
use diffslicer_core::{DiffslicerError, DiffslicerResult};

/// The default API base: `gitlab.com`'s REST API v4.
pub const GITLAB_COM_API_BASE: &str = "https://gitlab.com/api/v4";

/// One page of a paginated GitLab list.
const PAGE_SIZE: u32 = 100;

/// The GitLab API client: one token, one base URL, every call
/// authenticated with `Authorization: Bearer`: the device
/// flow's OAuth token (and any personal access token) rides it.
pub struct GitlabClient {
    http: reqwest::Client,
    /// The API root, without a trailing slash — e.g.
    /// `https://gitlab.com/api/v4` or a self-hosted instance's.
    base_url: String,
    token: SecretString,
}

impl GitlabClient {
    /// The client for `token` against `gitlab.com`.
    pub fn try_new(token: SecretString) -> DiffslicerResult<Self> {
        Self::with_base_url(token, GITLAB_COM_API_BASE)
    }

    /// The client for `token` against `base_url` — the seam a
    /// self-hosted instance uses: any GitLab REST API root, trailing
    /// slash trimmed.
    pub fn with_base_url(token: SecretString, base_url: &str) -> DiffslicerResult<Self> {
        let http = reqwest::Client::builder()
            .user_agent(format!("diffslicer/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| {
                DiffslicerError::Provider(format!("cannot build the GitLab client: {err}"))
            })?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            token,
        })
    }

    /// The project path segment for `repo` — the full namespace path,
    /// URL-encoded as GitLab's namespaced-paths form asks.
    fn project(repo: &RepoRef) -> DiffslicerResult<String> {
        if repo.kind != ProviderKind::Gitlab {
            return Err(provider_error(
                repo.kind,
                "a GitLab client cannot serve a non-GitLab repository",
            ));
        }
        Ok(urlencoding::encode(&repo.path).into_owned())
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
            DiffslicerError::Provider(format!("the GitLab API's answer is not JSON: {err}"))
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
            format!("Bearer {}", self.token.expose_secret()),
        );
        if let Some(body) = body {
            builder = builder.json(body);
        }
        let response = builder.send().await.map_err(|err| {
            DiffslicerError::Provider(format!("cannot reach the GitLab API: {err}"))
        })?;
        let status = response.status();
        let text = response.text().await.map_err(|err| {
            DiffslicerError::Provider(format!("the GitLab API's answer could not be read: {err}"))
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
            format!("Bearer {}", self.token.expose_secret()),
        );
        if let Some(body) = body {
            builder = builder.json(body);
        }
        let response = builder.send().await.map_err(|err| {
            DiffslicerError::Provider(format!("cannot reach the GitLab API: {err}"))
        })?;
        let status = response.status();
        if status.is_success() || (tolerate_404 && status == reqwest::StatusCode::NOT_FOUND) {
            return Ok(());
        }
        let text = response.text().await.unwrap_or_default();
        Err(status_error(status, method.as_str(), path, &text))
    }

    /// Every page of the list at `path` (no query string of its own),
    /// in the API's order.
    async fn get_all<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> DiffslicerResult<Vec<T>> {
        let mut all = Vec::new();
        let mut page = 1u32;
        loop {
            let page_items: Vec<T> = self
                .request(
                    Method::GET,
                    &format!("{path}?per_page={PAGE_SIZE}&page={page}"),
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

    /// The merge request's diff references — the SHAs a diff note's
    /// position anchors at: the latest diff version's base, head,
    /// and start. (`diff_refs` is a field on the merge request, not
    /// a subresource — there is no `.../diff_refs` route to call.)
    async fn diff_refs(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<ApiDiffRefs> {
        let versions: Vec<ApiDiffVersion> = self
            .request(
                Method::GET,
                &format!(
                    "projects/{}/merge_requests/{number}/versions",
                    Self::project(repo)?
                ),
                None,
            )
            .await?;
        versions
            .into_iter()
            .next()
            .map(|version| ApiDiffRefs {
                base_sha: version.base_commit_sha,
                head_sha: version.head_commit_sha,
                start_sha: version.start_commit_sha,
            })
            .ok_or_else(|| {
                DiffslicerError::Provider(format!(
                    "merge request #{number} reports no diff version"
                ))
            })
    }

    /// Create one diff discussion for `comment`, anchored at the
    /// diff references `refs` carries. Answers with the new note's
    /// ID — the key every later operation on it rides.
    async fn create_diff_discussion(
        &self,
        repo: &RepoRef,
        number: u64,
        refs: &ApiDiffRefs,
        comment: &ReviewComment,
    ) -> DiffslicerResult<u64> {
        let mut position = serde_json::json!({
            "base_sha": refs.base_sha,
            "start_sha": refs.start_sha,
            "head_sha": refs.head_sha,
            "position_type": "text",
            "new_path": comment.path,
            "old_path": comment.path,
        });
        // The anchor: the range's last line, as a single-line note
        // carries it. A range rides `line_range` beside it — without
        // it GitLab reads the note as one line however wide the
        // comment spanned.
        match comment.side {
            ReviewCommentSide::Modified => {
                position["new_line"] = serde_json::json!(comment.line);
            }
            ReviewCommentSide::Original => {
                position["old_line"] = serde_json::json!(comment.line);
            }
        }
        if comment.start_line != comment.line {
            position["line_range"] = serde_json::json!({
                "start": range_endpoint(comment.side, comment.start_line),
                "end": range_endpoint(comment.side, comment.line),
            });
        }
        let discussion: ApiDiscussion = self
            .request(
                Method::POST,
                &format!(
                    "projects/{}/merge_requests/{number}/discussions",
                    Self::project(repo)?
                ),
                Some(&serde_json::json!({ "body": comment.body, "position": position })),
            )
            .await?;
        discussion.notes.first().map(|note| note.id).ok_or_else(|| {
            DiffslicerError::Provider(
                "the GitLab API's answer carries no discussion note".to_owned(),
            )
        })
    }

    /// The discussion carrying the note `note_id` — the discussion
    /// and note endpoints key on the discussion first, so a note
    /// operation on a review comment finds its discussion here.
    async fn discussion_of_note(
        &self,
        repo: &RepoRef,
        number: u64,
        note_id: u64,
    ) -> DiffslicerResult<String> {
        let discussions: Vec<ApiDiscussion> = self
            .get_all(&format!(
                "projects/{}/merge_requests/{number}/discussions",
                Self::project(repo)?
            ))
            .await?;
        discussions
            .into_iter()
            .find(|discussion| discussion.notes.iter().any(|note| note.id == note_id))
            .map(|discussion| discussion.id)
            .ok_or_else(|| {
                DiffslicerError::Provider(format!(
                    "no discussion of merge request #{number} carries comment {note_id}"
                ))
            })
    }

    /// The latest pipeline of `head_sha`, its ID — `None` when the
    /// commit carries no pipeline yet.
    async fn pipeline_for_sha(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Option<u64>> {
        let pipelines: Vec<ApiPipeline> = self
            .request(
                Method::GET,
                &format!(
                    "projects/{}/pipelines?sha={}&per_page=1",
                    Self::project(repo)?,
                    urlencoding::encode(head_sha)
                ),
                None,
            )
            .await?;
        Ok(pipelines.first().map(|pipeline| pipeline.id))
    }

    /// The jobs of `pipeline_id`, in the API's order.
    async fn pipeline_jobs(
        &self,
        repo: &RepoRef,
        pipeline_id: u64,
    ) -> DiffslicerResult<Vec<ApiJob>> {
        self.get_all(&format!(
            "projects/{}/pipelines/{pipeline_id}/jobs",
            Self::project(repo)?
        ))
        .await
    }
}

/// One end of a `line_range`: the side's line number under its own
/// key and the side's type. The `line_code` GitLab resolves the
/// endpoint against is optional on the wire — it derives it from
/// the line numbers — so the endpoint carries only what the side
/// names.
fn range_endpoint(side: ReviewCommentSide, line: u32) -> serde_json::Value {
    match side {
        ReviewCommentSide::Modified => serde_json::json!({
            "type": "new",
            "new_line": line,
        }),
        ReviewCommentSide::Original => serde_json::json!({
            "type": "old",
            "old_line": line,
        }),
    }
}

impl GitProvider for GitlabClient {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gitlab
    }

    async fn list_open_pull_requests(&self, repo: &RepoRef) -> DiffslicerResult<Vec<PullRequest>> {
        let project = Self::project(repo)?;
        let page: Vec<ApiMergeRequest> = self
            .request(
                Method::GET,
                &format!(
                    "projects/{project}/merge_requests?state=opened&order_by=created_at&sort=desc&per_page={PAGE_SIZE}"
                ),
                None,
            )
            .await?;
        let mut pulls = Vec::with_capacity(page.len());
        for mr in page {
            // A fork's head lives in another project: its path names
            // the row's provenance. A lookup that fails stands the
            // request without one — still reviewable, unnamed.
            let head_repo =
                if mr.source_project_id != mr.target_project_id && mr.source_project_id != 0 {
                    self.request::<ApiProject>(
                        Method::GET,
                        &format!("projects/{}", mr.source_project_id),
                        None,
                    )
                    .await
                    .ok()
                    .and_then(|source| {
                        source
                            .path_with_namespace
                            .filter(|path| !path.trim().is_empty())
                    })
                } else {
                    None
                };
            pulls.push(to_pull_request(mr, head_repo));
        }
        Ok(pulls)
    }

    async fn fetch_review_decisions(
        &self,
        _repo: &RepoRef,
    ) -> DiffslicerResult<Vec<(u64, ReviewDecision)>> {
        // GitLab computes no verdict: approvals are per-merge-request
        // reads, and polling the whole open list for them would spend
        // the API budget the poll exists to save. The picker stands
        // badge-less; the review screen's own verdict comes from
        // its reviews fetch.
        std::future::ready(Ok(Vec::new())).await
    }

    async fn pull_request_head_sha(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<String> {
        let mr: ApiMergeRequest = self
            .request(
                Method::GET,
                &format!("projects/{}/merge_requests/{number}", Self::project(repo)?),
                None,
            )
            .await?;
        mr.sha
            .filter(|sha| !sha.trim().is_empty())
            .map(|sha| sha.trim().to_owned())
            .ok_or_else(|| {
                DiffslicerError::Provider(format!("merge request #{number} reports no head commit"))
            })
    }

    async fn fetch_pull_request_discussion(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<PullRequestDiscussion> {
        let mr: ApiMergeRequest = self
            .request(
                Method::GET,
                &format!("projects/{}/merge_requests/{number}", Self::project(repo)?),
                None,
            )
            .await?;
        let notes: Vec<ApiNote> = self
            .get_all(&format!(
                "projects/{}/merge_requests/{number}/notes",
                Self::project(repo)?
            ))
            .await?;
        // The conversation is the request's own notes: system notes
        // and diff-anchored notes ride elsewhere (the threads).
        let mut comments: Vec<PullRequestComment> = notes
            .into_iter()
            .filter(|note| !note.system && note.position.is_none())
            .map(|note| PullRequestComment {
                id: note.id,
                author: note.author.as_ref().map_or_default(author_login),
                avatar_url: note
                    .author
                    .as_ref()
                    .and_then(|author| author.avatar_url.clone())
                    .filter(|url| !url.trim().is_empty()),
                body: note.body,
                created_at: note.created_at.trim().to_owned(),
            })
            .collect();
        comments.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        Ok(PullRequestDiscussion {
            body: mr.description,
            author: mr.author.as_ref().map_or_default(author_login),
            author_avatar: mr
                .author
                .as_ref()
                .and_then(|author| author.avatar_url.clone())
                .filter(|url| !url.trim().is_empty()),
            created_at: mr.created_at.trim().to_owned(),
            head_repo: if mr.source_project_id != mr.target_project_id && mr.source_project_id != 0
            {
                self.request::<ApiProject>(
                    Method::GET,
                    &format!("projects/{}", mr.source_project_id),
                    None,
                )
                .await
                .ok()
                .and_then(|source| {
                    source
                        .path_with_namespace
                        .filter(|path| !path.trim().is_empty())
                })
            } else {
                None
            },
            head_ref: mr.source_branch,
            base_ref: mr.target_branch,
            fork: mr.source_project_id != mr.target_project_id && mr.source_project_id != 0,
            comments,
        })
    }

    async fn fetch_pull_request_reviews(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<Vec<PullRequestReview>> {
        // GitLab has no review submission: a reviewer's feedback
        // stands as diff discussions, and their verdict as an
        // approval. One synthesized review per author — their
        // discussion notes as its comments, `Approved` when they
        // approved, `Commented` otherwise — so the sidebar lists
        // the reviewers who actually spoke, not only the ones who
        // approved. Approvals alone (no notes) still stand, as
        // before. The id keys on the author's user id, stable
        // across polls, so a landing never re-toasts as new.
        let approvals: ApiApprovals = self
            .request(
                Method::GET,
                &format!(
                    "projects/{}/merge_requests/{number}/approvals",
                    Self::project(repo)?
                ),
                None,
            )
            .await?;
        let discussions: Vec<ApiDiscussion> = self
            .get_all(&format!(
                "projects/{}/merge_requests/{number}/discussions",
                Self::project(repo)?
            ))
            .await?;
        Ok(reviews_from_approvals_and_discussions(
            approvals,
            &discussions,
        ))
    }

    async fn fetch_review_threads(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> DiffslicerResult<Vec<ReviewThread>> {
        let discussions: Vec<ApiDiscussion> = self
            .get_all(&format!(
                "projects/{}/merge_requests/{number}/discussions",
                Self::project(repo)?
            ))
            .await?;
        Ok(discussions
            .iter()
            .filter_map(discussion_to_thread)
            .collect())
    }

    async fn fetch_check_runs(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Vec<CheckRun>> {
        let Some(pipeline_id) = self.pipeline_for_sha(repo, head_sha).await? else {
            return Ok(Vec::new());
        };
        Ok(self
            .pipeline_jobs(repo, pipeline_id)
            .await?
            .into_iter()
            .map(job_to_check)
            .collect())
    }

    async fn fetch_pending_approvals(
        &self,
        repo: &RepoRef,
        head_sha: &str,
    ) -> DiffslicerResult<Vec<PendingWorkflowRun>> {
        // GitLab's approval gate is the manual job: it stands
        // unstarted until a human plays it.
        let Some(pipeline_id) = self.pipeline_for_sha(repo, head_sha).await? else {
            return Ok(Vec::new());
        };
        Ok(self
            .pipeline_jobs(repo, pipeline_id)
            .await?
            .into_iter()
            .filter(|job| job.status.eq_ignore_ascii_case("manual"))
            .map(|job| PendingWorkflowRun {
                id: job.id,
                name: job.name.trim().to_owned(),
                html_url: job.web_url.filter(|url| !url.trim().is_empty()),
            })
            .collect())
    }

    async fn fetch_check_logs(
        &self,
        repo: &RepoRef,
        check: &CheckRun,
    ) -> DiffslicerResult<WorkflowJobLog> {
        let job: ApiJob = self
            .request(
                Method::GET,
                &format!("projects/{}/jobs/{}", Self::project(repo)?, check.id),
                None,
            )
            .await?;
        let (status, conclusion) = normalize_job_status(&job.status);
        // The trace serves only once the job settles; mid-run it
        // stands the complaint in the log's place.
        let (text, error) = if is_terminal_job_status(&job.status) {
            match self
                .request_text(
                    Method::GET,
                    &format!("projects/{}/jobs/{}/trace", Self::project(repo)?, job.id),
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
            name: job.name.trim().to_owned(),
            status,
            conclusion,
            started_at: job.started_at.filter(|stamp| !stamp.trim().is_empty()),
            completed_at: job.finished_at.filter(|stamp| !stamp.trim().is_empty()),
            text,
            error,
            // GitLab jobs expose no step structure over the API.
            steps: Vec::new(),
        })
    }

    async fn approve_workflow_run(&self, repo: &RepoRef, run_id: u64) -> DiffslicerResult<()> {
        self.request_unit(
            Method::POST,
            &format!("projects/{}/jobs/{run_id}/play", Self::project(repo)?),
            None,
            false,
        )
        .await
    }

    async fn rerun_checks(
        &self,
        repo: &RepoRef,
        checks: &[CheckRun],
        _failed_only: bool,
    ) -> DiffslicerResult<()> {
        // GitLab retries jobs, not pipelines: each given check is a
        // job to retry. The caller passes failed or cancelled
        // checks only, so the flag's distinction does not arise.
        let mut seen = Vec::new();
        for check in checks {
            if seen.contains(&check.id) {
                continue;
            }
            seen.push(check.id);
            self.request_unit(
                Method::POST,
                &format!("projects/{}/jobs/{}/retry", Self::project(repo)?, check.id),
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
        _commit_id: &str,
        event: ReviewEvent,
        body: Option<&str>,
        comments: &[ReviewComment],
    ) -> DiffslicerResult<()> {
        // GitLab has no atomic review: the inline comments land as
        // diff discussions, the body as a conversation note, and an
        // approval last. The diff references anchor the positions —
        // the caller's commit is the head, but the API wants the
        // base and start SHAs too.
        let refs = self.diff_refs(repo, number).await?;
        for comment in comments {
            self.create_diff_discussion(repo, number, &refs, comment)
                .await?;
        }
        if let Some(body) = body.filter(|body| !body.trim().is_empty()) {
            self.post_pull_request_comment(repo, number, body).await?;
        }
        if event == ReviewEvent::Approve {
            self.request_unit(
                Method::POST,
                &format!(
                    "projects/{}/merge_requests/{number}/approve",
                    Self::project(repo)?
                ),
                None,
                false,
            )
            .await?;
        }
        // RequestChanges has no GitLab counterpart: the posted
        // discussions stand as the request, unresolved ones blocking
        // the merge. Nothing fakes an approval.
        Ok(())
    }

    async fn create_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        _commit_id: &str,
        comment: &ReviewComment,
    ) -> DiffslicerResult<u64> {
        let refs = self.diff_refs(repo, number).await?;
        self.create_diff_discussion(repo, number, &refs, comment)
            .await
    }

    async fn reply_to_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<u64> {
        let discussion_id = self.discussion_of_note(repo, number, comment_id).await?;
        let note: ApiNote = self
            .request(
                Method::POST,
                &format!(
                    "projects/{}/merge_requests/{number}/discussions/{discussion_id}/notes",
                    Self::project(repo)?
                ),
                Some(&serde_json::json!({ "body": body })),
            )
            .await?;
        Ok(note.id)
    }

    async fn delete_review_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
    ) -> DiffslicerResult<()> {
        let discussion_id = self.discussion_of_note(repo, number, comment_id).await?;
        self.request_unit(
            Method::DELETE,
            &format!(
                "projects/{}/merge_requests/{number}/discussions/{discussion_id}/notes/{comment_id}",
                Self::project(repo)?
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
        let discussion_id = self.discussion_of_note(repo, number, comment_id).await?;
        self.request_unit(
            Method::PUT,
            &format!(
                "projects/{}/merge_requests/{number}/discussions/{discussion_id}/notes/{comment_id}",
                Self::project(repo)?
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
            &format!(
                "projects/{}/merge_requests/{number}/notes",
                Self::project(repo)?
            ),
            Some(&serde_json::json!({ "body": body })),
            false,
        )
        .await
    }

    async fn delete_conversation_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
    ) -> DiffslicerResult<()> {
        // Conversation notes ride the notes endpoint directly — no
        // discussion lookup.
        self.request_unit(
            Method::DELETE,
            &format!(
                "projects/{}/merge_requests/{number}/notes/{comment_id}",
                Self::project(repo)?
            ),
            None,
            true,
        )
        .await
    }

    async fn update_conversation_comment(
        &self,
        repo: &RepoRef,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> DiffslicerResult<()> {
        self.request_unit(
            Method::PUT,
            &format!(
                "projects/{}/merge_requests/{number}/notes/{comment_id}",
                Self::project(repo)?
            ),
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
        // GitLab exposes no provider-computed default over the API:
        // the merge endpoint's own default rides.
        std::future::ready(Ok(None)).await
    }

    async fn merge_pull_request(
        &self,
        repo: &RepoRef,
        number: u64,
        method: Option<MergeMethod>,
    ) -> DiffslicerResult<()> {
        let mut payload = serde_json::json!({ "state_event": "merged" });
        match method {
            Some(MergeMethod::Squash) => {
                payload["squash"] = serde_json::json!(true);
            }
            Some(MergeMethod::Rebase) => {
                payload["merge_method"] = serde_json::json!("rebase_merge");
            }
            _ => {}
        }
        self.request_unit(
            Method::PUT,
            &format!("projects/{}/merge_requests/{number}", Self::project(repo)?),
            Some(&payload),
            false,
        )
        .await
    }

    async fn close_pull_request(&self, repo: &RepoRef, number: u64) -> DiffslicerResult<()> {
        self.request_unit(
            Method::PUT,
            &format!("projects/{}/merge_requests/{number}", Self::project(repo)?),
            Some(&serde_json::json!({ "state_event": "closed" })),
            false,
        )
        .await
    }

    async fn set_review_thread_resolved(
        &self,
        repo: &RepoRef,
        number: u64,
        thread_id: &str,
        resolved: bool,
    ) -> DiffslicerResult<()> {
        self.request_unit(
            Method::PUT,
            &format!(
                "projects/{}/merge_requests/{number}/discussions/{}",
                Self::project(repo)?,
                urlencoding::encode(thread_id)
            ),
            Some(&serde_json::json!({ "resolved": resolved })),
            false,
        )
        .await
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
// The OAuth device flow
// ----------------------------------------------------------------------

/// Where a device + user code pair is requested: the device flow's
/// first step.
const DEVICE_CODE_URL: &str = "https://gitlab.com/oauth/authorize_device";
/// Where the device flow polls for the access token, and where a
/// refresh token renews it.
const TOKEN_URL: &str = "https://gitlab.com/oauth/token";
/// The grant type the device flow's polls carry.
const DEVICE_FLOW_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// diffslicer's registered GitLab OAuth application — the client ID the
/// device flow requests codes with. Public by nature: a client ID
/// identifies the app, it does not authenticate it.
pub const DEFAULT_CLIENT_ID: &str =
    "4379e362ec06f96e51a335ec664ce621097b3172627992a251beda296234a8b9";
/// The scope the sign-in asks for: `api` is what reads private
/// projects' merge requests — the whole point of signing in.
pub const DEVICE_FLOW_SCOPE: &str = "api";

/// The device and user codes GitLab issued for one sign-in, with
/// the timings the poll obeys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    /// The device-side code: carried by every poll.
    pub device_code: String,
    /// The user-side code: what the reviewer types at the
    /// verification URI.
    pub user_code: String,
    /// Where the reviewer enters the user code.
    pub verification_uri: String,
    /// The verification URI pre-filled with the user code, when
    /// GitLab sends one — the browser opens this, the bare URI
    /// stands behind it.
    pub verification_uri_complete: Option<String>,
    /// The minimum pause between polls: GitLab rate-limits faster
    /// ones with `slow_down`.
    pub interval: std::time::Duration,
    /// How long the codes stay valid.
    pub expires_in: std::time::Duration,
}

/// The access token a completed device flow — or a refresh — issued.
#[derive(Debug, Clone)]
pub struct DeviceToken {
    /// The API credential itself.
    pub access_token: SecretString,
    /// The companion refresh token — `None` when the application
    /// issues none, which never rotates one.
    pub refresh_token: Option<SecretString>,
    /// How long the access token lives, in seconds — `None` for a
    /// non-expiring token.
    pub expires_in: Option<u64>,
}

/// Request a device + user code pair from GitLab: the device
/// flow's first step. `scope` is the space-separated list diffslicer
/// asks for ([`DEVICE_FLOW_SCOPE`]).
pub async fn request_device_code(client_id: &str, scope: &str) -> DiffslicerResult<DeviceCode> {
    let http = device_http_client()?;
    let response = http
        .post(DEVICE_CODE_URL)
        .header("Accept", "application/json")
        .form(&[("client_id", client_id), ("scope", scope)])
        .send()
        .await
        .map_err(|err| {
            DiffslicerError::Provider(format!("cannot reach GitLab's device flow: {err}"))
        })?;
    let status = response.status();
    let body = response.text().await.map_err(|err| {
        DiffslicerError::Provider(format!(
            "the GitLab device flow's answer could not be read: {err}"
        ))
    })?;
    if !status.is_success() {
        return Err(device_flow_error(status, &body));
    }
    parse_device_codes(&body)
}

/// The device flow's refusal as a provider error: `invalid_client`
/// names the application, not the request — GitLab answers it when
/// the client ID is unknown *or* when the application does not
/// allow the device grant (the two are indistinguishable from the
/// wire), so the message points at both rather than dumping the
/// JSON.
fn device_flow_error(status: reqwest::StatusCode, body: &str) -> DiffslicerError {
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let invalid_client = parsed
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|error| error == "invalid_client");
    if invalid_client {
        return DiffslicerError::Provider(
            "the GitLab device flow rejected the application (invalid_client) — the \
             application does not allow the device flow, or the client ID is wrong: \
             open the OAuth application, enable the device flow, and check the `api` scope"
                .to_owned(),
        );
    }
    DiffslicerError::Provider(format!(
        "the GitLab device flow returned {status}: {}",
        excerpt(body)
    ))
}

/// The device-code answer as a [`DeviceCode`]. GitLab's documented
/// answer carries both codes and the two timings; a missing timing
/// stands at the documented default rather than spinning (or
/// instantly expiring) the poll.
fn parse_device_codes(body: &str) -> DiffslicerResult<DeviceCode> {
    #[derive(serde::Deserialize)]
    struct DeviceCodeResponse {
        device_code: String,
        user_code: String,
        verification_uri: String,
        #[serde(default)]
        verification_uri_complete: Option<String>,
        #[serde(default = "default_expires_in")]
        expires_in: u64,
        #[serde(default = "default_interval")]
        interval: u64,
    }

    const fn default_expires_in() -> u64 {
        300
    }
    const fn default_interval() -> u64 {
        5
    }

    let codes: DeviceCodeResponse = serde_json::from_str(body).map_err(|err| {
        DiffslicerError::Provider(format!(
            "the GitLab device flow's answer is not a device code: {err}"
        ))
    })?;
    Ok(DeviceCode {
        device_code: codes.device_code,
        user_code: codes.user_code,
        verification_uri: codes.verification_uri,
        verification_uri_complete: codes
            .verification_uri_complete
            .filter(|uri| !uri.trim().is_empty()),
        // A zero interval would spin the poll; one second is the polite
        // floor either way.
        interval: std::time::Duration::from_secs(codes.interval.max(1)),
        expires_in: std::time::Duration::from_secs(codes.expires_in.max(1)),
    })
}

/// Poll GitLab for the access token that completes the device flow:
/// every `interval` seconds until the reviewer authorizes (the
/// token comes back), denies, or the codes expire — whichever lands
/// first.
///
/// A `slow_down` answer stretches the interval as GitLab commands;
/// the deadline is the codes' own expiry, kept locally so a poll
/// never outlives them.
pub async fn await_device_authorization(
    client_id: &str,
    device_code: &str,
    mut interval: std::time::Duration,
    deadline: std::time::Instant,
) -> DiffslicerResult<DeviceToken> {
    let http = device_http_client()?;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(DiffslicerError::Provider(
                "the device code expired — start the sign-in again".to_owned(),
            ));
        }
        let response = http
            .post(TOKEN_URL)
            .header("Accept", "application/json")
            .form(&[
                ("client_id", client_id),
                ("device_code", device_code),
                ("grant_type", DEVICE_FLOW_GRANT),
            ])
            .send()
            .await
            .map_err(|err| {
                DiffslicerError::Provider(format!("cannot reach GitLab's token endpoint: {err}"))
            })?;
        let body = response.text().await.map_err(|err| {
            DiffslicerError::Provider(format!(
                "the GitLab token endpoint's answer could not be read: {err}"
            ))
        })?;
        match classify_token_answer(&body) {
            TokenAnswer::Authorized(token) => return Ok(token),
            // The reviewer has not entered the code yet: keep polling
            // at the standing pace.
            TokenAnswer::Pending => tokio::time::sleep(interval).await,
            // Too fast: GitLab's answer carries the new minimum pace
            // when it does; five seconds more behind it.
            TokenAnswer::SlowDown(new_interval) => {
                interval =
                    new_interval.unwrap_or_else(|| interval + std::time::Duration::from_secs(5));
                tokio::time::sleep(interval).await;
            }
            TokenAnswer::Failed(message) => {
                return Err(DiffslicerError::Provider(format!(
                    "the GitLab sign-in failed: {message}"
                )));
            }
        }
    }
}

/// Renew an expiring access token with its refresh token: the
/// device flow's tokens rotate when the application issues a
/// companion, and a renewed pair replaces the stored one.
///
/// The client ID alone suffices — a device-flow token needs no
/// client secret to refresh.
pub async fn refresh_access_token(
    client_id: &str,
    refresh_token: &str,
) -> DiffslicerResult<DeviceToken> {
    let http = device_http_client()?;
    let response = http
        .post(TOKEN_URL)
        .header("Accept", "application/json")
        .form(&[
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|err| {
            DiffslicerError::Provider(format!("cannot reach GitLab's token endpoint: {err}"))
        })?;
    let body = response.text().await.map_err(|err| {
        DiffslicerError::Provider(format!(
            "the GitLab token endpoint's answer could not be read: {err}"
        ))
    })?;
    match classify_token_answer(&body) {
        TokenAnswer::Authorized(token) => Ok(token),
        TokenAnswer::Failed(message) => Err(DiffslicerError::Provider(format!(
            "the GitLab sign-in could not be refreshed: {message}"
        ))),
        // A refresh is a one-shot exchange: pending or slow-down are
        // not states it answers with.
        _ => Err(DiffslicerError::Provider(format!(
            "the GitLab token endpoint refused the refresh: {}",
            excerpt(&body)
        ))),
    }
}

/// The HTTP stack every device-flow call rides: the workspace's —
/// rustls over the system certificate store — with diffslicer's user
/// agent.
fn device_http_client() -> DiffslicerResult<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("diffslicer/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| DiffslicerError::Provider(format!("cannot build the GitLab client: {err}")))
}

/// One token-endpoint answer during a device-flow poll, sorted into
/// what the loop does next.
#[derive(Debug)]
enum TokenAnswer {
    /// The reviewer authorized: the token is here.
    Authorized(DeviceToken),
    /// The poll ran early: the reviewer has not entered the code yet.
    Pending,
    /// Too fast: GitLab's answer carries the new minimum pace, when
    /// it does.
    SlowDown(Option<std::time::Duration>),
    /// The flow ended without a token — the reason, for the toast.
    Failed(String),
}

/// One API answer as a [`TokenAnswer`]. GitLab answers both the
/// success and the error cases with JSON (the HTTP status varies
/// between them), so the body decides: an `access_token`
/// authorizes, an `error` names the waiting state or the failure.
fn classify_token_answer(body: &str) -> TokenAnswer {
    #[derive(serde::Deserialize)]
    struct TokenResponse {
        #[serde(default)]
        access_token: Option<String>,
        #[serde(default)]
        refresh_token: Option<String>,
        #[serde(default)]
        expires_in: Option<u64>,
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        interval: Option<u64>,
    }

    let answer: TokenResponse = match serde_json::from_str(body) {
        Ok(answer) => answer,
        Err(err) => {
            return TokenAnswer::Failed(format!(
                "the answer could not be read: {err} — {}",
                excerpt(body)
            ));
        }
    };
    if let Some(token) = answer.access_token.filter(|token| !token.trim().is_empty()) {
        return TokenAnswer::Authorized(DeviceToken {
            access_token: SecretString::from(token),
            refresh_token: answer
                .refresh_token
                .filter(|token| !token.trim().is_empty())
                .map(SecretString::from),
            expires_in: answer.expires_in,
        });
    }
    match answer.error.as_deref() {
        Some("authorization_pending") => TokenAnswer::Pending,
        Some("slow_down") => TokenAnswer::SlowDown(
            answer
                .interval
                .map(|secs| std::time::Duration::from_secs(secs.max(1))),
        ),
        Some("access_denied") => TokenAnswer::Failed(
            "the authorization was denied — the code cannot be reused; start the sign-in again"
                .to_owned(),
        ),
        Some("expired_token") => {
            TokenAnswer::Failed("the device code expired — start the sign-in again".to_owned())
        }
        Some(other) => TokenAnswer::Failed(format!("GitLab answered `{other}`")),
        None => TokenAnswer::Failed("the answer carried neither a token nor an error".to_owned()),
    }
}

// ----------------------------------------------------------------------
// The API's shapes
// ----------------------------------------------------------------------

/// A string GitLab may send as `null` — a merge request without a
/// description — reading as `null` rather than `""`.
fn null_as_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(<Option<String> as serde::Deserialize>::deserialize(deserializer)?.unwrap_or_default())
}

/// A GitLab user, as the API nests it under authors and approvers.
#[derive(serde::Deserialize)]
struct ApiUser {
    #[serde(default)]
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    username: String,
    #[serde(default)]
    avatar_url: Option<String>,
}

/// The author's login, trimmed; empty when the API names none.
fn author_login(user: &ApiUser) -> String {
    user.username.trim().to_owned()
}

/// One merge request entry, exactly as the API sends it: every field
/// the review needs, with the ones GitLab may leave out as options.
#[derive(serde::Deserialize)]
struct ApiMergeRequest {
    iid: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    title: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    description: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    created_at: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    updated_at: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    source_branch: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    target_branch: String,
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    author: Option<ApiUser>,
    #[serde(default)]
    source_project_id: u64,
    #[serde(default)]
    target_project_id: u64,
}

/// A project, as the fork resolution reads it: its namespace path.
#[derive(serde::Deserialize)]
struct ApiProject {
    #[serde(default)]
    path_with_namespace: Option<String>,
}

/// The diff references of a merge request, as the latest diff
/// version's SHAs stand them.
#[allow(clippy::struct_field_names)]
struct ApiDiffRefs {
    base_sha: String,
    head_sha: String,
    start_sha: String,
}

/// One diff version of a merge request, as the versions list
/// carries it: the latest version's SHAs anchor a diff note.
#[derive(serde::Deserialize)]
#[allow(clippy::struct_field_names)]
struct ApiDiffVersion {
    #[serde(default, deserialize_with = "null_as_empty")]
    base_commit_sha: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    head_commit_sha: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    start_commit_sha: String,
}

/// One note of a discussion, as the API carries it: diff notes over
/// their position, conversation notes without one.
#[derive(serde::Deserialize)]
struct ApiNote {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    body: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    created_at: String,
    #[serde(default)]
    author: Option<ApiUser>,
    #[serde(default)]
    system: bool,
    #[serde(default)]
    resolved: Option<bool>,
    #[serde(default)]
    position: Option<ApiPosition>,
}

/// A diff note's anchor: the file, the side's line.
#[derive(serde::Deserialize)]
struct ApiPosition {
    #[serde(default)]
    new_path: Option<String>,
    #[serde(default)]
    old_path: Option<String>,
    #[serde(default)]
    new_line: Option<u32>,
    #[serde(default)]
    old_line: Option<u32>,
    position_type: Option<String>,
    line_range: Option<ApiLineRange>,
}

#[derive(serde::Deserialize)]
struct ApiLineRange {
    start: Option<ApiRangeEndpoint>,
    end: Option<ApiRangeEndpoint>,
}

#[derive(serde::Deserialize)]
struct ApiRangeEndpoint {
    #[serde(rename = "type")]
    kind: Option<String>,
    new_line: Option<u32>,
    old_line: Option<u32>,
}

impl ApiPosition {
    /// An unchanged line can carry both numbers. The range's end
    /// identifies which side the reviewer selected.
    fn anchor(&self) -> (ReviewCommentSide, Option<u32>) {
        let end = self
            .line_range
            .as_ref()
            .and_then(|range| range.end.as_ref());
        let new = end.and_then(|end| end.new_line).or(self.new_line);
        let old = end.and_then(|end| end.old_line).or(self.old_line);
        if old.is_some()
            && (new.is_none() || end.and_then(|end| end.kind.as_deref()) == Some("old"))
        {
            (ReviewCommentSide::Original, old)
        } else {
            (ReviewCommentSide::Modified, new)
        }
    }

    fn start_line(&self, side: ReviewCommentSide) -> Option<u32> {
        let start = self.line_range.as_ref()?.start.as_ref()?;
        match side {
            ReviewCommentSide::Modified => start.new_line,
            ReviewCommentSide::Original => start.old_line,
        }
    }
}

/// One discussion: the thread's ID and its notes, root first.
#[derive(serde::Deserialize)]
struct ApiDiscussion {
    id: String,
    #[serde(default)]
    notes: Vec<ApiNote>,
}

/// One approver of a merge request.
#[derive(serde::Deserialize)]
struct ApiApprover {
    #[serde(default)]
    user: Option<ApiUser>,
    // Older API shapes flatten the identity onto the entry itself.
    #[serde(default, deserialize_with = "null_as_empty")]
    username: String,
    #[serde(default)]
    avatar_url: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    approved_at: String,
}

impl ApiApprover {
    /// The approver's `(login, avatar_url, id)` — the nested user
    /// when it stands, the flattened fields behind it. The id is a
    /// stable numeric key for the synthesized review; a username
    /// hash stands in when the API gives no id.
    fn identity(&self) -> (String, Option<String>, u64) {
        if let Some(user) = &self.user {
            let id = if user.id != 0 {
                user.id
            } else {
                hash_username(&user.username)
            };
            return (
                author_login(user),
                user.avatar_url.clone().filter(|url| !url.trim().is_empty()),
                id,
            );
        }
        (
            self.username.trim().to_owned(),
            self.avatar_url.clone().filter(|url| !url.trim().is_empty()),
            hash_username(&self.username),
        )
    }
}

/// A stable numeric key for a username the API gave no id to.
fn hash_username(username: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in username.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// The approvals answer of a merge request.
#[derive(serde::Deserialize)]
struct ApiApprovals {
    #[serde(default)]
    approved_by: Vec<ApiApprover>,
}

/// One pipeline, as the sha lookup reads it.
#[derive(serde::Deserialize)]
struct ApiPipeline {
    id: u64,
}

/// One CI job, as the jobs lists carry it.
#[derive(serde::Deserialize)]
struct ApiJob {
    id: u64,
    #[serde(default, deserialize_with = "null_as_empty")]
    name: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    status: String,
    #[serde(default)]
    web_url: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    finished_at: Option<String>,
}

// ----------------------------------------------------------------------
// The normalization: GitLab's spellings into the common model
// ----------------------------------------------------------------------

/// One merge request as a [`PullRequest`]: the `iid` is the number,
/// the source branch is the head, and a head in another project is a
/// fork whose repository `head_repo` names.
fn to_pull_request(mr: ApiMergeRequest, head_repo: Option<String>) -> PullRequest {
    let fork = mr.source_project_id != mr.target_project_id && mr.source_project_id != 0;
    PullRequest {
        number: mr.iid,
        title: mr.title,
        author: mr.author.as_ref().map_or_default(author_login),
        head_repo,
        head_ref: mr.source_branch,
        base_ref: mr.target_branch,
        fork,
        head_sha: mr.sha.filter(|sha| !sha.trim().is_empty()),
        updated_at: mr.updated_at,
        review_decision: None,
    }
}

/// The synthesized reviews over an approvals answer and the
/// discussions: one per author — their diff notes as the review's
/// comments, `Approved` when they approved, `Commented` otherwise.
/// The id keys on the author's user id (a username hash when the
/// API gives none), stable across polls; `submitted_at` is the
/// earliest of their first note and their approval. Discussions
/// with no positioned note belong to the overview, not to a review.
fn reviews_from_approvals_and_discussions(
    approvals: ApiApprovals,
    discussions: &[ApiDiscussion],
) -> Vec<PullRequestReview> {
    let mut reviews: Vec<PullRequestReview> = Vec::new();
    for discussion in discussions {
        let notes: Vec<&ApiNote> = discussion
            .notes
            .iter()
            .filter(|note| !note.system)
            .collect();
        let Some(anchor) = notes.iter().find_map(|note| note.position.as_ref()) else {
            continue;
        };
        for note in notes {
            let Some(author) = &note.author else {
                continue;
            };
            let login = author_login(author);
            if login.is_empty() {
                continue;
            }
            let id = if author.id != 0 {
                author.id
            } else {
                hash_username(&login)
            };
            let comment = review_comment_from_note(note, anchor);
            let review = review_for(
                &mut reviews,
                &login,
                author.avatar_url.clone(),
                id,
                ReviewState::Commented,
            );
            if review
                .submitted_at
                .as_deref()
                .is_none_or(|stamp| comment.created_at.as_str() < stamp)
            {
                review.submitted_at = Some(comment.created_at.clone());
            }
            review.comments.push(comment);
        }
    }
    for approver in approvals.approved_by {
        let (login, avatar_url, id) = approver.identity();
        if login.is_empty() {
            continue;
        }
        let review = review_for(&mut reviews, &login, avatar_url, id, ReviewState::Approved);
        review.state = ReviewState::Approved;
        let approved_at = approver.approved_at.trim();
        if !approved_at.is_empty()
            && review
                .submitted_at
                .as_deref()
                .is_none_or(|stamp| approved_at < stamp)
        {
            review.submitted_at = Some(approved_at.to_owned());
        }
    }
    for review in &mut reviews {
        review.comments.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    reviews.sort_by(|a, b| {
        a.submitted_at
            .as_deref()
            .unwrap_or_default()
            .cmp(b.submitted_at.as_deref().unwrap_or_default())
            .then_with(|| a.id.cmp(&b.id))
    });
    reviews
}

/// The review carrying `login`, standing it up as `state` when no
/// one yet carries it — a later approval upgrades the same review
/// rather than filing a second one for the author.
fn review_for<'a>(
    reviews: &'a mut Vec<PullRequestReview>,
    login: &str,
    avatar_url: Option<String>,
    id: u64,
    state: ReviewState,
) -> &'a mut PullRequestReview {
    if reviews.iter().any(|review| review.author == login) {
        return reviews
            .iter_mut()
            .find(|review| review.author == login)
            .expect("the membership check just stood");
    }
    reviews.push(PullRequestReview {
        id,
        author: login.to_owned(),
        avatar_url: avatar_url.filter(|url| !url.trim().is_empty()),
        state,
        body: String::new(),
        submitted_at: None,
        comments: Vec::new(),
    });
    reviews.last_mut().expect("the review just stood")
}

/// One diff note as a review's comment, anchored at its own
/// position or the discussion's first — the thread conversion's
/// footing, without the thread's reply nesting.
fn review_comment_from_note(note: &ApiNote, anchor: &ApiPosition) -> ReviewThreadComment {
    let position = note.position.as_ref().unwrap_or(anchor);
    let (side, line) = position.anchor();
    ReviewThreadComment {
        id: note.id,
        author: note.author.as_ref().map_or_default(author_login),
        avatar_url: note
            .author
            .as_ref()
            .and_then(|author| author.avatar_url.clone())
            .filter(|url| !url.trim().is_empty()),
        body: note.body.clone(),
        created_at: note.created_at.trim().to_owned(),
        path: position
            .new_path
            .clone()
            .or_else(|| position.old_path.clone())
            .unwrap_or_default(),
        line,
        start_line: position.start_line(side),
        file_level: line.is_none() && position.position_type.as_deref() != Some("text"),
        side,
    }
}

/// A discussion as a [`ReviewThread`] — `None` for a discussion
/// with no diff note: conversation threads belong to the overview,
/// not to the diff. The first note is the root; every later note
/// replies to it. A note without its own position rides the
/// discussion's first position.
fn discussion_to_thread(discussion: &ApiDiscussion) -> Option<ReviewThread> {
    let notes: Vec<&ApiNote> = discussion
        .notes
        .iter()
        .filter(|note| !note.system)
        .collect();
    let anchor = notes.iter().find_map(|note| note.position.as_ref())?;
    let resolved = notes
        .first()
        .and_then(|note| note.resolved)
        .unwrap_or(false);
    let root_id = notes.first().map(|note| note.id.to_string());
    let comments: Vec<ThreadComment> = notes
        .into_iter()
        .enumerate()
        .map(|(index, note)| {
            let position = note.position.as_ref().unwrap_or(anchor);
            let (side, line) = position.anchor();
            ThreadComment {
                database_id: note.id,
                node_id: note.id.to_string(),
                author: note.author.as_ref().map_or_default(author_login),
                avatar_url: note
                    .author
                    .as_ref()
                    .and_then(|author| author.avatar_url.clone())
                    .filter(|url| !url.trim().is_empty()),
                body: note.body.clone(),
                created_at: note.created_at.trim().to_owned(),
                path: position
                    .new_path
                    .clone()
                    .or_else(|| position.old_path.clone())
                    .unwrap_or_default(),
                line,
                side,
                reply_to: if index == 0 { None } else { root_id.clone() },
            }
        })
        .collect();
    Some(ReviewThread {
        node_id: discussion.id.trim().to_owned(),
        resolved,
        comments,
    })
}

/// A CI job as a [`CheckRun`], normalized by
/// [`normalize_job_status`]: GitLab's `gitlab-ci` app slug marks the
/// row as CI (the log sheet's route), never a check suite.
fn job_to_check(job: ApiJob) -> CheckRun {
    let (status, conclusion) = normalize_job_status(&job.status);
    CheckRun {
        id: job.id,
        name: job.name.trim().to_owned(),
        status,
        conclusion,
        html_url: job.web_url.filter(|url| !url.trim().is_empty()),
        app_slug: Some("gitlab-ci".to_owned()),
        check_suite_id: None,
        started_at: job.started_at.filter(|stamp| !stamp.trim().is_empty()),
        completed_at: job.finished_at.filter(|stamp| !stamp.trim().is_empty()),
    }
}

/// A GitLab job status as the common `(status, conclusion)` pair:
/// running jobs are `in_progress`, waiting ones `pending`, and a
/// settled job is `completed` over its conclusion. Anything
/// unspellable stands raw, so the UI folds it to `Unknown`.
fn normalize_job_status(status: &str) -> (String, Option<String>) {
    let status = status.trim();
    match status.to_ascii_lowercase().as_str() {
        "running" | "preparing" | "canceling" | "waiting_for_callback" | "waiting_for_resource" => {
            ("in_progress".to_owned(), None)
        }
        "pending" | "created" | "scheduled" | "blocked" | "manual" => ("pending".to_owned(), None),
        "success" => ("completed".to_owned(), Some("success".to_owned())),
        "failed" => ("completed".to_owned(), Some("failure".to_owned())),
        "canceled" => ("completed".to_owned(), Some("cancelled".to_owned())),
        "skipped" => ("completed".to_owned(), Some("skipped".to_owned())),
        _ => (status.to_owned(), None),
    }
}

/// Whether a job status is settled — its trace serves.
fn is_terminal_job_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "success" | "failed" | "canceled" | "skipped"
    )
}

/// The API's status failure as a provider error: a rejected token
/// says so in as many words — the stored sign-in is dead, and only
/// a fresh one brings it back — and any other status names itself
/// and the body's first line.
fn status_error(
    status: reqwest::StatusCode,
    method: &str,
    path: &str,
    message: &str,
) -> DiffslicerError {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return DiffslicerError::Provider(
            "the GitLab API rejected the stored sign-in (401) — sign in again from Settings → GitLab"
                .to_owned(),
        );
    }
    DiffslicerError::Provider(format!(
        "the GitLab API returned {status} for {method} {path}: {}",
        excerpt(message)
    ))
}

/// The first non-blank line of `body`, for an error message that
/// names the complaint without dumping the whole payload.
fn excerpt(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| body.trim().to_owned(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderKind;

    #[test]
    fn a_diff_version_carries_the_shas_a_discussion_needs() {
        // The versions endpoint's first entry is the latest diff:
        // its commit SHAs stand in for the diff_refs field.
        let versions: Vec<ApiDiffVersion> = serde_json::from_str(
            r#"[{"head_commit_sha":"head1","base_commit_sha":"base1",
                "start_commit_sha":"start1","merge_request_id":7},
               {"head_commit_sha":"old","base_commit_sha":"old",
                "start_commit_sha":"old"}]"#,
        )
        .expect("the versions payload parses");
        let latest = versions.into_iter().next().expect("a version stands");
        assert_eq!(latest.head_commit_sha, "head1");
        assert_eq!(latest.base_commit_sha, "base1");
        assert_eq!(latest.start_commit_sha, "start1");
    }

    fn job(status: &str) -> ApiJob {
        ApiJob {
            id: 42,
            name: "build".to_owned(),
            status: status.to_owned(),
            web_url: Some("https://gitlab.com/g/r/-/jobs/42".to_owned()),
            started_at: Some("2026-12-24T10:00:00Z".to_owned()),
            finished_at: None,
        }
    }

    #[test]
    fn job_statuses_normalize_into_the_common_check_states() {
        assert_eq!(
            normalize_job_status("running"),
            ("in_progress".to_owned(), None)
        );
        assert_eq!(
            normalize_job_status("pending"),
            ("pending".to_owned(), None)
        );
        assert_eq!(normalize_job_status("manual"), ("pending".to_owned(), None));
        assert_eq!(
            normalize_job_status("success"),
            ("completed".to_owned(), Some("success".to_owned()))
        );
        assert_eq!(
            normalize_job_status("failed"),
            ("completed".to_owned(), Some("failure".to_owned()))
        );
        assert_eq!(
            normalize_job_status("canceled"),
            ("completed".to_owned(), Some("cancelled".to_owned()))
        );
        // An unspellable status stands raw.
        assert_eq!(
            normalize_job_status("mystery"),
            ("mystery".to_owned(), None)
        );
        assert!(is_terminal_job_status("failed"));
        assert!(!is_terminal_job_status("running"));
    }

    #[test]
    fn a_job_becomes_a_gitlab_ci_check() {
        let check = job_to_check(job("failed"));
        assert_eq!(check.id, 42);
        assert_eq!(check.status, "completed");
        assert_eq!(check.conclusion.as_deref(), Some("failure"));
        assert_eq!(check.app_slug.as_deref(), Some("gitlab-ci"));
        assert_eq!(check.check_suite_id, None);
    }

    fn note(id: u64, body: &str, position: Option<ApiPosition>) -> ApiNote {
        ApiNote {
            id,
            body: body.to_owned(),
            created_at: "2026-12-24T10:00:00Z".to_owned(),
            author: Some(ApiUser {
                id: 7,
                username: "alice".to_owned(),
                avatar_url: None,
            }),
            system: false,
            resolved: Some(false),
            position,
        }
    }

    fn position(new_line: Option<u32>, old_line: Option<u32>) -> ApiPosition {
        ApiPosition {
            new_path: Some("src/main.rs".to_owned()),
            old_path: Some("src/main.rs".to_owned()),
            new_line,
            old_line,
            position_type: None,
            line_range: None,
        }
    }

    #[test]
    fn review_ranges_use_the_selected_side_of_both_endpoints() {
        let positions: Vec<ApiPosition> = serde_json::from_str(
            r#"[
                {"new_line": 9, "old_line": 8, "line_range": {
                    "start": {"old_line": 3, "new_line": 4, "type": "old"},
                    "end": {"old_line": 8, "new_line": 9, "type": "old"}
                }},
                {"new_line": 16, "line_range": {"start": {"new_line": 11}}},
                {"position_type": "file", "new_path": "f.rs"},
                {"position_type": "text", "new_path": "f.rs"}
            ]"#,
        )
        .expect("review positions");
        let note = note(1, "check", None);
        let comments: Vec<_> = positions
            .iter()
            .map(|pos| review_comment_from_note(&note, pos))
            .collect();
        assert_eq!(comments[0].side, ReviewCommentSide::Original);
        assert_eq!(comments[0].start_line, Some(3));
        assert_eq!(comments[0].line, Some(8));
        assert_eq!(comments[1].side, ReviewCommentSide::Modified);
        assert_eq!(comments[1].start_line, Some(11));
        assert_eq!(comments[1].line, Some(16));
        assert!(comments[2].file_level);
        assert!(!comments[3].file_level);
    }

    #[test]
    fn a_diff_discussion_becomes_a_thread() {
        let discussion = ApiDiscussion {
            id: "abc123".to_owned(),
            notes: vec![
                note(1, "root", Some(position(Some(10), None))),
                note(2, "reply", None),
            ],
        };
        let thread = discussion_to_thread(&discussion).expect("a thread");
        assert_eq!(thread.node_id, "abc123");
        assert!(!thread.resolved);
        assert_eq!(thread.comments.len(), 2);
        assert_eq!(thread.comments[0].side, ReviewCommentSide::Modified);
        assert_eq!(thread.comments[0].line, Some(10));
        assert_eq!(thread.comments[0].reply_to, None);
        // The reply rides the root's position and answers the root.
        assert_eq!(thread.comments[1].line, Some(10));
        assert_eq!(thread.comments[1].reply_to.as_deref(), Some("1"));
    }

    #[test]
    fn fetch_review_threads_brings_replies_back() {
        // A local server answering the discussions list with a diff
        // discussion carrying a reply, through the real client.
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let payload = r#"[{"id":"d1","individual_note":false,"notes":[
          {"id":10,"type":"DiffNote","body":"root","created_at":"2026-12-24T10:00:00Z",
           "author":{"id":1,"username":"alice","avatar_url":null},"system":false,
           "position":{"base_sha":"b","start_sha":"s","head_sha":"h","old_path":"src/a.rs",
                       "new_path":"src/a.rs","position_type":"text","old_line":5,"new_line":6}},
          {"id":11,"type":"DiscussionNote","body":"a reply","created_at":"2026-12-24T11:00:00Z",
           "author":{"id":2,"username":"bob","avatar_url":null},"system":false}]}]"#;
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = payload;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let client = GitlabClient::with_base_url(
            secrecy::SecretString::from("test"),
            &format!("http://{addr}/api/v4"),
        )
        .expect("client");
        let repo = RepoRef {
            kind: ProviderKind::Gitlab,
            instance_id: "gitlab".to_owned(),
            host: "gitlab.com".to_owned(),
            path: "group/repo".to_owned(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let threads = runtime
            .block_on(client.fetch_review_threads(&repo, 7))
            .expect("threads fetch");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].comments.len(), 2, "the reply rides the thread");
        assert_eq!(threads[0].comments[1].body, "a reply");
    }

    #[test]
    fn reply_to_review_comment_posts_into_the_note_discussion() {
        use crate::provider::GitProvider as _;
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                seen2
                    .lock()
                    .unwrap()
                    .push(req.lines().next().unwrap_or("").to_owned());
                let (status, body) = if req.starts_with("GET") {
                    (
                        "200 OK",
                        r#"[{"id":"d1","individual_note":false,"notes":[
                      {"id":10,"type":"DiffNote","body":"root","created_at":"2026-12-24T10:00:00Z",
                       "author":{"id":1,"username":"alice","avatar_url":null},"system":false,
                       "position":{"base_sha":"b","start_sha":"s","head_sha":"h","old_path":"a.rs",
                                   "new_path":"a.rs","position_type":"text","new_line":6}}]}]"#,
                    )
                } else {
                    (
                        "201 Created",
                        r#"{"id":11,"type":"DiscussionNote","body":"a reply","created_at":"2026-12-24T11:00:00Z",
                      "author":{"id":2,"username":"bob","avatar_url":null},"system":false,
                      "position":null,"resolved":null,"in_reply_to_id":10,"resolvable":true}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let client = GitlabClient::with_base_url(
            secrecy::SecretString::from("test"),
            &format!("http://{addr}/api/v4"),
        )
        .expect("client");
        let repo = RepoRef {
            kind: ProviderKind::Gitlab,
            instance_id: "gitlab".to_owned(),
            host: "gitlab.com".to_owned(),
            path: "group/repo".to_owned(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let id = runtime
            .block_on(client.reply_to_review_comment(&repo, 7, 10, "a reply"))
            .expect("reply");
        assert_eq!(id, 11);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "GET /api/v4/projects/group%2Frepo/merge_requests/7/discussions?per_page=100&page=1 HTTP/1.1".to_owned(),
                "POST /api/v4/projects/group%2Frepo/merge_requests/7/discussions/d1/notes HTTP/1.1".to_owned(),
            ]
        );
    }

    #[test]
    fn range_endpoints_carry_their_own_side() {
        // A modified range's endpoints ride `new_line` as `new`; an
        // original range's ride `old_line` as `old` — GitLab reads
        // the range off these, not off the anchor alone.
        assert_eq!(
            range_endpoint(ReviewCommentSide::Modified, 4),
            serde_json::json!({ "type": "new", "new_line": 4 })
        );
        assert_eq!(
            range_endpoint(ReviewCommentSide::Original, 9),
            serde_json::json!({ "type": "old", "old_line": 9 })
        );
    }

    #[test]
    fn a_range_comment_sends_a_line_range() {
        use crate::provider::GitProvider as _;
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&buf).to_string();
                *seen2.lock().unwrap() = req.clone();
                let (status, body) = if req.starts_with("GET") {
                    (
                        "200 OK",
                        r#"[{"base_commit_sha":"b","head_commit_sha":"h","start_commit_sha":"s"}]"#,
                    )
                } else {
                    (
                        "201 Created",
                        r#"{"id":"d1","individual_note":false,"notes":[{"id":42,"type":"DiffNote","body":"x","created_at":"2026-12-24T10:00:00Z","author":{"id":1,"username":"alice","avatar_url":null},"system":false}]}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let client = GitlabClient::with_base_url(
            secrecy::SecretString::from("test"),
            &format!("http://{addr}/api/v4"),
        )
        .expect("client");
        let repo = RepoRef {
            kind: ProviderKind::Gitlab,
            instance_id: "gitlab".to_owned(),
            host: "gitlab.com".to_owned(),
            path: "group/repo".to_owned(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let comment = ReviewComment {
            path: "src/a.rs".to_owned(),
            side: ReviewCommentSide::Modified,
            line: 9,
            start_line: 6,
            body: "this range".to_owned(),
        };
        let id = runtime
            .block_on(client.create_review_comment(&repo, 7, "h", &comment))
            .expect("create");
        assert_eq!(id, 42);
        let req = seen.lock().unwrap().clone();
        eprintln!("REQUEST: {req}");
        assert!(
            req.contains("\"line_range\""),
            "the range rides the position: {req}"
        );
        assert!(req.contains("\"new_line\":9"), "end line: {req}");
        assert!(req.contains("\"new_line\":6"), "start line: {req}");
        assert!(req.contains("\"type\":\"new\""), "modified type: {req}");
    }

    #[test]
    fn an_old_line_position_is_the_original_side() {
        let discussion = ApiDiscussion {
            id: "d1".to_owned(),
            notes: vec![note(5, "removed", Some(position(None, Some(3))))],
        };
        let thread = discussion_to_thread(&discussion).expect("a thread");
        assert_eq!(thread.comments[0].side, ReviewCommentSide::Original);
        assert_eq!(thread.comments[0].line, Some(3));
    }

    #[test]
    fn a_conversation_discussion_is_not_a_thread() {
        let discussion = ApiDiscussion {
            id: "d2".to_owned(),
            notes: vec![note(6, "hello", None)],
        };
        assert!(discussion_to_thread(&discussion).is_none());
    }

    #[test]
    fn a_merge_request_becomes_a_pull_request() {
        let mr = ApiMergeRequest {
            iid: 9,
            title: "Fix".to_owned(),
            description: String::new(),
            created_at: "2026-12-24T09:00:00Z".to_owned(),
            updated_at: "2026-12-24T10:00:00Z".to_owned(),
            source_branch: "feature".to_owned(),
            target_branch: "main".to_owned(),
            sha: Some("deadbeef".to_owned()),
            author: Some(ApiUser {
                id: 3,
                username: "bob".to_owned(),
                avatar_url: None,
            }),
            source_project_id: 2,
            target_project_id: 1,
        };
        let pr = to_pull_request(mr, Some("alice/repo".to_owned()));
        assert_eq!(pr.number, 9);
        assert!(pr.fork);
        assert_eq!(pr.head_ref, "feature");
        assert_eq!(pr.base_ref, "main");
        assert_eq!(pr.head_repo.as_deref(), Some("alice/repo"));
        assert_eq!(pr.author, "bob");
        assert_eq!(pr.review_decision, None);
    }

    #[test]
    fn a_same_project_merge_request_is_not_a_fork() {
        let mr = ApiMergeRequest {
            iid: 1,
            title: String::new(),
            description: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            source_branch: "b".to_owned(),
            target_branch: "main".to_owned(),
            sha: None,
            author: None,
            source_project_id: 1,
            target_project_id: 1,
        };
        let pr = to_pull_request(mr, None);
        assert!(!pr.fork);
    }

    #[test]
    fn the_project_segment_requires_gitlab() {
        let gitlab = RepoRef {
            kind: ProviderKind::Gitlab,
            instance_id: "gitlab".to_owned(),
            host: "gitlab.com".to_owned(),
            path: "group/sub/repo".to_owned(),
        };
        assert_eq!(
            GitlabClient::project(&gitlab).expect("the segment"),
            "group%2Fsub%2Frepo"
        );
        let github = RepoRef {
            kind: ProviderKind::Github,
            instance_id: "github".to_owned(),
            host: "github.com".to_owned(),
            path: "owner/repo".to_owned(),
        };
        assert!(GitlabClient::project(&github).is_err());
    }

    #[test]
    fn device_codes_parse_with_and_without_the_complete_uri() {
        let codes = parse_device_codes(
            r#"{"device_code":"dev1","user_code":"0A44L90H",
               "verification_uri":"https://gitlab.com/oauth/device",
               "verification_uri_complete":"https://gitlab.com/oauth/device?user_code=0A44L90H",
               "expires_in":300,"interval":5}"#,
        )
        .expect("the codes");
        assert_eq!(codes.device_code, "dev1");
        assert_eq!(codes.user_code, "0A44L90H");
        assert_eq!(
            codes.verification_uri_complete.as_deref(),
            Some("https://gitlab.com/oauth/device?user_code=0A44L90H")
        );
        assert_eq!(codes.interval, std::time::Duration::from_secs(5));
        assert_eq!(codes.expires_in, std::time::Duration::from_secs(300));

        // Timings GitLab omits stand at the documented defaults.
        let minimal = parse_device_codes(
            r#"{"device_code":"dev2","user_code":"X",
               "verification_uri":"https://gitlab.com/oauth/device"}"#,
        )
        .expect("the minimal codes");
        assert_eq!(minimal.verification_uri_complete, None);
        assert_eq!(minimal.interval, std::time::Duration::from_secs(5));
        assert_eq!(minimal.expires_in, std::time::Duration::from_secs(300));
    }

    #[test]
    fn an_invalid_client_refusal_points_at_the_application() {
        let err = device_flow_error(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":"invalid_client","error_description":"Client authentication failed"}"#,
        );
        assert!(
            err.to_string().contains("does not allow the device flow"),
            "{err}"
        );
        // Other refusals keep naming their status and first line.
        let err = device_flow_error(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"invalid_scope"}"#,
        );
        assert!(err.to_string().contains("400"), "{err}");
    }

    #[test]
    fn token_answers_classify_into_the_poll_states() {
        let authorized = classify_token_answer(
            r#"{"access_token":"tok","refresh_token":"ref","expires_in":7200}"#,
        );
        match authorized {
            TokenAnswer::Authorized(token) => {
                assert_eq!(token.access_token.expose_secret(), "tok");
                assert_eq!(
                    token
                        .refresh_token
                        .as_ref()
                        .map(SecretString::expose_secret),
                    Some("ref")
                );
                assert_eq!(token.expires_in, Some(7200));
            }
            other => panic!("the token must authorize, not {other:?}"),
        }
        assert!(matches!(
            classify_token_answer(r#"{"error":"authorization_pending"}"#),
            TokenAnswer::Pending
        ));
        assert!(matches!(
            classify_token_answer(r#"{"error":"slow_down"}"#),
            TokenAnswer::SlowDown(_)
        ));
        assert!(matches!(
            classify_token_answer(r#"{"error":"expired_token"}"#),
            TokenAnswer::Failed(_)
        ));
        assert!(matches!(
            classify_token_answer(r#"{"error":"access_denied"}"#),
            TokenAnswer::Failed(_)
        ));
        assert!(matches!(
            classify_token_answer("not json"),
            TokenAnswer::Failed(_)
        ));
    }

    #[test]
    fn reviews_group_discussion_notes_by_author_and_merge_approvals() {
        // Alice commented without approving, Bob commented and then
        // approved, Carol only approved: all three stand, Alice as
        // Commented, Bob and Carol as Approved.
        let discussions: Vec<ApiDiscussion> = serde_json::from_str(
            r#"[
              {"id":"d1","notes":[
                {"id":10,"body":"root","created_at":"2026-12-24T10:00:00Z",
                 "author":{"id":11,"username":"alice","avatar_url":null},
                 "position":{"new_path":"src/a.rs","old_path":"src/a.rs","new_line":3}},
                {"id":11,"body":"reply","created_at":"2026-12-24T11:00:00Z",
                 "author":{"id":22,"username":"bob","avatar_url":null}}]},
              {"id":"d2","notes":[
                {"id":12,"body":"other","created_at":"2026-12-24T09:00:00Z",
                 "author":{"id":22,"username":"bob","avatar_url":null},
                 "position":{"new_path":"src/b.rs","old_path":"src/b.rs","old_line":5}}]}
            ]"#,
        )
        .expect("the discussions parse");
        let approvals: ApiApprovals = serde_json::from_str(
            r#"{"approved_by":[
                {"user":{"id":22,"username":"bob","avatar_url":null},
                 "approved_at":"2026-12-24T12:00:00Z"},
                {"user":{"id":33,"username":"carol","avatar_url":null},
                 "approved_at":"2026-12-24T13:00:00Z"}]}"#,
        )
        .expect("the approvals parse");
        let reviews = reviews_from_approvals_and_discussions(approvals, &discussions);
        assert_eq!(
            reviews
                .iter()
                .map(|review| review.author.as_str())
                .collect::<Vec<_>>(),
            vec!["bob", "alice", "carol"],
            "earliest first: Bob's 09:00 note, Alice's 10:00, Carol's approval"
        );
        let alice = &reviews[1];
        assert_eq!(alice.state, ReviewState::Commented);
        assert_eq!(alice.id, 11);
        assert_eq!(alice.comments.len(), 1);
        assert_eq!(alice.comments[0].path, "src/a.rs");
        assert_eq!(alice.comments[0].line, Some(3));
        let bob = &reviews[0];
        assert_eq!(
            bob.state,
            ReviewState::Approved,
            "an approval upgrades the commenter's review"
        );
        assert_eq!(bob.comments.len(), 2);
        assert_eq!(
            bob.comments[0].side,
            ReviewCommentSide::Original,
            "the old-line note sorts first and keeps its side"
        );
        assert_eq!(bob.submitted_at.as_deref(), Some("2026-12-24T09:00:00Z"));
        let carol = &reviews[2];
        assert_eq!(carol.state, ReviewState::Approved);
        assert_eq!(carol.comments.len(), 0);
        assert_eq!(carol.submitted_at.as_deref(), Some("2026-12-24T13:00:00Z"));
    }

    #[test]
    fn reviews_skip_discussions_without_a_position() {
        // A conversation-only discussion has no diff anchor: its
        // notes belong to the overview, not to a synthesized review.
        let discussions: Vec<ApiDiscussion> = serde_json::from_str(
            r#"[{"id":"d1","notes":[
                {"id":10,"body":"hello","created_at":"2026-12-24T10:00:00Z",
                 "author":{"id":11,"username":"alice","avatar_url":null}}]}]"#,
        )
        .expect("the discussions parse");
        let approvals: ApiApprovals =
            serde_json::from_str(r#"{"approved_by":[]}"#).expect("the approvals parse");
        assert!(
            reviews_from_approvals_and_discussions(approvals, &discussions).is_empty(),
            "no diff notes and no approvers stands no reviews"
        );
    }

    #[test]
    fn an_approver_identity_prefers_the_nested_user() {
        let approver = ApiApprover {
            user: Some(ApiUser {
                id: 11,
                username: "carol".to_owned(),
                avatar_url: Some("https://example.com/a.png".to_owned()),
            }),
            username: String::new(),
            avatar_url: None,
            approved_at: String::new(),
        };
        let (login, avatar, id) = approver.identity();
        assert_eq!(login, "carol");
        assert_eq!(avatar.as_deref(), Some("https://example.com/a.png"));
        assert_eq!(id, 11);
    }
}
