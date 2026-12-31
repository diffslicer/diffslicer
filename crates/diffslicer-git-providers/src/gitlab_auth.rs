//! The GitLab sign-in: the OAuth device flow's driver and the
//! token store. The config file holds no credential — what the
//! flow issues stands in its own file under the config directory,
//! read back at every merge-request fetch.
//!
//! The flow itself lives in [`diffslicer_core::gitlab`]; this module
//! owns the shape around it: the thread the poll runs on (the UI
//! thread never blocks on it, and the review worker's queue stays
//! free), the events the Settings page drains off the channel, and
//! the on-disk store — access token, the refresh companion, the
//! expiry, and the login the page greets by.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use diffslicer_core::{
    DiffslicerResult,
    gitlab::{self, DeviceToken, GitlabClient},
    provider::Provider as _,
};
use futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Serialize as _;

/// The store file's name under the config directory — beside the
/// GitHub token file, deliberately not touching the config file.
#[cfg(any(test, not(feature = "test-support")))]
const TOKEN_FILE: &str = "gitlab_token.json";

/// How far ahead of the expiry a stale token refreshes: a fetch that
/// lands mid-expiry would fail where a moment's patience would have
/// saved it.
pub const REFRESH_MARGIN_SECS: i64 = 60;

/// One sign-in attempt's answers to the Settings page, riding the
/// channel the page drains.
#[derive(Debug)]
pub enum SignInEvent {
    /// GitLab issued the codes: the page shows the user code at the
    /// verification URI while the poll runs.
    Prompt {
        user_code: String,
        verification_uri: String,
    },
    /// The attempt ended — the stored sign-in, or the reason there is
    /// none.
    Finished(Result<GitlabAuth, String>),
}

/// The stored GitLab sign-in: what the device flow issued, as the
/// store file carries it. The secrets' serialization is explicit —
/// secrecy blocks the derive on purpose, and this store is the one
/// place the credential leaves memory by design (locked to the
/// owner on unix).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GitlabAuth {
    /// The API credential the merge-request list rides.
    #[serde(serialize_with = "serialize_secret")]
    pub access_token: SecretString,
    /// The companion the device flow rotates when the application
    /// issues one — `None` when it issues none, which never rotates
    /// one. `#[serde(default)]` stands a store written for a pasted
    /// token up without it.
    #[serde(default, serialize_with = "serialize_optional_secret")]
    pub refresh_token: Option<SecretString>,
    /// When the access token expires, in Unix seconds — `None` for a
    /// non-expiring token.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// The signed-in account's login, as the API reported it at
    /// sign-in — the Settings page greets by it.
    pub login: Option<String>,
    /// The signed-in account's avatar URL, as the API reported it at
    /// sign-in — the reviewer's avatar on every comment. `None` for a
    /// sign-in stored before the field existed, or an account without
    /// an avatar.
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// The API root this sign-in speaks to — `None` for the
    /// preconfigured `gitlab.com` instance (the device flow's only
    /// home); a self-hosted instance's root rides here, so a pasted
    /// personal access token knows which API it belongs to.
    /// `#[serde(default)]` stands stores written before the field
    /// existed up as the default instance's.
    #[serde(default)]
    pub base_url: Option<String>,
}

/// One secret as its plaintext — the store file's shape; secrecy's
/// own derive guard is lifted here by design.
fn serialize_secret<S: serde::Serializer>(
    secret: &SecretString,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    secret.expose_secret().serialize(serializer)
}

/// [`serialize_secret`] over the optional companion — `null` when no
/// companion stands. The `&Option` is serde's own contract: the
/// `serialize_with` attribute hands the field's reference over as it
/// stands.
#[allow(clippy::ref_option)]
fn serialize_optional_secret<S: serde::Serializer>(
    secret: &Option<SecretString>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match secret {
        Some(secret) => Some(secret.expose_secret()).serialize(serializer),
        None => None::<String>.serialize(serializer),
    }
}

impl GitlabAuth {
    /// Whether the access token has expired — or will within the
    /// refresh margin — at `now_unix`: the fetch refreshes ahead of
    /// the expiry rather than dying on it.
    #[must_use]
    pub fn needs_refresh(&self, now_unix: i64) -> bool {
        self.expires_at
            .is_some_and(|expires_at| now_unix + REFRESH_MARGIN_SECS >= expires_at)
    }

    /// The pair as the device flow issued it, the expiry computed
    /// from its lifetime and the account's face attached.
    fn from_token(
        token: DeviceToken,
        user: Option<diffslicer_core::provider::ProviderUser>,
    ) -> Self {
        let now_unix = unix_now();
        Self {
            access_token: token.access_token,
            refresh_token: token.refresh_token,
            expires_at: token
                .expires_in
                .map(|secs| now_unix + i64::try_from(secs).unwrap_or(i64::MAX)),
            login: user
                .as_ref()
                .map(|user| user.login.trim().to_owned())
                .filter(|login| !login.is_empty()),
            avatar_url: user.and_then(|user| user.avatar_url),
            // The device flow signs in only to gitlab.com.
            base_url: None,
        }
    }
}

/// The file stem for `host`: lowercased, every non-alphanumeric
/// character folded to `_`, so `gl.example.com:8443` and
/// `gl_example_com_8443` can never collide with another host.
#[cfg(all(not(test), not(feature = "test-support")))]
fn host_key(host: &str) -> String {
    host.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .to_ascii_lowercase()
}

/// The per-instance store file for `host` — `gitlab_token_<host>.json`
/// beside the default instance's `gitlab_token.json`. `None` where no
/// config directory stands (the test build stands none).
#[must_use]
#[cfg(all(not(test), not(feature = "test-support")))]
pub fn path_for_host(host: &str) -> Option<PathBuf> {
    dirs::config_dir().map(|dir| {
        dir.join("diffslicer")
            .join(format!("gitlab_token_{}.json", host_key(host)))
    })
}

/// The test build's stand-in: no store stands, so no sign-in is ever
/// read — the note on the real path carries the why.
#[must_use]
#[cfg(any(test, feature = "test-support"))]
pub const fn path_for_host(_host: &str) -> Option<PathBuf> {
    None
}

/// Whether `host` is the preconfigured instance's host.
#[must_use]
pub const fn is_default_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("gitlab.com")
}

/// The stored sign-in for `host` — the per-instance file, or the
/// default instance's legacy file for `gitlab.com`. `None` when
/// nothing readable stands.
#[must_use]
pub fn load_for_host(host: &str) -> Option<GitlabAuth> {
    if is_default_host(host)
        && let Some(auth) = load()
    {
        return Some(auth);
    }
    load_at(path_for_host(host).as_deref())
}

/// Store `auth` for `host` — the default instance's legacy file, or
/// the per-instance one.
pub fn store_for_host(host: &str, auth: &GitlabAuth) {
    if is_default_host(host) {
        store(auth);
    } else {
        store_at(path_for_host(host).as_deref(), auth);
    }
}

/// Forget the stored sign-in for `host`.
pub fn clear_for_host(host: &str) {
    if is_default_host(host) {
        clear();
    } else {
        clear_at(path_for_host(host).as_deref());
    }
}

/// The current Unix time in seconds — the store's expiry clock.
#[must_use]
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(i64::MIN, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

// ----------------------------------------------------------------------
// The store
// ----------------------------------------------------------------------

/// The store file: `gitlab_token.json` under the config directory —
/// `None` where the platform offers no config directory.
///
/// The test build stands no store: the machine's own sign-in is never
/// read, written, or cleared from a test. Every GitLab job fails at
/// the auth read — before any network — so no test spends the
/// developer's rate limits, whatever stands in the real config
/// directory.
#[must_use]
#[cfg(all(not(test), not(feature = "test-support")))]
pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("diffslicer").join(TOKEN_FILE))
}

/// The test build's stand-in: no store stands, so no sign-in is ever
/// read — the note on the real path carries the why.
#[must_use]
#[cfg(any(test, feature = "test-support"))]
pub const fn default_path() -> Option<PathBuf> {
    None
}

/// The stored sign-in, `None` when the file is missing, unreadable, or
/// does not parse — a corrupt store is a missing one: the user signs
/// in again.
#[must_use]
pub fn load() -> Option<GitlabAuth> {
    load_at(default_path().as_deref())
}

/// [`load`] at `path` — `None` when no path stands (the platform has
/// no config directory) or the file holds nothing readable.
#[must_use]
pub fn load_at(path: Option<&Path>) -> Option<GitlabAuth> {
    let raw = fs::read_to_string(path?).ok()?;
    serde_json::from_str::<GitlabAuth>(&raw).ok()
}

/// Store `auth`, replacing whatever stood. Best effort by contract: a
/// failure is logged, never raised — the sign-in stands in memory
/// either way.
pub fn store(auth: &GitlabAuth) {
    store_at(default_path().as_deref(), auth);
}

/// [`store`] at `path`: the directory is created, the write atomic (a
/// temp file renamed over the target — an interrupted write never
/// leaves a truncated credential behind), and on unix the file locked
/// to its owner alone. A missing path (no config directory) keeps
/// nothing.
pub fn store_at(path: Option<&Path>, auth: &GitlabAuth) {
    let Some(path) = path else {
        return;
    };
    let Some(dir) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        tracing::warn!("the GitLab token path has no parent directory");
        return;
    };
    if let Err(err) = fs::create_dir_all(dir) {
        tracing::warn!("the GitLab token directory could not be created: {err}",);
        return;
    }
    let raw = match serde_json::to_string_pretty(auth) {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!("the GitLab sign-in could not be serialized: {err}");
            return;
        }
    };
    let mut tmp = match tempfile::NamedTempFile::new_in(dir) {
        Ok(tmp) => tmp,
        Err(err) => {
            tracing::warn!(
                "the GitLab token temp file could not be created in {}: {err}",
                dir.display()
            );
            return;
        }
    };
    if let Err(err) = tmp.write_all(raw.as_bytes()) {
        tracing::warn!("the GitLab token temp file could not be written: {err}");
        return;
    }
    #[cfg(unix)]
    lock_to_owner(tmp.path());
    if let Err(err) = fs::rename(tmp.path(), path) {
        tracing::warn!("the GitLab token file could not be replaced: {err}");
    }
}

/// Lock the file to its owner alone — unix only; elsewhere the store
/// rides the directory's own permissions.
#[cfg(unix)]
fn lock_to_owner(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        tracing::warn!("the GitLab token file's permissions could not be set: {err}",);
    }
}

/// Forget the stored sign-in: the file goes. Best effort — a failure
/// is logged, never raised.
pub fn clear() {
    clear_at(default_path().as_deref());
}

/// [`clear`] at `path` — a missing file is already gone, and a missing
/// path keeps nothing.
pub fn clear_at(path: Option<&Path>) {
    let Some(path) = path else {
        return;
    };
    match fs::remove_file(path) {
        Ok(()) => tracing::info!("the GitLab sign-in is forgotten"),
        // A missing file is the common case: nothing ever stood.
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!("the GitLab token file could not be removed: {err}");
        }
    }
}

// ----------------------------------------------------------------------
// The sign-in driver
// ----------------------------------------------------------------------

/// Start a sign-in attempt: the device flow runs on its own thread —
/// the poll can run for the codes' whole lifetime and neither the UI
/// thread nor the review worker ever blocks on it — and its answers
/// ride the returned channel out to the page that started it. The
/// channel ends when the attempt does; a dropped receiver ends the
/// thread with it.
/// # Panics
///
/// Panics if the GitLab sign-in thread cannot spawn.
#[must_use]
pub fn start_sign_in() -> UnboundedReceiver<SignInEvent> {
    let (tx, rx) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("diffslicer-gitlab-signin".to_owned())
        .spawn(move || run_sign_in(&tx))
        .expect("the GitLab sign-in thread spawns");
    rx
}

/// The sign-in thread: run the flow on a small runtime of its own —
/// the poll sleeps between its asks — and hand the answer out. The
/// store stands before the page hears: a fetch that lands right after
/// the sign-in reads the new token.
fn run_sign_in(tx: &UnboundedSender<SignInEvent>) {
    let Some(runtime) = sign_in_runtime() else {
        let _ = tx.unbounded_send(SignInEvent::Finished(Err(
            "the GitLab sign-in cannot start its runtime".to_owned(),
        )));
        return;
    };
    let event = match runtime.block_on(sign_in(tx.clone())) {
        Ok(auth) => {
            store(&auth);
            SignInEvent::Finished(Ok(auth))
        }
        Err(err) => SignInEvent::Finished(Err(err.to_string())),
    };
    // A dropped receiver means the page went away mid-flight — the
    // attempt's answer has nowhere to land, and the thread is done.
    let _ = tx.unbounded_send(event);
}

/// The codes' request — the flow's first wire, and its door: with no
/// codes standing the browser never opens and the token never polls,
/// and the refusal rides the caller's `?` out as any failed flow's
/// would. The test build refuses it here: no test spends GitLab's
/// rate limits, and no test opens the developer's browser.
#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::unused_async)] // the refusal stands in for the real call's await
async fn request_codes() -> DiffslicerResult<gitlab::DeviceCode> {
    Err(diffslicer_core::DiffslicerError::Provider(
        "the test build refuses the GitLab sign-in — every wire stands behind the guard".to_owned(),
    ))
}

/// The real codes' request: GitLab's device endpoint, as the flow
/// asks it.
#[cfg(all(not(test), not(feature = "test-support")))]
async fn request_codes() -> DiffslicerResult<gitlab::DeviceCode> {
    gitlab::request_device_code(gitlab::DEFAULT_CLIENT_ID, gitlab::DEVICE_FLOW_SCOPE).await
}

/// The flow itself: request the codes, hand the prompt out, open the
/// browser, poll until the reviewer acts, and name the account the
/// token belongs to — best effort, a token that cannot name its
/// account is still a token.
async fn sign_in(tx: UnboundedSender<SignInEvent>) -> DiffslicerResult<GitlabAuth> {
    let code = request_codes().await?;
    // The prompt rides the channel before the browser opens: the page
    // shows the code even when the browser never lands.
    let _ = tx.unbounded_send(SignInEvent::Prompt {
        user_code: code.user_code.clone(),
        verification_uri: code.verification_uri.clone(),
    });
    // The complete URI pre-fills the code; the bare one stands behind
    // it when GitLab sends none.
    crate::github_auth::open_browser(
        code.verification_uri_complete
            .as_deref()
            .unwrap_or(&code.verification_uri),
    );
    let deadline = std::time::Instant::now() + code.expires_in;
    let token = gitlab::await_device_authorization(
        gitlab::DEFAULT_CLIENT_ID,
        &code.device_code,
        code.interval,
        deadline,
    )
    .await?;
    // Best-effort, like GitHub's: a token that cannot name its
    // account is still a token.
    let user = match GitlabClient::try_new(token.access_token.clone()) {
        Ok(client) => client.current_user().await.ok(),
        Err(_) => None,
    }
    .filter(|user| !user.login.is_empty());
    Ok(GitlabAuth::from_token(token, user))
}

/// A current-thread runtime with every driver for the sign-in thread —
/// the same shape the review worker builds, minus the worker's queue.
fn sign_in_runtime() -> Option<tokio::runtime::Runtime> {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => Some(runtime),
        Err(err) => {
            tracing::error!("the GitLab sign-in cannot start its runtime: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(login: Option<&str>) -> GitlabAuth {
        GitlabAuth {
            access_token: SecretString::from("glpat_test"),
            refresh_token: Some(SecretString::from("ref_test")),
            expires_at: Some(1000),
            login: login.map(str::to_owned),
            avatar_url: None,
            base_url: None,
        }
    }

    #[test]
    fn a_stored_sign_in_comes_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(TOKEN_FILE);
        assert!(
            load_at(Some(path.as_path())).is_none(),
            "nothing stands yet"
        );

        store_at(Some(path.as_path()), &auth(Some("alice")));

        let loaded = load_at(Some(path.as_path())).expect("the sign-in loads");
        assert_eq!(loaded.access_token.expose_secret(), "glpat_test");
        assert_eq!(
            loaded
                .refresh_token
                .as_ref()
                .map(SecretString::expose_secret),
            Some("ref_test")
        );
        assert_eq!(loaded.expires_at, Some(1000));
        assert_eq!(loaded.login.as_deref(), Some("alice"));
        // One file per store: the token stands under its own name.
        assert!(path.exists());
    }

    #[test]
    fn a_corrupt_store_is_a_missing_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(TOKEN_FILE);
        fs::write(&path, "not json at all").expect("writes");
        assert!(load_at(Some(path.as_path())).is_none());
        // A store over the corrupt file stands again.
        store_at(Some(path.as_path()), &auth(None));
        assert!(load_at(Some(path.as_path())).is_some());
    }

    #[test]
    fn clearing_removes_the_file_and_tolerates_its_absence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(TOKEN_FILE);
        store_at(Some(path.as_path()), &auth(None));
        clear_at(Some(path.as_path()));
        assert!(!path.exists());
        // A second clear: the file is already gone — a missing file
        // is the common case: nothing ever stood.
        clear_at(Some(path.as_path()));
        // No path at all: a no-op that does not panic.
        clear_at(None);
        // Neither does a store without a path.
        store_at(None, &auth(None));
    }

    #[test]
    fn the_expiry_checks_the_refresh_margin() {
        let expiring = auth(None);
        // Well ahead of the expiry: no refresh.
        assert!(!expiring.needs_refresh(1000 - REFRESH_MARGIN_SECS - 1));
        // Within the margin: refresh ahead of the expiry.
        assert!(expiring.needs_refresh(1000 - REFRESH_MARGIN_SECS));
        // Past it: stale beyond argument.
        assert!(expiring.needs_refresh(2000));
        // A non-expiring token never refreshes.
        let endless = GitlabAuth {
            expires_at: None,
            ..auth(None)
        };
        assert!(!endless.needs_refresh(i64::MAX));
    }

    #[test]
    fn the_token_pair_computes_its_expiry() {
        let now = unix_now();
        let stored = GitlabAuth::from_token(
            DeviceToken {
                access_token: SecretString::from("tok_short"),
                refresh_token: Some(SecretString::from("ref_long")),
                expires_in: Some(7200),
            },
            Some(diffslicer_core::provider::ProviderUser {
                login: "alice".to_owned(),
                avatar_url: Some("https://example.com/a.png".to_owned()),
            }),
        );
        assert_eq!(stored.access_token.expose_secret(), "tok_short");
        assert_eq!(
            stored
                .refresh_token
                .as_ref()
                .map(SecretString::expose_secret),
            Some("ref_long")
        );
        let expires_at = stored.expires_at.expect("an expiry");
        assert!(expires_at >= now + 7200, "the lifetime stands ahead");
        // The account's face rides along: the login and the avatar.
        assert_eq!(stored.login.as_deref(), Some("alice"));
        assert_eq!(
            stored.avatar_url.as_deref(),
            Some("https://example.com/a.png")
        );
        // A token that cannot name its account carries no face at all.
        let endless = GitlabAuth::from_token(
            DeviceToken {
                access_token: SecretString::from("tok_endless"),
                refresh_token: None,
                expires_in: None,
            },
            None,
        );
        assert_eq!(endless.expires_at, None);
        assert_eq!(endless.login, None);
        assert_eq!(endless.avatar_url, None);
    }

    #[test]
    fn a_store_written_before_the_refresh_fields_reads_back() {
        // The refresh fields joined the store additively: a file
        // written for a pasted token — no such keys — reads back
        // with none standing in.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(TOKEN_FILE);
        fs::write(&path, r#"{"access_token":"glpat_old","login":"alice"}"#).expect("writes");
        let loaded = load_at(Some(path.as_path())).expect("the old store loads");
        assert_eq!(loaded.login.as_deref(), Some("alice"));
        assert!(loaded.refresh_token.is_none());
        assert_eq!(loaded.expires_at, None);
        assert_eq!(loaded.avatar_url, None);
    }
}
