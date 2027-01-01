//! Shared fixtures for the tests: throwaway git repositories, built with
//! the machine's own gitconfig kept out of the way — the fixtures must
//! behave the same on every machine the suite runs on.

use std::path::Path;
use std::process::Command;

const LOCALE_TEST: &str = "DIFFSLICER_LOCALE_TEST";

/// rust-i18n's locale is process-wide. Run only the switching test in a
/// child so parallel tests can keep reading and applying the real catalog.
pub fn isolated_locale() -> bool {
    if std::env::var_os(LOCALE_TEST).is_some() {
        return true;
    }
    let thread = std::thread::current();
    let name = thread.name().expect("test name");
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", name])
        .env(LOCALE_TEST, "1")
        .output()
        .expect("run locale test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

/// The fixture must not mask missing translations or metadata in shipped catalogs.
pub fn locale_fixture() -> rust_i18n::SimpleBackend {
    let mut backend = rust_i18n::SimpleBackend::new();
    if std::env::var_os(LOCALE_TEST).is_some() {
        let mut add =
            |tag: &'static str, name: &'static str, entries: &[(&'static str, &'static str)]| {
                backend.add_translations(
                    tag.into(),
                    [("id", tag), ("name", name)]
                        .into_iter()
                        .chain(entries.iter().copied())
                        .map(|(key, value)| (key.into(), value.into()))
                        .collect(),
                );
            };
        add(
            "fr-CA",
            "Français (Canada)",
            &[
                ("project.staged", "modifications indexées"),
                ("project.fetching", "Chargement des demandes…"),
                ("review.patch.non_code", "Hors code"),
                ("review.patch.unassigned", "Sans groupe"),
                ("review.progress.asking", "En attente du modèle…"),
                (
                    "review.progress.fetching_pr",
                    "Chargement de la demande #%{number}…",
                ),
            ],
        );
        add(
            "ru-RU",
            "Русский",
            &[
                ("common.files_one", "%{count} файл"),
                ("common.files_few", "%{count} файла"),
                ("common.files_many", "%{count} файлов"),
                ("threads.count_other", "Комментариев: %{count}"),
            ],
        );
        add(
            "ar-EG",
            "العربية",
            &[
                ("common.files_zero", "zero"),
                ("common.files_one", "one"),
                ("common.files_two", "two"),
                ("common.files_few", "few"),
                ("common.files_many", "many"),
                ("common.files_other", "other"),
            ],
        );
    }
    backend
}

/// A git invocation for test setup: identity env set, and the
/// machine's global/system gitconfig kept out (it can inject e.g.
/// `commit.gpgsign`), failure panics with git's stderr.
pub fn run_git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "diffslicer")
        .env("GIT_AUTHOR_EMAIL", "diffslicer@example.com")
        .env("GIT_COMMITTER_NAME", "diffslicer")
        .env("GIT_COMMITTER_EMAIL", "diffslicer@example.com")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Build a throwaway repository with a `feature` branch off `main`.
pub fn repo_with_branches() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    run_git(repo, &["init", "--initial-branch=main", "."]);
    run_git(repo, &["commit", "--allow-empty", "-m", "initial"]);
    run_git(repo, &["branch", "feature"]);
    dir
}

/// Switch the main workspace's branch with raw git — fixtures may;
/// the app never does.
pub fn raw_checkout(repo: &Path, branch: &str) {
    run_git(repo, &["checkout", "-q", branch]);
}

/// The commit HEAD names.
pub fn head(repo: &Path) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git rev-parse HEAD failed");
    String::from_utf8(out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}
