//! The provider side of the worker: every call that is a forge's
//! own —
//! the reads (the pull-request list, the conversation, the reviews, the
//! threads, the checks and their logs, the sign-in's face), the writes
//! (the thread's resolve, the comment's reply, edit, and delete, the
//! conversation's post, the run's approval, the request's merge and
//! close), and the publish — together with the access module they all
//! ride: the repo path to an authenticated client with a fresh token,
//! the store kept current. The pool's loop routes the jobs here — the
//! list alone rides the worker, its guard reading the session; the
//! protocol (`Job`, `Outcome`) stays in the worker's root.

use diffslicer_core::{
    git,
    gitea::GiteaClient,
    github::{self, CheckRun},
    gitlab::{self, GitlabClient},
    provider::{Provider, ProviderKind, ProviderUser, RepoRef},
};
use futures::channel::oneshot;
use secrecy::{ExposeSecret as _, SecretString};

use diffslicer_git_providers::{
    git_providers, gitea_auth,
    github_auth::{self, GithubAuth},
    gitlab_auth,
};

use super::{ChecksAnswer, Job, Outcome};

/// Log a provider job's failure at the dispatch boundary and hand the
/// answer back unchanged. The screens toast most of these (and the
/// toast builder logs them), but several stand silently — the checks
/// section, the avatar — and a report needs the failure even when the
/// UI chose quiet.
fn log_failure<T>(label: &str, result: Result<T, String>) -> Result<T, String> {
    if let Err(err) = &result {
        tracing::error!("{label} failed: {err}");
    }
    result
}

/// The forge client every provider job rides: the origin's forge,
/// built from its stored sign-in. The forwarding methods below are
/// the [`Provider`] trait, dispatched on the variant — the helpers
/// call one shape and never name a provider.
#[allow(clippy::large_enum_variant)]
// Short-lived per job; boxing the GitHub client for 296 bytes
// would only churn every construction site.
enum ProviderClient {
    Github(github::GithubClient),
    Gitlab(GitlabClient),
    Gitea(GiteaClient),
}

macro_rules! forward {
    ($name:ident($($arg:ident : $ty:ty),* $(,)?) -> $ret:ty) => {
        async fn $name(&self, $($arg: $ty),*) -> $ret {
            match self {
                Self::Github(client) => <github::GithubClient as Provider>::$name(client, $($arg),*).await,
                Self::Gitlab(client) => <GitlabClient as Provider>::$name(client, $($arg),*).await,
                Self::Gitea(client) => <GiteaClient as Provider>::$name(client, $($arg),*).await,
            }
        }
    };
}

impl ProviderClient {
    forward!(
        list_open_pull_requests(
            repo: &RepoRef,
        )
            -> diffslicer_core::DiffslicerResult<Vec<github::PullRequest>>
    );
    forward!(
        fetch_review_decisions(
            repo: &RepoRef,
        ) -> diffslicer_core::DiffslicerResult<
            Vec<(u64, github::ReviewDecision)>,
        >
    );
    forward!(
        pull_request_head_sha(
            repo: &RepoRef,
            number: u64,
        ) -> diffslicer_core::DiffslicerResult<String>
    );
    forward!(
        fetch_pull_request_discussion(
            repo: &RepoRef,
            number: u64,
        ) -> diffslicer_core::DiffslicerResult<
            github::PullRequestDiscussion,
        >
    );
    forward!(
        fetch_pull_request_reviews(
            repo: &RepoRef,
            number: u64,
        ) -> diffslicer_core::DiffslicerResult<
            Vec<github::PullRequestReview>,
        >
    );
    forward!(
        fetch_review_threads(
            repo: &RepoRef,
            number: u64,
        )
            -> diffslicer_core::DiffslicerResult<Vec<github::ReviewThread>>
    );
    forward!(
        fetch_check_runs(
            repo: &RepoRef,
            head_sha: &str,
        ) -> diffslicer_core::DiffslicerResult<Vec<github::CheckRun>>
    );
    forward!(
        fetch_pending_approvals(
            repo: &RepoRef,
            head_sha: &str,
        ) -> diffslicer_core::DiffslicerResult<
            Vec<github::PendingWorkflowRun>,
        >
    );
    forward!(
        fetch_check_logs(
            repo: &RepoRef,
            check: &github::CheckRun,
        ) -> diffslicer_core::DiffslicerResult<github::WorkflowJobLog>
    );
    forward!(
        approve_workflow_run(repo: &RepoRef, run_id: u64) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        rerun_checks(
            repo: &RepoRef,
            checks: &[github::CheckRun],
            failed_only: bool,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        submit_review(
            repo: &RepoRef,
            number: u64,
            commit_id: &str,
            event: github::ReviewEvent,
            body: Option<&str>,
            comments: &[github::ReviewComment],
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        create_review_comment(
            repo: &RepoRef,
            number: u64,
            commit_id: &str,
            comment: &github::ReviewComment,
        ) -> diffslicer_core::DiffslicerResult<u64>
    );
    forward!(
        reply_to_review_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
            body: &str,
        ) -> diffslicer_core::DiffslicerResult<u64>
    );
    forward!(
        delete_review_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        update_review_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
            body: &str,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        post_pull_request_comment(
            repo: &RepoRef,
            number: u64,
            body: &str,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        delete_conversation_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        update_conversation_comment(
            repo: &RepoRef,
            number: u64,
            comment_id: u64,
            body: &str,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        fetch_merge_method(
            repo: &RepoRef,
            number: u64,
        )
            -> diffslicer_core::DiffslicerResult<Option<github::MergeMethod>>
    );
    forward!(
        merge_pull_request(
            repo: &RepoRef,
            number: u64,
            method: Option<github::MergeMethod>,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        close_pull_request(repo: &RepoRef, number: u64) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(
        set_review_thread_resolved(
            repo: &RepoRef,
            number: u64,
            thread_id: &str,
            resolved: bool,
        ) -> diffslicer_core::DiffslicerResult<()>
    );
    forward!(current_user() -> diffslicer_core::DiffslicerResult<ProviderUser>);
}

/// The auth stores every provider job reads: the GitHub token file
/// and the GitLab token file, each `None` where the platform offers
/// no config directory (or, in tests, always — the stores stand
/// only where a test names a path). Gitea stores are per-instance
/// and resolve by host through [`gitea_auth`].
#[derive(Clone)]
struct AuthPaths {
    github: Option<std::path::PathBuf>,
    gitlab: Option<std::path::PathBuf>,
}

impl AuthPaths {
    #[allow(clippy::missing_const_for_fn)]
    fn default_paths() -> Self {
        Self {
            github: github_auth::default_path(),
            gitlab: gitlab_auth::default_path(),
        }
    }
}

/// The provider reads and writes: the request's conversation, its
/// reviews, the threads, the comment box's post, the sign-in's face,
/// and the publish. Each rides the origin URL and the stored sign-in —
/// the repo path alone — and answers its reply; the pool's loop routes
/// them here.
///
/// The pull-request list is not one of them: its "no project is open"
/// guard reads the session, which lives on the worker —
/// [`dispatch_pull_list_job`] stands that job's body.
pub(super) fn dispatch_provider_job(runtime: &tokio::runtime::Runtime, job: Job) {
    match job {
        Job::FetchPullRequestDiscussion {
            repo,
            number,
            reply,
        } => {
            fetch_pull_request_discussion_job(runtime, &repo, number, reply);
        }
        Job::FetchPullRequestReviews {
            repo,
            number,
            reply,
        } => {
            fetch_pull_request_reviews_job(runtime, &repo, number, reply);
        }
        Job::FetchReviewThreads {
            repo,
            number,
            reply,
        } => {
            fetch_review_threads_job(runtime, &repo, number, reply);
        }
        Job::ResolveThread {
            repo,
            number,
            thread_id,
            resolved,
            reply,
        } => {
            resolve_thread_job(runtime, &repo, number, &thread_id, resolved, reply);
        }
        Job::ReplyReviewComment {
            repo,
            number,
            database_id,
            body,
            reply,
        } => {
            reply_review_comment_job(runtime, &repo, number, database_id, &body, reply);
        }
        Job::DeleteReviewComment {
            repo,
            number,
            database_id,
            reply,
        } => {
            delete_review_comment_job(runtime, &repo, number, database_id, reply);
        }
        Job::UpdateReviewComment {
            repo,
            number,
            database_id,
            body,
            reply,
        } => {
            update_review_comment_job(runtime, &repo, number, database_id, &body, reply);
        }
        Job::PostPullRequestComment {
            repo,
            number,
            body,
            reply,
        } => {
            post_pull_request_comment_job(runtime, &repo, number, &body, reply);
        }
        Job::DeletePullRequestComment {
            repo,
            number,
            comment_id,
            reply,
        } => {
            delete_conversation_comment_job(runtime, &repo, number, comment_id, reply);
        }
        Job::UpdatePullRequestComment {
            repo,
            number,
            comment_id,
            body,
            reply,
        } => {
            update_conversation_comment_job(runtime, &repo, number, comment_id, &body, reply);
        }
        Job::FetchUserAvatar { reply } => {
            // The face is the sign-in's own business — the store's
            // default path, the API's answer, nothing of the repo's.
            let outcome = runtime.block_on(fetch_current_user(AuthPaths::default_paths()));
            let _ = reply.send(Outcome::UserAvatar(outcome));
        }
        Job::SubmitPullRequestReview {
            repo,
            number,
            event,
            body,
            comments,
            reply,
        } => {
            // The publish is GitHub's own business too — the origin URL
            // and the stored sign-in carry it, the repo path alone.
            let outcome = publish_outcome(runtime, &repo, number, Some((event, body)), &comments);
            let _ = reply.send(outcome);
        }
        _ => unreachable!("only the provider's jobs arrive"),
    }
}

/// The request's final disposition: the merge and the close stood out
/// of the dispatcher's arms like the checks family — each posts its
/// call on the origin URL and the stored sign-in and answers its
/// reply, GitHub's refusal riding back as the outcome's complaint.
pub(super) fn dispatch_disposition_job(runtime: &tokio::runtime::Runtime, job: Job) {
    match job {
        Job::MergePullRequest {
            repo,
            number,
            reply,
        } => {
            let outcome = log_failure(
                "dispatch_disposition_job",
                runtime.block_on(merge_pull_request(
                    &repo,
                    number,
                    AuthPaths::default_paths(),
                )),
            );
            let _ = reply.send(Outcome::PullRequestMerged(outcome));
        }
        Job::ClosePullRequest {
            repo,
            number,
            reply,
        } => {
            let outcome = log_failure(
                "dispatch_disposition_job",
                runtime.block_on(close_pull_request(
                    &repo,
                    number,
                    AuthPaths::default_paths(),
                )),
            );
            let _ = reply.send(Outcome::PullRequestClosed(outcome));
        }
        _ => unreachable!("only the disposition's jobs arrive"),
    }
}

/// The pull-request list's job body: the one GitHub job that rides the
/// review worker — its "no project is open" guard reads the session,
/// which lives there. The worker hands the session's standing as a
/// plain fact; the fetch itself rides the repo path and the stored
/// sign-in like every other.
pub(super) fn dispatch_pull_list_job(
    runtime: &tokio::runtime::Runtime,
    project_open: bool,
    repo: &std::path::Path,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "dispatch_pull_list_job",
        runtime.block_on(fetch_pull_requests(
            project_open,
            repo,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::PullRequests(outcome));
}

/// The checks' business: the head's check runs and the log sheet's
/// workflow logs, the runs awaiting approval, and their approval —
/// GitHub's own business as well, stood out of the dispatcher's arms
/// like the repo and peek jobs stand out of the session-bound ones.
/// Each rides the origin URL and the stored sign-in — the repo path
/// alone — and answers its reply.
pub(super) fn dispatch_check_job(runtime: &tokio::runtime::Runtime, job: Job) {
    match job {
        Job::FetchChecks {
            repo,
            number,
            reply,
        } => {
            fetch_checks_job(runtime, &repo, number, reply);
        }
        Job::FetchCheckLogs { repo, check, reply } => {
            fetch_check_logs_job(runtime, &repo, &check, reply);
        }
        Job::ApproveWorkflowRun {
            repo,
            run_id,
            reply,
        } => {
            approve_workflow_run_job(runtime, &repo, run_id, reply);
        }
        Job::RerunWorkflowRuns {
            repo,
            checks,
            failed_only,
            reply,
        } => {
            rerun_checks_job(runtime, &repo, &checks, failed_only, reply);
        }
        _ => unreachable!("only the checks' business arrives"),
    }
}

/// The Checks section's fetch's job body: stood out of the dispatch
/// like the others — the head SHA resolved once, then the head's
/// checks and the runs awaiting approval on it read beside it.
fn fetch_checks_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    reply: oneshot::Sender<Outcome>,
) {
    // `fetch_checks` answers with a `ChecksAnswer`, not a `Result`:
    // each part stands or fails on its own inside it.
    let outcome = runtime.block_on(fetch_checks(repo, number, AuthPaths::default_paths()));
    let _ = reply.send(Outcome::Checks(outcome));
}

/// The log sheet's fetch's job body: stood out of the dispatch like
/// the others — the job behind the clicked check and its log text.
fn fetch_check_logs_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    check: &CheckRun,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "fetch_check_logs_job",
        runtime.block_on(fetch_check_logs(repo, check, AuthPaths::default_paths())),
    );
    let _ = reply.send(Outcome::CheckLogs(outcome));
}

/// The approval's job body: stood out of the dispatch like the others —
/// the run's approval posted, the run's ID riding back as the answer's
/// key.
fn approve_workflow_run_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    run_id: u64,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "approve_workflow_run_job",
        runtime.block_on(approve_workflow_run(
            repo,
            run_id,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::WorkflowRunApproved(outcome.map(|()| run_id)));
}

/// The re-run's job body: stood out of the dispatch like the others —
/// the runs behind the failed or cancelled checks' suites resolved,
/// each one's re-run posted, the ask riding the mode.
fn rerun_checks_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    checks: &[CheckRun],
    failed_only: bool,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "rerun_checks_job",
        runtime.block_on(rerun_checks(
            repo,
            checks,
            failed_only,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::WorkflowRerun(outcome));
}

/// The request's own page: its description, the two ends it stands
/// between, and the conversation comments — the overview sheet's
/// fetch.
fn fetch_pull_request_discussion_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "fetch_pull_request_discussion_job",
        runtime.block_on(fetch_pull_request_discussion(
            repo,
            number,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::PullRequestDiscussion(outcome));
}

/// The request's review list: the submitted reviews of `repo`'s pull
/// request `number` — the sidebar's list's fetch.
fn fetch_pull_request_reviews_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "fetch_pull_request_reviews_job",
        runtime.block_on(fetch_pull_request_reviews(
            repo,
            number,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::PullRequestReviews(outcome));
}

/// The request's threads: GitHub's own grouping of the feedback — the
/// diff's inline cards' fetch — of `repo`'s pull request `number`.
fn fetch_review_threads_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "fetch_review_threads_job",
        runtime.block_on(fetch_review_threads(
            repo,
            number,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::ReviewThreads(outcome));
}

/// The thread's resolve: the mutation keys on the thread's global node
/// ID — no repository-scoped URL: the client rides the stored sign-in
/// alone.
fn resolve_thread_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    thread_id: &str,
    resolved: bool,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "resolve_thread_job",
        runtime.block_on(resolve_thread(
            repo,
            number,
            thread_id,
            resolved,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::ThreadResolved(outcome));
}

/// The comment's reply: the text rides to GitHub under the review
/// comment `comment_id` carries, on `repo`'s pull request `number`.
fn reply_review_comment_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    body: &str,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "reply_review_comment_job",
        runtime.block_on(reply_review_comment(
            repo,
            number,
            comment_id,
            body,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::CommentReplied(outcome));
}

/// The review comment's withdrawal: the reviewer's own review comment
/// deleted from `repo`'s pull request — the thread card's row's
/// withdrawal.
fn delete_review_comment_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "delete_review_comment_job",
        runtime.block_on(delete_review_comment(
            repo,
            number,
            comment_id,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::CommentDeleted(outcome));
}

/// The review comment's edit: the reviewer's own review comment's new
/// body rewritten on `repo`'s pull request — the thread card's row's
/// edit.
fn update_review_comment_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    body: &str,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "update_review_comment_job",
        runtime.block_on(update_review_comment(
            repo,
            number,
            comment_id,
            body,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::CommentUpdated(outcome));
}

/// The conversation comment's post: the text rides to GitHub on the
/// request itself — `repo`'s pull request `number`, the overview
/// sheet's comment box's post.
fn post_pull_request_comment_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    body: &str,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "post_pull_request_comment_job",
        runtime.block_on(post_pull_request_comment(
            repo,
            number,
            body,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::CommentPosted(outcome));
}

/// The conversation comment's withdrawal: the comment leaves GitHub —
/// `repo`'s pull request, the overview sheet's row's withdrawal.
fn delete_conversation_comment_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "delete_conversation_comment_job",
        runtime.block_on(delete_conversation_comment(
            repo,
            number,
            comment_id,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::CommentDeleted(outcome));
}

/// The conversation comment's edit: the new body rides to GitHub on
/// the request itself — `repo`'s pull request, the overview sheet's
/// row's edit.
fn update_conversation_comment_job(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    body: &str,
    reply: oneshot::Sender<Outcome>,
) {
    let outcome = log_failure(
        "update_conversation_comment_job",
        runtime.block_on(update_conversation_comment(
            repo,
            number,
            comment_id,
            body,
            AuthPaths::default_paths(),
        )),
    );
    let _ = reply.send(Outcome::CommentUpdated(outcome));
}

/// The open pull requests of `repo`'s forge origin: the repository
/// from the origin URL, the sign-in from the store at `auth` —
/// refreshed ahead of its expiry when the store carries the
/// companion. `project_open` stands the session's fact the caller
/// read — the job rides the worker for this guard alone. `Ok(None)`
/// when the integration does not apply — an origin that is no forge
/// repository, or no stored sign-in to read the list with — and the
/// picker hides the section; `Err` when no project stands, the fetch
/// itself failed, or the sign-in died and a new one is owed.
async fn fetch_pull_requests(
    project_open: bool,
    repo: &std::path::Path,
    auth: AuthPaths,
) -> Result<Option<Vec<github::PullRequest>>, String> {
    if !project_open {
        return Err("no project is open".to_owned());
    }
    // The integration applies only with a forge origin the
    // repository's provider selection allows and a stored sign-in;
    // without either the section stays hidden — silence, not an
    // error.
    let Some(remote) = git_providers::resolve(repo) else {
        return Ok(None);
    };
    let signed_in = match remote.kind {
        ProviderKind::Github => {
            if github_auth::is_default_host(&remote.host) {
                github_auth::load_at(auth.github.as_deref()).is_some()
            } else {
                github_auth::load_for_host(&remote.host).is_some()
            }
        }
        ProviderKind::Gitlab => {
            if gitlab_auth::is_default_host(&remote.host) {
                gitlab_auth::load_at(auth.gitlab.as_deref()).is_some()
            } else {
                gitlab_auth::load_for_host(&remote.host).is_some()
            }
        }
        ProviderKind::Gitea => gitea_auth::load_for_host(&remote.host).is_some(),
    };
    if !signed_in {
        return Ok(None);
    }
    let (client, remote) = provider_context(repo, auth).await?;
    tracing::debug!("fetching the open pull requests of {}", remote.path);
    let mut pulls = client
        .list_open_pull_requests(&remote)
        .await
        .map_err(|err| err.to_string())?;
    // The verdicts ride best-effort: the decisions' call failing
    // leaves the rows standing, their badges simply absent — the
    // list itself is the news, the verdicts its garnish. One call
    // answers the whole list on GitHub; GitLab stands none.
    match client.fetch_review_decisions(&remote).await {
        Ok(decisions) => {
            for pr in &mut pulls {
                pr.review_decision = decisions
                    .iter()
                    .find(|(number, _)| *number == pr.number)
                    .map(|(_, decision)| *decision);
            }
        }
        Err(err) => {
            tracing::warn!("the review decisions could not be fetched: {err}");
        }
    }
    Ok(Some(pulls))
}

/// The pull request's own page — its description, the two ends it
/// stands between, and the conversation comments: the origin URL
/// and the stored sign-in carry the call — the same context every
/// provider read rides — the repo path alone.
async fn fetch_pull_request_discussion(
    repo: &std::path::Path,
    number: u64,
    auth: AuthPaths,
) -> Result<github::PullRequestDiscussion, String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .fetch_pull_request_discussion(&remote, number)
        .await
        .map_err(|err| err.to_string())
}

/// The conversation comment posted on `repo`'s pull request
/// `number` — the overview sheet's comment box's post: the origin
/// URL and the stored sign-in carry the call — the same context
/// every provider read rides — the repo path alone.
async fn post_pull_request_comment(
    repo: &std::path::Path,
    number: u64,
    body: &str,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .post_pull_request_comment(&remote, number, body)
        .await
        .map_err(|err| err.to_string())
}

/// The conversation comment withdrawn from `repo`'s pull request —
/// the overview sheet's row's withdrawal: the origin URL and the
/// stored sign-in carry the call — the same context every provider
/// read rides — the repo path alone.
async fn delete_conversation_comment(
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .delete_conversation_comment(&remote, number, comment_id)
        .await
        .map_err(|err| err.to_string())
}

/// The conversation comment rewritten on `repo`'s pull request —
/// the overview sheet's row's edit: the origin URL and the stored
/// sign-in carry the call — the same context every provider read
/// rides — the repo path alone.
async fn update_conversation_comment(
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    body: &str,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .update_conversation_comment(&remote, number, comment_id, body)
        .await
        .map_err(|err| err.to_string())
}

/// The submitted reviews of `repo`'s pull request `number`: the
/// origin URL and the stored sign-in carry the call — the same
/// context every provider read rides — the repo path alone.
async fn fetch_pull_request_reviews(
    repo: &std::path::Path,
    number: u64,
    auth: AuthPaths,
) -> Result<Vec<github::PullRequestReview>, String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .fetch_pull_request_reviews(&remote, number)
        .await
        .map_err(|err| err.to_string())
}

/// The review threads of `repo`'s pull request `number`: the
/// forge's own grouping of the request's feedback — resolved-able
/// threads over their comments — the origin URL and the stored
/// sign-in carrying the call, the repo path alone.
async fn fetch_review_threads(
    repo: &std::path::Path,
    number: u64,
    auth: AuthPaths,
) -> Result<Vec<github::ReviewThread>, String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .fetch_review_threads(&remote, number)
        .await
        .map_err(|err| err.to_string())
}

/// The Checks section's fetch of `repo`'s pull request `number`: the
/// head SHA resolved once — the worker's own read of the request —
/// then the checks of that commit and the runs awaiting approval on
/// it read beside it, every page of them. Each read stands or fails
/// on its own: a fetch that fell before the reads began — no
/// context, no head — stands the same complaint in both. The origin
/// URL and the stored sign-in carry the calls — the same context
/// every provider read rides — the repo path alone.
async fn fetch_checks(repo: &std::path::Path, number: u64, auth: AuthPaths) -> ChecksAnswer {
    let resolved = async {
        let (client, remote) = provider_context(repo, auth).await?;
        let sha = client
            .pull_request_head_sha(&remote, number)
            .await
            .map_err(|err| err.to_string())?;
        Ok::<_, String>((client, remote, sha))
    }
    .await;
    let (client, remote, sha) = match resolved {
        Ok(resolved) => resolved,
        Err(err) => {
            return ChecksAnswer {
                checks: Err(err.clone()),
                pending: Err(err),
            };
        }
    };
    ChecksAnswer {
        checks: client
            .fetch_check_runs(&remote, &sha)
            .await
            .map_err(|err| err.to_string()),
        pending: client
            .fetch_pending_approvals(&remote, &sha)
            .await
            .map_err(|err| err.to_string()),
    }
}

/// The log sheet's fetch: the log text of the job behind the
/// clicked check. The origin URL and the stored sign-in carry the
/// call — the same context every provider read rides — the repo
/// path alone.
async fn fetch_check_logs(
    repo: &std::path::Path,
    check: &github::CheckRun,
    auth: AuthPaths,
) -> Result<github::WorkflowJobLog, String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .fetch_check_logs(&remote, check)
        .await
        .map_err(|err| err.to_string())
}

/// The run's approval: the gate a forge sets before a run from a
/// public fork starts (or a manual job starts at all) — the run's
/// ID keys the call, the sign-in stands behind the token. The
/// forge's refusal answers as the error: nothing here fakes the
/// stand.
async fn approve_workflow_run(
    repo: &std::path::Path,
    run_id: u64,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .approve_workflow_run(&remote, run_id)
        .await
        .map_err(|err| err.to_string())
}

/// The re-run: the failed or cancelled checks re-run, every job or
/// only the failed ones as asked. One check's refusal stands the
/// whole re-run's error: the reviewer asked for the pair, and a
/// half-posted scope reads as a failure, not a success.
async fn rerun_checks(
    repo: &std::path::Path,
    checks: &[github::CheckRun],
    failed_only: bool,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .rerun_checks(&remote, checks, failed_only)
        .await
        .map_err(|err| err.to_string())
}

/// The merge: pull request `number` merges into the branch it
/// merges into — the repository's origin URL and the stored
/// sign-in carrying the call, the repo path alone. The method
/// rides the forge's own pick for the request when it proposes
/// one — best-effort, a read that fell standing the endpoint's
/// default in the merge's place, the forge's refusal then naming
/// what it stands against. The forge's refusal to merge (a
/// conflict, a protection rule, or a reviewer without the
/// repository's write access) answers as the error: nothing here
/// fakes the merge.
async fn merge_pull_request(
    repo: &std::path::Path,
    number: u64,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    let method = client
        .fetch_merge_method(&remote, number)
        .await
        .unwrap_or_default();
    client
        .merge_pull_request(&remote, number, method)
        .await
        .map_err(|err| err.to_string())
}

/// The close: pull request `number` closes without merging — the
/// same context every provider write rides, the sign-in standing
/// behind the token. The forge's refusal answers as the error:
/// nothing here fakes the close.
async fn close_pull_request(
    repo: &std::path::Path,
    number: u64,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .close_pull_request(&remote, number)
        .await
        .map_err(|err| err.to_string())
}

/// The thread's resolved stand: the forge's thread key on `repo`'s
/// pull request `number`. The forge's refusal (a reviewer without
/// the repository's write access, most often) answers as the error:
/// nothing here fakes the stand.
async fn resolve_thread(
    repo: &std::path::Path,
    number: u64,
    thread_id: &str,
    resolved: bool,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .set_review_thread_resolved(&remote, number, thread_id, resolved)
        .await
        .map_err(|err| err.to_string())
}

/// The reply's post: the text rides to the forge as a reply under
/// the review comment `comment_id` carries — the same context every
/// provider read rides, the sign-in standing behind the token.
/// Answers with the new comment's ID.
async fn reply_review_comment(
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    body: &str,
    auth: AuthPaths,
) -> Result<u64, String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .reply_to_review_comment(&remote, number, comment_id, body)
        .await
        .map_err(|err| err.to_string())
}

/// The comment's withdrawal: the reviewer's own review comment
/// deleted from `repo`'s pull request — the same context every
/// provider read rides, the sign-in standing behind the token.
async fn delete_review_comment(
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .delete_review_comment(&remote, number, comment_id)
        .await
        .map_err(|err| err.to_string())
}

/// The comment's edit: the reviewer's own review comment's body
/// rewritten on `repo`'s pull request — the same context every
/// provider read rides, the sign-in standing behind the token.
async fn update_review_comment(
    repo: &std::path::Path,
    number: u64,
    comment_id: u64,
    body: &str,
    auth: AuthPaths,
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    client
        .update_review_comment(&remote, number, comment_id, body)
        .await
        .map_err(|err| err.to_string())
}

/// The provider context every publish and fetch rides: the
/// repository parsed from `repo`'s origin URL and an authenticated
/// client built from the stored sign-in at `auth` — GitHub's
/// [`current_github_auth`] keeps its token current; GitLab's PAT
/// stands as stored. The origin that is no forge repository, or
/// the sign-in that died and cannot be renewed, says so in as many
/// words.
async fn provider_context(
    repo: &std::path::Path,
    auth: AuthPaths,
) -> Result<(ProviderClient, RepoRef), String> {
    if git::remote_url(repo, git::GITHUB_REMOTE).is_none() {
        return Err(format!(
            "`{}` has no `{}` remote — only a forge repository can publish to its forge",
            repo.display(),
            git::GITHUB_REMOTE
        ));
    }
    let Some(remote) = git_providers::resolve(repo) else {
        return Err(format!(
            "the `{}` remote of `{}` is no forge repository diffslicer serves under its \
             provider selection — comments can only be published to a forge",
            git::GITHUB_REMOTE,
            repo.display()
        ));
    };
    match remote.kind {
        ProviderKind::Github => {
            if github_auth::is_default_host(&remote.host) {
                let auth = current_github_auth(auth.github.as_deref()).await?;
                github::GithubClient::try_new(auth.access_token)
                    .map(|client| (ProviderClient::Github(client), remote))
                    .map_err(|err| err.to_string())
            } else {
                // A GitHub Enterprise instance signs in with a pasted
                // token: no refresh grant, the stored token rides as-is.
                let Some(auth) = github_auth::load_for_host(&remote.host) else {
                    return Err(format!(
                        "no GitHub sign-in is stored for {} — sign in from Settings → Git providers",
                        remote.host
                    ));
                };
                github::GithubClient::with_api_base(auth.access_token, &remote.api_base())
                    .map(|client| (ProviderClient::Github(client), remote))
                    .map_err(|err| err.to_string())
            }
        }
        ProviderKind::Gitlab => {
            if gitlab_auth::is_default_host(&remote.host) {
                let auth = current_gitlab_auth(auth.gitlab.as_deref()).await?;
                GitlabClient::try_new(auth.access_token)
                    .map(|client| (ProviderClient::Gitlab(client), remote))
                    .map_err(|err| err.to_string())
            } else {
                // A self-hosted instance signs in with a pasted
                // token: no refresh grant, the stored token rides as-is.
                let Some(auth) = gitlab_auth::load_for_host(&remote.host) else {
                    return Err(format!(
                        "no GitLab sign-in is stored for {} — sign in from Settings → Git providers",
                        remote.host
                    ));
                };
                GitlabClient::with_base_url(auth.access_token, &remote.api_base())
                    .map(|client| (ProviderClient::Gitlab(client), remote))
                    .map_err(|err| err.to_string())
            }
        }
        ProviderKind::Gitea => {
            let Some(auth) = gitea_auth::load_for_host(&remote.host) else {
                return Err(format!(
                    "no Gitea sign-in is stored for {} — sign in from Settings → Git providers",
                    remote.host
                ));
            };
            GiteaClient::with_base_url(auth.access_token, &auth.base_url)
                .map(|client| (ProviderClient::Gitea(client), remote))
                .map_err(|err| err.to_string())
        }
    }
}

/// The stored GitHub sign-in at `auth_file` with its token
/// current: loaded, refreshed ahead of its expiry when the store
/// carries the companion, and the renewed pair stood back in the
/// store — the next call reads the fresh one. A sign-in that
/// cannot be renewed is owed again: say so rather than fail
/// silently.
async fn current_github_auth(auth_file: Option<&std::path::Path>) -> Result<GithubAuth, String> {
    // No stored sign-in: there is nothing to work with.
    let Some(mut auth) = github_auth::load_at(auth_file) else {
        return Err("no GitHub sign-in is stored — sign in from Settings → GitHub".to_owned());
    };
    let now = github_auth::unix_now();
    if !auth.needs_refresh(now) {
        return Ok(auth);
    }
    let Some(refresh_token) = auth.refresh_token.as_ref().map(SecretString::expose_secret) else {
        return Err(
            "the GitHub sign-in has expired — sign in again from Settings → GitHub".to_owned(),
        );
    };
    match github::refresh_access_token(github::DEFAULT_CLIENT_ID, refresh_token).await {
        Ok(fresh) => {
            auth = GithubAuth {
                access_token: fresh.access_token,
                // The rotation replaces the companion: the old one is
                // dead once the new pair stands.
                refresh_token: fresh.refresh_token,
                expires_at: fresh
                    .expires_in
                    .map(|secs| now + i64::try_from(secs).unwrap_or(i64::MAX)),
                login: auth.login.take(),
                avatar_url: auth.avatar_url.take(),
                base_url: None,
            };
            github_auth::store_at(auth_file, &auth);
            Ok(auth)
        }
        Err(err) => Err(format!(
            "the GitHub sign-in could not be refreshed — sign in again from Settings → GitHub ({err})"
        )),
    }
}

/// The stored GitLab sign-in at `auth_file` with its token
/// current: loaded, refreshed ahead of its expiry when the store
/// carries the companion, and the renewed pair stood back in the
/// store — the next call reads the fresh one. A sign-in that
/// cannot be renewed is owed again: say so rather than fail
/// silently.
async fn current_gitlab_auth(
    auth_file: Option<&std::path::Path>,
) -> Result<gitlab_auth::GitlabAuth, String> {
    // No stored sign-in: there is nothing to work with.
    let Some(mut auth) = gitlab_auth::load_at(auth_file) else {
        return Err("no GitLab sign-in is stored — sign in from Settings → GitLab".to_owned());
    };
    let now = gitlab_auth::unix_now();
    if !auth.needs_refresh(now) {
        return Ok(auth);
    }
    let Some(refresh_token) = auth.refresh_token.as_ref().map(SecretString::expose_secret) else {
        return Err(
            "the GitLab sign-in has expired — sign in again from Settings → GitLab".to_owned(),
        );
    };
    match gitlab::refresh_access_token(gitlab::DEFAULT_CLIENT_ID, refresh_token).await {
        Ok(fresh) => {
            auth = gitlab_auth::GitlabAuth {
                access_token: fresh.access_token,
                // The rotation replaces the companion: the old one is
                // dead once the new pair stands.
                refresh_token: fresh.refresh_token,
                expires_at: fresh
                    .expires_in
                    .map(|secs| now + i64::try_from(secs).unwrap_or(i64::MAX)),
                login: auth.login.take(),
                avatar_url: auth.avatar_url.take(),
                base_url: None,
            };
            gitlab_auth::store_at(auth_file, &auth);
            Ok(auth)
        }
        Err(err) => Err(format!(
            "the GitLab sign-in could not be refreshed — sign in again from Settings → GitLab ({err})"
        )),
    }
}

/// The signed-in account's face, via the API: whichever forge the
/// reviewer is signed in to — the GitHub sign-in when one stands,
/// the GitLab one behind it — asks the API for the account, and
/// the avatar it reports stands back in the store, so a sign-in
/// stored before the avatar field existed asks once and never
/// again. `Err` when no sign-in stands or the API refuses —
/// best-effort by contract: a comment without a face still stands.
async fn fetch_current_user(auth: AuthPaths) -> Result<ProviderUser, String> {
    if let Some(stored) = github_auth::load_at(auth.github.as_deref()) {
        let current = current_github_auth(auth.github.as_deref()).await?;
        let user = ProviderClient::Github(
            github::GithubClient::try_new(current.access_token.clone())
                .map_err(|err| err.to_string())?,
        )
        .current_user()
        .await
        .map_err(|err| err.to_string())?;
        if stored.avatar_url.is_none() && user.avatar_url.is_some() {
            let mut refreshed = current;
            refreshed.login = Some(user.login.clone());
            refreshed.avatar_url.clone_from(&user.avatar_url);
            github_auth::store_at(auth.github.as_deref(), &refreshed);
        }
        return Ok(user);
    }
    if gitlab_auth::load_at(auth.gitlab.as_deref()).is_some() {
        let current = current_gitlab_auth(auth.gitlab.as_deref()).await?;
        let user = ProviderClient::Gitlab(
            GitlabClient::try_new(current.access_token.clone()).map_err(|err| err.to_string())?,
        )
        .current_user()
        .await
        .map_err(|err| err.to_string())?;
        if current.avatar_url.is_none() && user.avatar_url.is_some() {
            let mut refreshed = current;
            refreshed.login = Some(user.login.clone());
            refreshed.avatar_url.clone_from(&user.avatar_url);
            gitlab_auth::store_at(auth.gitlab.as_deref(), &refreshed);
        }
        return Ok(user);
    }
    // Custom instances (and Gitea's public one): whichever stands a
    // sign-in, the first that names its account answers.
    for instance in git_providers::all_instances() {
        if git_providers::is_preconfigured(&instance)
            && matches!(instance.kind, ProviderKind::Github | ProviderKind::Gitlab)
        {
            // The device-flow defaults were answered above.
            continue;
        }
        let user = match instance.kind {
            ProviderKind::Github => github_auth::load_for_host(&instance.host)
                .and_then(|auth| {
                    github::GithubClient::with_api_base(auth.access_token, &instance.api_base())
                        .ok()
                })
                .map(ProviderClient::Github),
            ProviderKind::Gitlab => gitlab_auth::load_for_host(&instance.host)
                .and_then(|auth| {
                    GitlabClient::with_base_url(auth.access_token, &instance.api_base()).ok()
                })
                .map(ProviderClient::Gitlab),
            ProviderKind::Gitea => gitea_auth::load_for_host(&instance.host)
                .and_then(|auth| GiteaClient::with_base_url(auth.access_token, &auth.base_url).ok())
                .map(ProviderClient::Gitea),
        };
        if let Some(client) = user
            && let Ok(user) = client.current_user().await
        {
            return Ok(user);
        }
    }
    Err("no sign-in is stored — sign in from Settings → Git providers".to_owned())
}

/// The review publish's body: run [`publish_to_provider`] on the
/// worker's runtime and wrap its answer as the outcome the screen
/// reads. The sign-in stands at the store's default path — the
/// same one every provider call reads.
pub(super) fn publish_outcome(
    runtime: &tokio::runtime::Runtime,
    repo: &std::path::Path,
    number: u64,
    review: Option<(github::ReviewEvent, Option<String>)>,
    comments: &[github::ReviewComment],
) -> Outcome {
    Outcome::Published(runtime.block_on(publish_to_provider(
        repo,
        AuthPaths::default_paths(),
        number,
        review,
        comments,
    )))
}

/// The review `repo`'s pull request `number` publishes to the
/// forge: the head commit the publish is anchored at, the review
/// submitted with its inline comments when one stands, or every
/// comment posted on its own. Answers with how it landed — the
/// screen removes the comments it carried from the store.
async fn publish_to_provider(
    repo: &std::path::Path,
    auth: AuthPaths,
    number: u64,
    review: Option<(github::ReviewEvent, Option<String>)>,
    comments: &[github::ReviewComment],
) -> Result<(), String> {
    let (client, remote) = provider_context(repo, auth).await?;
    // The anchor: the pull request's head commit — the commit the
    // forge weighs the review or the comment against.
    let commit_id = client
        .pull_request_head_sha(&remote, number)
        .await
        .map_err(|err| err.to_string())?;
    if let Some((event, body)) = review {
        client
            .submit_review(
                &remote,
                number,
                &commit_id,
                event,
                body.as_deref(),
                comments,
            )
            .await
            .map_err(|err| err.to_string())?;
        return Ok(());
    }
    // No review: every comment stands on its own — one post each, in
    // order, so a failure names the comment that refused.
    for (ix, comment) in comments.iter().enumerate() {
        client
            .create_review_comment(&remote, number, &commit_id, comment)
            .await
            .map_err(|err| format!("comment {} of {}: {err}", ix + 1, comments.len()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::runtime;
    use super::*;
    use crate::testutil::{repo_with_branches, run_git};

    fn paths(dir: &tempfile::TempDir) -> AuthPaths {
        AuthPaths {
            github: Some(dir.path().join("github_token.json")),
            gitlab: Some(dir.path().join("gitlab_token.json")),
        }
    }

    #[test]
    fn the_pull_request_list_needs_a_forge_origin_and_a_sign_in() {
        // No project standing: the job says so rather than fetching —
        // the guard the worker's session stands for.
        let dir = repo_with_branches();
        let auth = paths(&dir);
        assert_eq!(
            runtime().block_on(fetch_pull_requests(false, dir.path(), auth.clone())),
            Err("no project is open".to_owned())
        );

        // No origin at all: the section stays hidden, silently.
        assert_eq!(
            runtime().block_on(fetch_pull_requests(true, dir.path(), auth.clone())),
            Ok(None)
        );

        // An origin that is no forge diffslicer serves: the same silence.
        run_git(
            dir.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://example.com/owner/repo.git",
            ],
        );
        assert_eq!(
            runtime().block_on(fetch_pull_requests(true, dir.path(), auth.clone())),
            Ok(None)
        );

        // A forge origin but no stored sign-in: the same silence —
        // the list needs one to read. (The origin URL is never dialled
        // here: the sign-in check comes first.)
        run_git(
            dir.path(),
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:owner/repo.git",
            ],
        );
        assert_eq!(
            runtime().block_on(fetch_pull_requests(true, dir.path(), auth.clone())),
            Ok(None)
        );
        run_git(
            dir.path(),
            &[
                "remote",
                "set-url",
                "origin",
                "git@gitlab.com:group/repo.git",
            ],
        );
        assert_eq!(
            runtime().block_on(fetch_pull_requests(true, dir.path(), auth)),
            Ok(None)
        );
    }

    #[test]
    fn an_expired_sign_in_without_a_companion_says_so() {
        let dir = repo_with_branches();
        run_git(
            dir.path(),
            &["remote", "add", "origin", "git@github.com:owner/repo.git"],
        );
        // A sign-in whose token died and carries no refresh
        // companion: nothing can renew it, and the fetch says so
        // rather than hiding the failure behind a silent empty list.
        github_auth::store_at(
            Some(&dir.path().join("github_token.json")),
            &GithubAuth {
                access_token: SecretString::from("gho_dead"),
                refresh_token: None,
                expires_at: Some(github_auth::unix_now() - 10),
                login: None,
                avatar_url: None,
                base_url: None,
            },
        );
        let outcome = runtime().block_on(fetch_pull_requests(true, dir.path(), paths(&dir)));
        match outcome {
            Err(message) => assert!(message.contains("sign in again"), "{message}"),
            Ok(other) => panic!("the expired sign-in must be an error, not {other:?}"),
        }
    }

    #[test]
    fn an_expired_gitlab_sign_in_without_a_companion_says_so() {
        let dir = repo_with_branches();
        run_git(
            dir.path(),
            &["remote", "add", "origin", "git@gitlab.com:group/repo.git"],
        );
        gitlab_auth::store_at(
            Some(&dir.path().join("gitlab_token.json")),
            &gitlab_auth::GitlabAuth {
                access_token: SecretString::from("glpat_dead"),
                refresh_token: None,
                expires_at: Some(gitlab_auth::unix_now() - 10),
                login: None,
                avatar_url: None,
                base_url: None,
            },
        );
        let outcome = runtime().block_on(fetch_pull_requests(true, dir.path(), paths(&dir)));
        match outcome {
            Err(message) => assert!(message.contains("sign in again"), "{message}"),
            Ok(other) => panic!("the expired sign-in must be an error, not {other:?}"),
        }
    }

    /// The avatar ask's preconditions: no stored sign-in says so in
    /// as many words, and a current sign-in comes back untouched —
    /// no refresh, no store write. Neither path dials the forge:
    /// the API call itself is the network's, and the store's answers
    /// stand before it.
    #[test]
    fn the_avatar_ask_needs_a_sign_in_and_leaves_a_current_one_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth = paths(&dir);

        // No stored sign-in: the ask says so.
        let err = runtime()
            .block_on(fetch_current_user(auth))
            .expect_err("no sign-in stands");
        assert!(err.contains("no sign-in is stored"), "{err}");

        // A current sign-in — a non-expiring token: nothing to
        // refresh, the store stands as it is.
        github_auth::store_at(
            Some(&dir.path().join("github_token.json")),
            &GithubAuth {
                access_token: SecretString::from("gho_current"),
                refresh_token: None,
                expires_at: None,
                login: Some("octocat".to_owned()),
                avatar_url: None,
                base_url: None,
            },
        );
        let current = runtime()
            .block_on(current_github_auth(Some(
                &dir.path().join("github_token.json"),
            )))
            .expect("the current sign-in comes back");
        assert_eq!(current.login.as_deref(), Some("octocat"));
        assert_eq!(current.avatar_url, None);
        // The store is untouched: no refresh stood, nothing was
        // written.
        let stored = github_auth::load_at(Some(&dir.path().join("github_token.json")))
            .expect("the store reads");
        assert_eq!(stored.access_token.expose_secret(), "gho_current");
    }

    /// The publish's preconditions: a forge origin and a stored
    /// sign-in — every one missing says so in as many words rather
    /// than failing at the API. None of these paths dials a forge.
    #[test]
    fn the_publish_needs_a_forge_origin_and_a_sign_in() {
        let dir = repo_with_branches();
        let repo = dir.path();
        let auth = paths(&dir);

        // No origin at all.
        let err = runtime()
            .block_on(publish_to_provider(repo, auth.clone(), 1, None, &[]))
            .expect_err("the missing origin fails the publish");
        assert!(err.contains("no `origin` remote"), "{err}");

        // An origin that is no forge diffslicer serves.
        run_git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "https://example.com/owner/repo.git",
            ],
        );
        let err = runtime()
            .block_on(publish_to_provider(repo, auth.clone(), 1, None, &[]))
            .expect_err("the unknown-forge origin fails the publish");
        assert!(err.contains("no forge repository"), "{err}");

        // A GitLab origin but no stored sign-in: there is nothing to
        // publish with.
        run_git(
            repo,
            &[
                "remote",
                "set-url",
                "origin",
                "git@gitlab.com:group/repo.git",
            ],
        );
        let err = runtime()
            .block_on(publish_to_provider(repo, auth.clone(), 1, None, &[]))
            .expect_err("the missing GitLab sign-in fails the publish");
        assert!(err.contains("no GitLab sign-in is stored"), "{err}");

        // A GitHub origin but no stored sign-in: the same, GitHub's
        // own words.
        run_git(
            repo,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:owner/repo.git",
            ],
        );
        let err = runtime()
            .block_on(publish_to_provider(repo, auth, 1, None, &[]))
            .expect_err("the missing sign-in fails the publish");
        assert!(err.contains("no GitHub sign-in is stored"), "{err}");
    }

    /// A stored sign-in that has expired and carries no companion
    /// cannot be renewed — the publish says so rather than posting
    /// with a dead token.
    #[test]
    fn the_publish_of_an_expired_sign_in_without_a_companion_says_so() {
        let dir = repo_with_branches();
        let repo = dir.path();
        run_git(
            repo,
            &["remote", "add", "origin", "git@github.com:owner/repo.git"],
        );
        github_auth::store_at(
            Some(&dir.path().join("github_token.json")),
            &GithubAuth {
                access_token: SecretString::from("gho_dead"),
                refresh_token: None,
                expires_at: Some(github_auth::unix_now() - 10),
                login: None,
                avatar_url: None,
                base_url: None,
            },
        );
        let err = runtime()
            .block_on(publish_to_provider(repo, paths(&dir), 1, None, &[]))
            .expect_err("the expired sign-in fails the publish");
        assert!(err.contains("sign in again"), "{err}");
    }
}
