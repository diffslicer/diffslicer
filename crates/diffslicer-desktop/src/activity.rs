//! The activity registry: the status bar's entries, and the rule that
//! keeps them honest — an entry stands while its activity does.
//!
//! A flow stands an entry up when it starts ([`acquire`]) and takes it
//! down when it ends ([`clear`]); the activity — the domain's own
//! vocabulary of ongoing work, one variant apiece — is the entry's
//! identity and the handle its flow rides. The dispatch module holds
//! the activity for every crossing it owns, so the crossing's end
//! (answered, lost, or the screen gone) is the entry's end: no flow
//! orphans an entry, and the "screen died mid-job" fallback handles
//! have nothing left to fall back to.
//!
//! One entry stands per activity — flows of one activity share the
//! entry, the latest writer's word ruling its text — the footing the
//! bar has always ridden. Every operation is best-effort: no root
//! standing, nothing stands, nothing fails.
//!
//! The entries live on the root — the bar renders them — and the free
//! functions ride its weak handle the way every app-wide surface does.

use std::borrow::Cow;

use diffslicer_core::observer::SplitEvent;
use gpui_kit::{AppContext, Context, WeakEntity};

use crate::{
    app::DiffslicerApp,
    entity,
    worker::{OpenProgress, ReviewProgress},
};

/// An activity the status bar can carry: one entry per activity, every
/// flow of it standing under the same entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Activity {
    /// The open pull-request list fetch.
    PullRequests,
    /// A language server's auto-download.
    LspDownloads,
    /// A pull request's own page fetch — its description, the two ends
    /// it stands between, and the conversation comments.
    Discussion,
    /// A conversation comment on its way to GitHub — the overview
    /// sheet's comment box's post.
    PostComment,
    /// A pull request's reviews fetch.
    Reviews,
    /// The head's check-runs fetch.
    Checks,
    /// A check's job-log fetch.
    CheckLogs,
    /// The base branch's fetch into the checkout.
    BaseFetch,
    /// A publish on its way to GitHub.
    Publish,
    /// A review's split.
    Split,
    /// A project open.
    OpenProject,
    /// A stage-all (`git add -A`).
    StageAll,
    /// A config save's rebuild.
    Reconfigure,
}

/// Store the operation and its arguments until render. A language change
/// can happen while the worker is waiting for a network or model response.
#[derive(Clone, Debug)]
pub enum Status {
    Label(&'static str),
    Opening(String),
    OpenPhase(OpenProgress),
    Downloading(String),
    Review(ReviewProgress),
}

impl Status {
    fn text(&self) -> Cow<'static, str> {
        match self {
            Self::Label(key) => tr!(key).into(),
            Self::Opening(folder) => tr!("project.opening", folder = folder).into(),
            Self::OpenPhase(phase) => match phase {
                OpenProgress::ReadingProject => tr!("project.reading").into(),
                OpenProgress::MaterializingWorktree => tr!("project.worktree").into(),
                OpenProgress::CleaningUpPreviousSession => tr!("project.cleaning").into(),
            },
            Self::Downloading(server) => tr!("download.busy", server = server).into(),
            Self::Review(progress) => progress_status_line(progress),
        }
    }
}

fn progress_status_line(progress: &ReviewProgress) -> Cow<'static, str> {
    match progress {
        ReviewProgress::ResolvingRefs => tr!("review.progress.resolving").into(),
        ReviewProgress::CheckingBase { branch } => tr!(
            "review.progress.checking_base",
            branch = branch,
            remote = diffslicer_core::git::GITHUB_REMOTE
        )
        .into(),
        ReviewProgress::FetchingPullHead { number } => {
            tr!("review.progress.fetching_pr", number = number).into()
        }
        ReviewProgress::EnsuringLanguageServers => tr!("review.progress.servers").into(),
        ReviewProgress::ComputingDiff => tr!("review.progress.computing").into(),
        ReviewProgress::CacheHit => tr!("review.progress.cached").into(),
        ReviewProgress::CacheMiss => tr!("review.progress.fresh").into(),
        ReviewProgress::UpdatingWorktree => tr!("review.progress.worktree").into(),
        ReviewProgress::Split(event) => split_status_line(event),
    }
}

fn split_status_line(event: &SplitEvent) -> Cow<'static, str> {
    match event {
        SplitEvent::UpdatingWorktree => tr!("review.progress.worktree").into(),
        SplitEvent::GettingDiff => tr!("review.progress.diff").into(),
        SplitEvent::ParsingDiff => tr!("review.progress.parsing").into(),
        SplitEvent::LSPServerStarted { server, .. } => {
            tr!("review.progress.started", server = server).into()
        }
        SplitEvent::LSPWaiting { server } => tr!("review.progress.waiting", server = server).into(),
        SplitEvent::GettingLSPReferences {
            processed, total, ..
        } => tr!(
            "review.progress.analyzing",
            processed = processed,
            total = total
        )
        .into(),
        SplitEvent::PromptingModel => tr!("review.progress.asking").into(),
        SplitEvent::SplitRejected { .. } => tr!("review.progress.revising").into(),
        SplitEvent::Completed => tr!("review.progress.done").into(),
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub activity: Activity,
    status: Status,
}

impl DiffslicerApp {
    pub(crate) fn busy_line(&self) -> Option<String> {
        (!self.busy.is_empty()).then(|| {
            self.busy
                .iter()
                .map(|entry| entry.status.text())
                .collect::<Vec<_>>()
                .join("  ·  ")
        })
    }

    /// The root updates its own entries directly to avoid re-entrancy.
    pub(crate) fn set_entry(
        &mut self,
        activity: Activity,
        status: Option<Status>,
        cx: &mut Context<Self>,
    ) {
        match status {
            Some(status) => match self
                .busy
                .iter_mut()
                .find(|entry| entry.activity == activity)
            {
                Some(entry) => entry.status = status,
                None => self.busy.push(Entry { activity, status }),
            },
            None => self.busy.retain(|entry| entry.activity != activity),
        }
        cx.notify();
    }
}

/// Show or update an activity through the root's weak handle.
pub fn acquire(
    root: Option<&WeakEntity<DiffslicerApp>>,
    activity: Activity,
    status: Status,
    cx: &mut impl AppContext,
) {
    entity::with_weak(root, cx, |app, cx| {
        app.set_entry(activity, Some(status), cx);
    });
}

/// Take an activity's entry down, through the root's weak handle —
/// whatever stands under it, however many flows share it. An entry
/// that does not stand is nothing to take down: clearing twice, or
/// clearing after another owner did, is simply nothing.
pub fn clear(
    root: Option<&WeakEntity<DiffslicerApp>>,
    activity: Activity,
    cx: &mut impl AppContext,
) {
    entity::with_weak(root, cx, |app, cx| app.set_entry(activity, None, cx));
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Entity, TestAppContext};

    /// The root the registry rides, stood without initialize — the
    /// registry touches nothing but the entries — its weak handle, and
    /// the window-bound test context the registry calls ride: they run
    /// outside any root update, the tripwire's footing.
    fn root_and_weak(
        cx: &mut TestAppContext,
    ) -> (
        Entity<DiffslicerApp>,
        WeakEntity<DiffslicerApp>,
        &mut gpui_kit::VisualTestContext,
    ) {
        cx.update(gpui_kit::init);
        let (app, cx) = cx.add_window_view(|window, cx| DiffslicerApp::new(None, window, cx));
        let weak = app.downgrade();
        (app, weak, cx)
    }

    #[gpui_kit::test]
    fn a_language_change_translates_pending_activities(cx: &mut TestAppContext) {
        if !crate::testutil::isolated_locale() {
            return;
        }
        let (app, weak, cx) = root_and_weak(cx);
        cx.update(|_, cx| {
            crate::i18n::apply("en-US", cx);
            acquire(
                Some(&weak),
                Activity::PullRequests,
                Status::Label("project.fetching"),
                cx,
            );
            acquire(
                Some(&weak),
                Activity::Split,
                Status::Review(ReviewProgress::Split(SplitEvent::PromptingModel)),
                cx,
            );
            assert_eq!(
                app.read(cx).busy_line().as_deref(),
                Some("Fetching pull requests…  ·  Asking the model…")
            );
        });
        cx.update(|_, cx| crate::i18n::apply("fr-CA", cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(
                app.read(cx).busy_line().as_deref(),
                Some("Chargement des demandes…  ·  En attente du modèle…")
            );
            acquire(
                Some(&weak),
                Activity::Split,
                Status::Review(ReviewProgress::FetchingPullHead { number: 42 }),
                cx,
            );
            assert_eq!(
                app.read(cx).busy[1].status.text(),
                "Chargement de la demande #42…"
            );
            crate::i18n::apply("en-US", cx);
            assert_eq!(
                app.read(cx).busy[1].status.text(),
                "Fetching pull request #42…"
            );
        });
    }

    /// The entry stands up for its word, and the clearing takes it down.
    #[gpui_kit::test]
    fn the_entry_stands_up_for_its_word(cx: &mut TestAppContext) {
        let (app, weak, cx) = root_and_weak(cx);
        cx.update(|_window, cx| {
            acquire(
                Some(&weak),
                Activity::PullRequests,
                Status::Label("project.fetching"),
                cx,
            );
            assert_eq!(app.read(cx).busy.len(), 1);
            assert_eq!(app.read(cx).busy[0].activity, Activity::PullRequests);
            assert_eq!(
                app.read(cx).busy[0].status.text(),
                "Fetching pull requests…"
            );
            clear(Some(&weak), Activity::PullRequests, cx);
            assert!(app.read(cx).busy.is_empty(), "the clearing took it down");
        });
    }

    /// Flows of one activity share the entry: the latest word rules the
    /// text, and one flow's clearing takes the shared entry down — the
    /// footing the bar has always ridden.
    #[gpui_kit::test]
    fn the_flows_of_one_activity_share_the_entry(cx: &mut TestAppContext) {
        let (app, weak, cx) = root_and_weak(cx);
        cx.update(|_window, cx| {
            acquire(
                Some(&weak),
                Activity::OpenProject,
                Status::Opening("one".into()),
                cx,
            );
            acquire(
                Some(&weak),
                Activity::OpenProject,
                Status::Opening("two".into()),
                cx,
            );
            assert_eq!(app.read(cx).busy.len(), 1, "one entry per activity");
            assert_eq!(
                app.read(cx).busy[0].status.text(),
                "Opening two…",
                "the latest word rules"
            );
            clear(Some(&weak), Activity::OpenProject, cx);
            assert!(app.read(cx).busy.is_empty());
        });
    }

    /// Activities stand side by side: each its own entry, each flow's
    /// business alone.
    #[gpui_kit::test]
    fn activities_stand_side_by_side(cx: &mut TestAppContext) {
        let (app, weak, cx) = root_and_weak(cx);
        cx.update(|_window, cx| {
            acquire(
                Some(&weak),
                Activity::Split,
                Status::Label("review.reviewing"),
                cx,
            );
            acquire(
                Some(&weak),
                Activity::StageAll,
                Status::Label("project.staging_changes"),
                cx,
            );
            assert_eq!(app.read(cx).busy.len(), 2);

            clear(Some(&weak), Activity::Split, cx);
            assert_eq!(app.read(cx).busy.len(), 1);
            assert_eq!(app.read(cx).busy[0].activity, Activity::StageAll);
        });
    }

    /// The latest word rules the standing entry: standing the same
    /// activity again replaces its text, and an activity cleared after
    /// it stood can stand again fresh.
    #[gpui_kit::test]
    fn the_latest_word_rules_the_entry(cx: &mut TestAppContext) {
        let (app, weak, cx) = root_and_weak(cx);
        cx.update(|_window, cx| {
            acquire(
                Some(&weak),
                Activity::Split,
                Status::Label("review.reviewing"),
                cx,
            );
            acquire(
                Some(&weak),
                Activity::Split,
                Status::Review(ReviewProgress::ComputingDiff),
                cx,
            );
            assert_eq!(app.read(cx).busy.len(), 1);
            assert_eq!(app.read(cx).busy[0].status.text(), "Computing the diff…");

            clear(Some(&weak), Activity::Split, cx);
            acquire(
                Some(&weak),
                Activity::Split,
                Status::Label("review.reviewing"),
                cx,
            );
            assert_eq!(app.read(cx).busy[0].status.text(), "Reviewing…");
        });
    }

    /// Clearing an activity that does not stand — and clearing with no
    /// root standing at all — is nothing: no panic, no entry, no
    /// failure. A flow's end settles its activity whatever stands.
    #[gpui_kit::test]
    fn clearing_nothing_is_nothing(cx: &mut TestAppContext) {
        let (app, weak, cx) = root_and_weak(cx);
        cx.update(|_window, cx| {
            clear(Some(&weak), Activity::Publish, cx);
            assert!(app.read(cx).busy.is_empty());

            let none: Option<WeakEntity<DiffslicerApp>> = None;
            acquire(
                none.as_ref(),
                Activity::Split,
                Status::Label("review.reviewing"),
                cx,
            );
            clear(none.as_ref(), Activity::Split, cx);
            assert!(app.read(cx).busy.is_empty());
        });
    }

    /// The bar's split line reads every split stage: the readiness wait
    /// names the server it waits for.
    #[test]
    fn the_split_stages_read_on_the_bar() {
        assert_eq!(
            split_status_line(&SplitEvent::UpdatingWorktree),
            "Updating the worktree…"
        );
        assert_eq!(
            split_status_line(&SplitEvent::GettingDiff),
            "Getting the diff…"
        );
        assert_eq!(
            split_status_line(&SplitEvent::ParsingDiff),
            "Parsing the diff…"
        );
        assert_eq!(
            split_status_line(&SplitEvent::LSPServerStarted {
                server: "rust-analyzer".to_owned(),
                root: std::path::PathBuf::default(),
            }),
            "rust-analyzer started"
        );
        assert_eq!(
            split_status_line(&SplitEvent::LSPWaiting {
                server: "rust-analyzer".to_owned(),
            }),
            "Waiting for rust-analyzer…",
            "the readiness wait names the server"
        );
        assert_eq!(
            split_status_line(&SplitEvent::GettingLSPReferences {
                current: "f.rs".to_owned(),
                processed: 3,
                total: 12,
            }),
            "Analyzing files 3/12"
        );
        assert_eq!(
            split_status_line(&SplitEvent::PromptingModel),
            "Asking the model…"
        );
        assert_eq!(
            split_status_line(&SplitEvent::SplitRejected {
                reason: "the hunks crossed".to_owned()
            }),
            "Revising the grouping…"
        );
        assert_eq!(split_status_line(&SplitEvent::Completed), "Done");
    }

    /// The worker's own phases read on the bar too — the network trips
    /// ahead of the split name what they wait for, and a split event
    /// riding through reports its stage verbatim.
    #[test]
    fn the_review_phases_read_on_the_bar() {
        assert_eq!(
            progress_status_line(&ReviewProgress::ResolvingRefs),
            "Resolving what to review…"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::CheckingBase {
                branch: "main".to_owned()
            }),
            "Checking base branch `main` against origin…",
            "the base check names the branch and the remote"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::FetchingPullHead { number: 42 }),
            "Fetching pull request #42…",
            "the head fetch names the pull request"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::EnsuringLanguageServers),
            "Checking language servers…"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::ComputingDiff),
            "Computing the diff…"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::CacheHit),
            "Serving the stored review…"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::CacheMiss),
            "No stored split for this diff — reviewing it fresh…"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::UpdatingWorktree),
            "Updating the worktree…"
        );
        assert_eq!(
            progress_status_line(&ReviewProgress::Split(SplitEvent::PromptingModel)),
            "Asking the model…",
            "the split's own stages ride through"
        );
    }
}
