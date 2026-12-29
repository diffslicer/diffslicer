//! The Gitea sign-in: a personal access token per instance, and
//! the token store. Gitea has no OAuth device flow diffslicer can
//! ride, so the user pastes a token the instance issued (Settings →
//! Gitea); the token is validated against `GET /user` before it
//! stands, then kept in its own file under the config directory —
//! one per instance host, beside the GitHub and GitLab token files,
//! never in the config file.
//!
//! The store shape mirrors [`crate::github_auth`]'s: atomic writes,
//! owner-only permissions on unix, a corrupt file reads as no
//! sign-in. A sign-in's `base_url` names the instance's API root
//! (`https://{host}/api/v1`); the worker collects every stored
//! instance to classify remotes on hosts that are not `gitea.com`.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use diffslicer_core::{
    DiffslicerResult,
    gitea::GiteaClient,
    provider::{Provider as _, ProviderKind},
};
use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Serialize as _;

/// The store files' prefix under the config directory — one file
/// per instance host (`gitea_token_git_example_com.json`).
const TOKEN_FILE_PREFIX: &str = "gitea_token_";

/// The stored Gitea sign-in for one instance: the token and the
/// API root it speaks to, plus the account's face as the API
/// reported it at validation. The secret's serialization is
/// explicit — secrecy blocks the derive on purpose, and this store
/// is the one place the credential leaves memory by design.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GiteaAuth {
    /// The API credential the pull-request list rides.
    #[serde(serialize_with = "serialize_secret")]
    pub access_token: SecretString,
    /// The instance's API root, e.g. `https://git.example.com/api/v1`.
    pub base_url: String,
    /// The signed-in account's login, as the API reported it.
    pub login: Option<String>,
    /// The signed-in account's avatar URL, when the API reported one.
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// One secret as its plaintext — the store file's shape; secrecy's
/// own derive guard is lifted here by design.
fn serialize_secret<S: serde::Serializer>(
    secret: &SecretString,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    secret.expose_secret().serialize(serializer)
}

/// The host an API root names (`https://git.example.com:8443/api/v1`
/// → `git.example.com:8443`), lowercased; `None` for a root with no
/// host part.
#[must_use]
pub fn host_of(base_url: &str) -> Option<String> {
    let rest = base_url
        .trim()
        .strip_prefix("http://")
        .or_else(|| base_url.trim().strip_prefix("https://"))
        .unwrap_or_else(|| base_url.trim());
    let host = rest.split('/').next()?.rsplit('@').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// The file stem for `host`: lowercased, every non-alphanumeric
/// character folded to `_`, so `git.example.com:8443` and
/// `git_example_com_8443` can never collide with another host.
fn host_key(host: &str) -> String {
    host.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .to_ascii_lowercase()
}

/// The config directory the token files stand under — `None`
/// where the platform offers none. The test build stands none, so
/// a test never reads or writes the machine's own sign-ins.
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

/// The store file for `host`, `None` where no config directory
/// stands.
#[must_use]
pub fn path_for_host(host: &str) -> Option<PathBuf> {
    config_dir().map(|dir| dir.join(format!("{TOKEN_FILE_PREFIX}{}.json", host_key(host))))
}

/// [`path_for_host`] under `dir` — the testable form.
#[must_use]
#[cfg(test)]
fn path_for_host_at(dir: &Path, host: &str) -> PathBuf {
    dir.join(format!("{TOKEN_FILE_PREFIX}{}.json", host_key(host)))
}

/// The stored sign-in for `host`, `None` when the file is missing,
/// unreadable, or does not parse — a corrupt store is a missing one.
#[must_use]
pub fn load_for_host(host: &str) -> Option<GiteaAuth> {
    load_at(path_for_host(host).as_deref())
}

/// [`load_for_host`] at `path` — `None` when no path stands.
#[must_use]
pub fn load_at(path: Option<&Path>) -> Option<GiteaAuth> {
    let raw = fs::read_to_string(path?).ok()?;
    serde_json::from_str::<GiteaAuth>(&raw).ok()
}

/// Every stored Gitea sign-in, in directory order — the worker's
/// instance list for classifying remotes. Unreadable or corrupt
/// files stand out silently.
#[must_use]
pub fn load_all() -> Vec<GiteaAuth> {
    let Some(dir) = config_dir() else {
        return Vec::new();
    };
    load_all_at(&dir)
}

/// [`load_all`] under `dir` — the testable form.
fn load_all_at(dir: &Path) -> Vec<GiteaAuth> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(TOKEN_FILE_PREFIX)
                        && name.to_ascii_lowercase().ends_with(".json")
                })
        })
        .filter_map(|path| load_at(Some(&path)))
        .collect()
}

/// The API roots of every stored Gitea sign-in — the instance list
/// [`diffslicer_core::provider::parse_remote_with_gitea_instances`]
/// classifies self-hosted remotes against.
#[must_use]
pub fn instance_base_urls() -> Vec<String> {
    load_all().into_iter().map(|auth| auth.base_url).collect()
}

/// Store `auth` over whatever stood for its instance. Best effort
/// by contract: a failure is logged, never raised.
pub fn store(auth: &GiteaAuth) {
    let Some(host) = host_of(&auth.base_url) else {
        tracing::warn!("the Gitea sign-in names no host — nothing stored");
        return;
    };
    store_at(path_for_host(&host).as_deref(), auth);
}

/// [`store`] at `path`: the directory is created, the write atomic
/// (a temp file renamed over the target), and on unix the file is
/// locked to its owner alone. A missing path keeps nothing.
pub fn store_at(path: Option<&Path>, auth: &GiteaAuth) {
    let Some(path) = path else {
        return;
    };
    let Some(dir) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        tracing::warn!("the Gitea token path has no parent directory");
        return;
    };
    if let Err(err) = fs::create_dir_all(dir) {
        tracing::warn!("the Gitea token directory could not be created: {err}");
        return;
    }
    let raw = match serde_json::to_string_pretty(auth) {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!("the Gitea sign-in could not be serialized: {err}");
            return;
        }
    };
    let mut tmp = match tempfile::NamedTempFile::new_in(dir) {
        Ok(tmp) => tmp,
        Err(err) => {
            tracing::warn!(
                "the Gitea token temp file could not be created in {}: {err}",
                dir.display()
            );
            return;
        }
    };
    if let Err(err) = tmp.write_all(raw.as_bytes()) {
        tracing::warn!("the Gitea token temp file could not be written: {err}");
        return;
    }
    #[cfg(unix)]
    lock_to_owner(tmp.path());
    if let Err(err) = fs::rename(tmp.path(), path) {
        tracing::warn!("the Gitea token file could not be replaced: {err}");
    }
}

/// Lock the file to its owner alone — unix only; elsewhere the store
/// rides the directory's own permissions.
#[cfg(unix)]
fn lock_to_owner(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        tracing::warn!("the Gitea token file's permissions could not be set: {err}");
    }
}

/// Forget the stored sign-in for `host`. Best effort — a failure is
/// logged, never raised.
pub fn clear_for_host(host: &str) {
    clear_at(path_for_host(host).as_deref());
}

/// [`clear_for_host`] at `path` — a missing file is already gone,
/// and a missing path keeps nothing.
pub fn clear_at(path: Option<&Path>) {
    let Some(path) = path else {
        return;
    };
    match fs::remove_file(path) {
        Ok(()) => tracing::info!("the Gitea sign-in is forgotten"),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => tracing::warn!("the Gitea token file could not be removed: {err}"),
    }
}

/// Start a sign-in attempt for `base_url` with `token`: the token
/// is validated on its own thread (the UI thread never blocks on
/// it), stored when it names an account, and the answer rides the
/// returned channel.
#[must_use]
pub fn start_sign_in(base_url: String, token: SecretString) -> UnboundedReceiver<GiteaSignIn> {
    let (tx, rx) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("diffslicer-gitea-signin".to_owned())
        .spawn(move || run_sign_in(&tx, &base_url, token))
        .expect("the Gitea sign-in thread spawns");
    rx
}

/// One sign-in attempt's answer.
pub type GiteaSignIn = Result<GiteaAuth, String>;

fn run_sign_in(tx: &UnboundedSender<GiteaSignIn>, base_url: &str, token: SecretString) {
    let Some(runtime) = sign_in_runtime() else {
        let _ = tx.unbounded_send(Err("the Gitea sign-in cannot start its runtime".to_owned()));
        return;
    };
    let event = match runtime.block_on(validate_sign_in(base_url, token)) {
        Ok(auth) => {
            store(&auth);
            Ok(auth)
        }
        Err(err) => Err(err.to_string()),
    };
    let _ = tx.unbounded_send(event);
}

/// Validate `token` against `base_url`: the account it names is
/// the sign-in's face. A token that cannot name its account is no
/// sign-in at all — the paste failed, the instance is wrong, or
/// the token lacks `read:user`.
async fn validate_sign_in(base_url: &str, token: SecretString) -> DiffslicerResult<GiteaAuth> {
    let client = GiteaClient::with_base_url(token.clone(), base_url)?;
    if client.kind() != ProviderKind::Gitea {
        return Err(diffslicer_core::DiffslicerError::Provider(
            "the Gitea client speaks for Gitea only".to_owned(),
        ));
    }
    let user = client.current_user().await?;
    Ok(GiteaAuth {
        access_token: token,
        base_url: base_url.trim_end_matches('/').to_owned(),
        login: (!user.login.trim().is_empty()).then_some(user.login.trim().to_owned()),
        avatar_url: user.avatar_url.filter(|url| !url.trim().is_empty()),
    })
}

/// A current-thread runtime for the sign-in thread.
fn sign_in_runtime() -> Option<tokio::runtime::Runtime> {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => Some(runtime),
        Err(err) => {
            tracing::error!("the Gitea sign-in cannot start its runtime: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(base_url: &str, login: Option<&str>) -> GiteaAuth {
        GiteaAuth {
            access_token: SecretString::from("gitea_test"),
            base_url: base_url.to_owned(),
            login: login.map(str::to_owned),
            avatar_url: None,
        }
    }

    #[test]
    fn a_stored_sign_in_comes_back_for_its_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = path_for_host_at(dir.path(), "git.example.com:8443");
        assert_eq!(
            path.file_name().unwrap().to_str(),
            Some("gitea_token_git_example_com_8443.json")
        );
        assert!(load_at(Some(&path)).is_none(), "nothing stands yet");

        store_at(
            Some(&path),
            &auth("https://git.example.com:8443/api/v1", Some("octo")),
        );

        let loaded = load_at(Some(&path)).expect("the sign-in loads");
        assert_eq!(loaded.access_token.expose_secret(), "gitea_test");
        assert_eq!(loaded.login.as_deref(), Some("octo"));
        // The instance scan finds exactly this one.
        let all = load_all_at(dir.path());
        assert_eq!(all.len(), 1);
        assert_eq!(
            host_of(&all[0].base_url).as_deref(),
            Some("git.example.com:8443")
        );
    }

    #[test]
    fn a_corrupt_store_is_a_missing_one_and_clearing_tolerates_absence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = path_for_host_at(dir.path(), "gitea.com");
        fs::write(&path, "not json at all").expect("writes");
        assert!(load_at(Some(&path)).is_none());
        store_at(Some(&path), &auth("https://gitea.com/api/v1", None));
        assert!(load_at(Some(&path)).is_some());
        clear_at(Some(&path));
        assert!(!path.exists());
        // A second clear, and a store without a path, are no-ops.
        clear_at(Some(&path));
        clear_at(None);
        store_at(None, &auth("https://gitea.com/api/v1", None));
    }

    #[test]
    fn host_of_reads_the_api_root() {
        assert_eq!(
            host_of("https://git.example.com/api/v1").as_deref(),
            Some("git.example.com")
        );
        assert_eq!(
            host_of("http://GIT.EXAMPLE.COM:3000/api/v1").as_deref(),
            Some("git.example.com:3000")
        );
        assert_eq!(host_of("/api/v1"), None);
    }
}
