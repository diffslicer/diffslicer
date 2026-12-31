//! Git-provider instances and per-repository provider selection.
//!
//! The three public forges are preconfigured
//! ([`ProviderInstance::default_instances`]): `github.com` and
//! `gitlab.com` sign in through their OAuth device flows, `gitea.com`
//! with a pasted token. Every other instance — a GitHub Enterprise
//! host, a self-hosted GitLab, a self-hosted Gitea — is one the user
//! adds in Settings (a display name, a web URL, a personal access
//! token); custom instances are non-secret and stand in
//! `providers.json` under the config directory, beside the token
//! stores that hold their credentials.
//!
//! Which instance a repository uses is a per-repository setting,
//! held in `repo-providers.json`, keyed by the repository root:
//!
//! * [`RepoProviderSelection::Auto`] (no entry) — auto-detect: only
//!   the preconfigured GitHub and GitLab instances classify. A Gitea
//!   or Enterprise remote stays provider-less until named.
//! * [`RepoProviderSelection::Instance`] — exactly that instance:
//!   the remote classifies only against it.
//! * [`RepoProviderSelection::Disabled`] — no provider integration
//!   at all, whatever the remote names.
//!
//! Every provider read resolves through [`resolve`], so the
//! selection governs the pull-request list, the review fetches, and
//! the publishes alike.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use diffslicer_core::{
    DiffslicerResult,
    provider::{ProviderInstance, ProviderKind, RepoRef, parse_remote_with_instances},
};
#[cfg(not(test))]
use diffslicer_core::{
    gitea::GiteaClient, github::GithubClient, gitlab::GitlabClient, provider::Provider as _,
};
use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use secrecy::SecretString;

use crate::{gitea_auth, github_auth, gitlab_auth};

/// The custom instances' registry file, under the config directory.
const PROVIDERS_FILE: &str = "providers.json";
/// The per-repository selections' file, under the config directory.
const REPO_PROVIDERS_FILE: &str = "repo-providers.json";

/// Which git provider a repository uses — the per-repository
/// setting, tri-state by design: auto-detect, one named instance,
/// or none at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoProviderSelection {
    /// Auto-detect: the preconfigured GitHub and GitLab instances
    /// only. The default — no entry stands for the repository.
    Auto,
    /// Exactly this instance (by [`ProviderInstance::id`]).
    Instance(String),
    /// The provider integration is disabled for this repository.
    Disabled,
}

impl RepoProviderSelection {
    /// The selection's label in the per-repo selector: the instance's
    /// name when one stands, else the mode's own word.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Auto => "Auto-detect".to_owned(),
            Self::Disabled => "Disabled".to_owned(),
            Self::Instance(id) => {
                instance_by_id(id).map_or_else(|| id.clone(), |instance| instance.name)
            }
        }
    }
}

// ---------------------------------------------------------------------
// The instance registry
// ---------------------------------------------------------------------

/// The config directory the registry and selections stand under —
/// `None` where the platform offers none. The test build stands
/// none, so a test never reads or writes the machine's own stores.
#[must_use]
#[cfg(not(test))]
fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("diffslicer"))
}

#[must_use]
#[cfg(test)]
const fn config_dir() -> Option<PathBuf> {
    None
}

/// Every instance the desktop knows: the user's custom ones first
/// (a user-named instance of a public host stands over the
/// preconfigured one), then the preconfigured three, deduplicated
/// by host.
#[must_use]
pub fn all_instances() -> Vec<ProviderInstance> {
    let mut all = load_custom();
    for instance in ProviderInstance::default_instances() {
        if !all.iter().any(|known| known.matches_host(&instance.host)) {
            all.push(instance);
        }
    }
    all
}

/// The custom instances the user added, in registry order — empty
/// when no registry stands or it does not read.
#[must_use]
pub fn load_custom() -> Vec<ProviderInstance> {
    let Some(dir) = config_dir() else {
        return Vec::new();
    };
    load_custom_at(&dir.join(PROVIDERS_FILE))
}

/// [`load_custom`] at `path` — the testable form.
#[must_use]
fn load_custom_at(path: &Path) -> Vec<ProviderInstance> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Persist the custom instances as `path`'s whole contents, replacing
/// whatever stood. Best effort: a failure is logged, never raised.
pub fn save_custom(instances: &[ProviderInstance]) {
    let Some(dir) = config_dir() else {
        return;
    };
    save_custom_at(&dir.join(PROVIDERS_FILE), instances);
}

/// [`save_custom`] at `path` — the testable form.
fn save_custom_at(path: &Path, instances: &[ProviderInstance]) {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        && let Err(err) = fs::create_dir_all(parent)
    {
        tracing::warn!("the providers directory could not be created: {err}");
        return;
    }
    match serde_json::to_string_pretty(instances) {
        Ok(raw) => {
            if let Err(err) = fs::write(path, raw) {
                tracing::warn!("the providers registry could not be written: {err}");
            }
        }
        Err(err) => tracing::warn!("the providers registry could not be serialized: {err}"),
    }
}

/// The instance `id` names, from the custom registry and the
/// preconfigured three; `None` for an id nothing stands for.
#[must_use]
pub fn instance_by_id(id: &str) -> Option<ProviderInstance> {
    all_instances()
        .into_iter()
        .find(|instance| instance.id == id)
}

/// Whether `instance` is one of the three preconfigured ones.
#[must_use]
pub fn is_preconfigured(instance: &ProviderInstance) -> bool {
    ProviderInstance::default_instances()
        .iter()
        .any(|default| default.id == instance.id)
}

// ---------------------------------------------------------------------
// Per-repository selection
// ---------------------------------------------------------------------

/// The repository's provider selection. No entry stands for Auto.
#[must_use]
pub fn selection(repo: &Path) -> RepoProviderSelection {
    let Some(dir) = config_dir() else {
        return RepoProviderSelection::Auto;
    };
    selection_at(&dir.join(REPO_PROVIDERS_FILE), repo)
}

/// [`selection`] at `path` — the testable form. An entry holding
/// `Some(id)` names that instance; an entry holding `None` is the
/// explicit disable; no entry is auto-detection.
#[must_use]
fn selection_at(path: &Path, repo: &Path) -> RepoProviderSelection {
    let Some(entries) = load_selections_at(path) else {
        return RepoProviderSelection::Auto;
    };
    match entries.get(&repo_key(repo)) {
        None => RepoProviderSelection::Auto,
        Some(Some(id)) => RepoProviderSelection::Instance(id.clone()),
        Some(None) => RepoProviderSelection::Disabled,
    }
}

/// Set `repo`'s provider selection: Auto clears the entry, an
/// instance names it, Disabled records the explicit `None`. Best
/// effort: a failure is logged, never raised.
pub fn set_selection(repo: &Path, selection: RepoProviderSelection) {
    let Some(dir) = config_dir() else {
        return;
    };
    set_selection_at(&dir.join(REPO_PROVIDERS_FILE), repo, selection);
}

/// [`set_selection`] at `path` — the testable form.
fn set_selection_at(path: &Path, repo: &Path, selection: RepoProviderSelection) {
    let mut entries = load_selections_at(path).unwrap_or_default();
    match selection {
        RepoProviderSelection::Auto => {
            entries.remove(&repo_key(repo));
        }
        RepoProviderSelection::Instance(id) => {
            entries.insert(repo_key(repo), Some(id));
        }
        RepoProviderSelection::Disabled => {
            entries.insert(repo_key(repo), None);
        }
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        && let Err(err) = fs::create_dir_all(parent)
    {
        tracing::warn!("the repo-providers directory could not be created: {err}");
        return;
    }
    match serde_json::to_string_pretty(&entries) {
        Ok(raw) => {
            if let Err(err) = fs::write(path, raw) {
                tracing::warn!("the repo-providers file could not be written: {err}");
            }
        }
        Err(err) => tracing::warn!("the repo-providers file could not be serialized: {err}"),
    }
}

/// The file's map: repository root as spelled → `Some(instance id)`
/// or the explicit disable's `None`. An absent key is auto-detection.
type SelectionMap = HashMap<String, Option<String>>;

/// The map at `path`, `None` when the file is missing or unreadable.
fn load_selections_at(path: &Path) -> Option<SelectionMap> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

/// The map's key for `repo`: its path as spelled, the same spelling
/// every caller reads the repository root in.
fn repo_key(repo: &Path) -> String {
    repo.display().to_string()
}

// ---------------------------------------------------------------------
// Remote resolution
// ---------------------------------------------------------------------

/// The repository's forge remote, resolved through its provider
/// selection: the `origin` URL classified against the instances the
/// selection allows. `None` when the selection disables the
/// integration, the remote names no allowed instance, or there is
/// no `origin` at all.
#[must_use]
pub fn resolve(repo: &Path) -> Option<RepoRef> {
    diffslicer_core::git::remote_url(repo, diffslicer_core::git::GITHUB_REMOTE)
        .as_deref()
        .and_then(|url| resolve_remote(repo, url))
}

/// [`resolve`] from a remote `url` directly — the testable form,
/// and the one callers holding the URL already use.
#[must_use]
pub fn resolve_remote(repo: &Path, url: &str) -> Option<RepoRef> {
    resolve_remote_with_selection(repo, url, selection(repo))
}

/// [`resolve_remote`] under an explicit `selection` — the testable
/// seam for the Instance and Disabled paths, which the real store
/// (absent in tests) cannot stand.
#[must_use]
fn resolve_remote_with_selection(
    _repo: &Path,
    url: &str,
    selection: RepoProviderSelection,
) -> Option<RepoRef> {
    match selection {
        RepoProviderSelection::Disabled => None,
        RepoProviderSelection::Instance(id) => {
            // Exactly this instance: a remote on another host (or an
            // instance that no longer stands) classifies as nothing.
            let instance = instance_by_id(&id)?;
            parse_remote_with_instances(url, std::slice::from_ref(&instance))
        }
        RepoProviderSelection::Auto => {
            // Auto-detection stands on the preconfigured GitHub and
            // GitLab only: Gitea and the custom instances wait for
            // an explicit per-repo naming.
            let auto: Vec<ProviderInstance> = ProviderInstance::default_instances()
                .into_iter()
                .filter(|instance| {
                    matches!(instance.kind, ProviderKind::Github | ProviderKind::Gitlab)
                })
                .collect();
            parse_remote_with_instances(url, &auto)
        }
    }
}

// ---------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------

/// The signed-in account's login for `instance`, when a credential
/// stands for its host — the Settings list's greeting.
#[must_use]
pub fn credential_login(instance: &ProviderInstance) -> Option<String> {
    match instance.kind {
        ProviderKind::Github => {
            github_auth::load_for_host(&instance.host).and_then(|auth| auth.login)
        }
        ProviderKind::Gitlab => {
            gitlab_auth::load_for_host(&instance.host).and_then(|auth| auth.login)
        }
        ProviderKind::Gitea => {
            gitea_auth::load_for_host(&instance.host).and_then(|auth| auth.login)
        }
    }
}

/// Forget the credential for `instance` — the instance definition
/// stands; only the sign-in goes.
pub fn clear_credential(instance: &ProviderInstance) {
    match instance.kind {
        ProviderKind::Github => github_auth::clear_for_host(&instance.host),
        ProviderKind::Gitlab => gitlab_auth::clear_for_host(&instance.host),
        ProviderKind::Gitea => gitea_auth::clear_for_host(&instance.host),
    }
}

/// A token sign-in's answer: the instance, and the account the
/// token named.
#[derive(Debug, Clone)]
pub struct TokenSignIn {
    pub instance: ProviderInstance,
    pub login: Option<String>,
    pub avatar_url: Option<String>,
}

/// Start a token sign-in for `instance`: the pasted token is
/// validated against the instance's API on its own thread, stored
/// when it names an account, and the answer rides the channel.
/// The instance definition is the caller's to persist — a token
/// that fails validation adds nothing.
#[must_use]
pub fn start_token_sign_in(
    instance: ProviderInstance,
    token: SecretString,
) -> UnboundedReceiver<Result<TokenSignIn, String>> {
    let (tx, rx) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("diffslicer-provider-signin".to_owned())
        .spawn(move || run_token_sign_in(&tx, &instance, &token))
        .expect("the provider sign-in thread spawns");
    rx
}

fn run_token_sign_in(
    tx: &UnboundedSender<Result<TokenSignIn, String>>,
    instance: &ProviderInstance,
    token: &SecretString,
) {
    let Some(runtime) = sign_in_runtime() else {
        let _ = tx.unbounded_send(Err(
            "the provider sign-in cannot start its runtime".to_owned()
        ));
        return;
    };
    let event = match runtime.block_on(validate_sign_in(instance, token)) {
        Ok(sign_in) => {
            store_token_sign_in(instance, token, &sign_in);
            Ok(sign_in)
        }
        Err(err) => Err(err.to_string()),
    };
    let _ = tx.unbounded_send(event);
}

/// Validate `token` against `instance`'s API: the account it names
/// is the sign-in's face. A token that cannot name its account is
/// no sign-in at all — the paste failed, the instance is wrong, or
/// the token lacks the read scope.
#[cfg(not(test))]
async fn validate_sign_in(
    instance: &ProviderInstance,
    token: &SecretString,
) -> DiffslicerResult<TokenSignIn> {
    let user = match instance.kind {
        ProviderKind::Github => {
            GithubClient::with_api_base(token.clone(), &instance.api_base())?
                .current_user()
                .await?
        }
        ProviderKind::Gitlab => {
            GitlabClient::with_base_url(token.clone(), &instance.api_base())?
                .current_user()
                .await?
        }
        ProviderKind::Gitea => {
            GiteaClient::with_base_url(token.clone(), &instance.api_base())?
                .current_user()
                .await?
        }
    };
    Ok(TokenSignIn {
        instance: instance.clone(),
        login: (!user.login.trim().is_empty()).then(|| user.login.trim().to_owned()),
        avatar_url: user.avatar_url.filter(|url| !url.trim().is_empty()),
    })
}

/// The test build refuses the wire: no test spends a forge's rate
/// limits, and no test signs in with the developer's token.
#[cfg(test)]
#[allow(clippy::unused_async)] // the refusal stands in for the real call's await
async fn validate_sign_in(
    _instance: &ProviderInstance,
    _token: &SecretString,
) -> DiffslicerResult<TokenSignIn> {
    Err(diffslicer_core::DiffslicerError::Provider(
        "the test build refuses provider sign-ins — every wire stands behind the guard".to_owned(),
    ))
}

/// Store a validated token for `instance` in the kind's per-host
/// store. The default instances keep their legacy file (`None`
/// base URL); custom instances carry their API root.
fn store_token_sign_in(instance: &ProviderInstance, token: &SecretString, sign_in: &TokenSignIn) {
    let api_base = instance.api_base();
    let base_url = if is_preconfigured(instance) {
        None
    } else {
        Some(api_base.clone())
    };
    match instance.kind {
        ProviderKind::Github => github_auth::store_for_host(
            &instance.host,
            &github_auth::GithubAuth {
                access_token: token.clone(),
                refresh_token: None,
                expires_at: None,
                login: sign_in.login.clone(),
                avatar_url: sign_in.avatar_url.clone(),
                base_url,
            },
        ),
        ProviderKind::Gitlab => gitlab_auth::store_for_host(
            &instance.host,
            &gitlab_auth::GitlabAuth {
                access_token: token.clone(),
                refresh_token: None,
                expires_at: None,
                login: sign_in.login.clone(),
                avatar_url: sign_in.avatar_url.clone(),
                base_url,
            },
        ),
        ProviderKind::Gitea => gitea_auth::store(&gitea_auth::GiteaAuth {
            access_token: token.clone(),
            base_url: api_base,
            login: sign_in.login.clone(),
            avatar_url: sign_in.avatar_url.clone(),
        }),
    }
}

/// A current-thread runtime for the sign-in thread.
fn sign_in_runtime() -> Option<tokio::runtime::Runtime> {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => Some(runtime),
        Err(err) => {
            tracing::error!("the provider sign-in cannot start its runtime: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn instance(kind: ProviderKind, name: &str, url: &str) -> ProviderInstance {
        ProviderInstance::from_web_url(kind, name, url).expect("the instance")
    }

    #[test]
    fn the_registry_round_trips_custom_instances() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(PROVIDERS_FILE);
        assert!(load_custom_at(&path).is_empty(), "nothing stands yet");
        let instances = vec![
            instance(ProviderKind::Github, "EE", "https://gh.example.com"),
            instance(
                ProviderKind::Gitea,
                "Self-hosted",
                "https://git.example.com:8443",
            ),
        ];
        save_custom_at(&path, &instances);
        assert_eq!(load_custom_at(&path), instances);
    }

    #[test]
    fn selections_distinguish_auto_instance_and_disabled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(REPO_PROVIDERS_FILE);
        let repo = PathBuf::from("/repo/one");
        assert_eq!(selection_at(&path, &repo), RepoProviderSelection::Auto);

        set_selection_at(
            &path,
            &repo,
            RepoProviderSelection::Instance("custom-gh".to_owned()),
        );
        assert_eq!(
            selection_at(&path, &repo),
            RepoProviderSelection::Instance("custom-gh".to_owned())
        );

        set_selection_at(&path, &repo, RepoProviderSelection::Disabled);
        assert_eq!(selection_at(&path, &repo), RepoProviderSelection::Disabled);

        // Auto clears the entry: the repository is undetermined again.
        set_selection_at(&path, &repo, RepoProviderSelection::Auto);
        assert_eq!(selection_at(&path, &repo), RepoProviderSelection::Auto);
    }

    #[test]
    fn auto_detects_only_the_preconfigured_github_and_gitlab() {
        // Selection reads the real store (the test build stands
        // none), so every repo reads Auto here — exactly the
        // auto-detection rule under test.
        let repo = PathBuf::from("/repo/auto");
        assert!(resolve_remote(&repo, "git@github.com:owner/repo.git").is_some());
        assert!(resolve_remote(&repo, "git@gitlab.com:group/repo.git").is_some());
        assert_eq!(resolve_remote(&repo, "git@gitea.com:owner/repo.git"), None);
        assert_eq!(
            resolve_remote(&repo, "git@gh.example.com:owner/repo.git"),
            None
        );
    }

    #[test]
    fn a_disabled_selection_resolves_nothing() {
        let repo = PathBuf::from("/repo/disabled");
        for url in [
            "git@github.com:owner/repo.git",
            "git@gitlab.com:group/repo.git",
            "git@gitea.com:owner/repo.git",
        ] {
            assert_eq!(
                resolve_remote_with_selection(&repo, url, RepoProviderSelection::Disabled),
                None,
                "{url} stays provider-less while disabled"
            );
        }
    }

    #[test]
    fn an_unknown_instance_selection_resolves_nothing() {
        // A selection naming an instance that no longer stands
        // (removed in Settings) classifies as nothing — never a
        // guess at another forge.
        let repo = PathBuf::from("/repo/dangling");
        assert_eq!(
            resolve_remote_with_selection(
                &repo,
                "git@github.com:owner/repo.git",
                RepoProviderSelection::Instance("custom-gone".to_owned()),
            ),
            None
        );
    }
}
