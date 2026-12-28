//! The Muse (`codex exec`), signed in with a `ChatGPT`
//! subscription: no API key, base URL, or API credits. Every call
//! spawns a fresh `codex exec`, which owns the sign-in, the model
//! routing, and the token refresh — diffslicer never touches the API
//! itself. The `--output-schema` constrains the final message to the
//! [`GroupResponse`](crate::llm::types::GroupResponse) shape, written
//! to a file for parsing.

use std::process::Stdio;

use rig::message::Message;
use tokio::{io::AsyncWriteExt as _, process::Command};

use super::{Provider, grouping_from_json, render_transcript};
use crate::{
    config::CodexConfig,
    error::{DiffslicerError, DiffslicerResult},
    llm::types::GroupResponse,
};

#[derive(Clone)]
pub struct CodexProvider {
    cmd: Vec<String>,
    model: String,
    reasoning: rig::completion::Effort,
    profile: Option<String>,
}

impl CodexProvider {
    pub fn new(config: &CodexConfig) -> Self {
        Self {
            cmd: config.cmd.clone(),
            model: config.model.clone(),
            reasoning: config.reasoning,
            // An empty profile is no profile: codex without `-p`
            // falls back to the base `$CODEX_HOME/config.toml`.
            profile: config.profile.clone().filter(|profile| !profile.is_empty()),
        }
    }
}

impl Provider for CodexProvider {
    async fn group_hunks(
        &self,
        msg: &Message,
        messages: &mut Vec<Message>,
    ) -> DiffslicerResult<GroupResponse> {
        let dir = tempfile::tempdir().map_err(|err| {
            DiffslicerError::Codex(format!(
                "cannot create a temporary directory for codex: {err}"
            ))
        })?;
        let schema_path = dir.path().join("schema.json");
        let schema =
            serde_json::to_string(&schemars::schema_for!(GroupResponse)).map_err(|err| {
                DiffslicerError::Codex(format!("cannot build the grouping schema: {err}"))
            })?;
        std::fs::write(&schema_path, schema).map_err(|err| {
            DiffslicerError::Codex(format!("cannot write the grouping schema: {err}"))
        })?;
        let output_path = dir.path().join("grouping.json");

        let mut cmd = codex_command(&self.cmd);
        if let Some(profile) = &self.profile {
            cmd.arg("-p").arg(profile);
        }
        // `codex exec` is non-interactive: an on-request approval
        // policy would reject every tool call it receives. Never ask —
        // the read-only sandbox still bounds what a call can do.
        cmd.arg("-c").arg("approval_policy=\"never\"");
        cmd.arg("exec")
            .args([
                "--ephemeral",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--color",
                "never",
                "--effort",
                codex_effort(self.reasoning),
                "--output-schema",
            ])
            .arg(&schema_path)
            .arg("-o")
            .arg(&output_path);
        if !self.model.is_empty() {
            cmd.arg("-m").arg(&self.model);
        }
        // The prompt rides stdin (`-`): a summary can be long, and an
        // argv slot has a hard length limit.
        cmd.arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|err| {
            DiffslicerError::Codex(format!(
                "cannot start `codex` (is the Muse installed and on PATH?): {err}"
            ))
        })?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(render_transcript(messages, msg).as_bytes())
                .await
                .map_err(|err| {
                    DiffslicerError::Codex(format!("cannot send the prompt to codex: {err}"))
                })?;
        }
        let output = child
            .wait_with_output()
            .await
            .map_err(|err| DiffslicerError::Codex(format!("codex did not finish: {err}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(DiffslicerError::Codex(if stderr.is_empty() {
                format!("codex exited with {}", output.status)
            } else {
                format!("codex exited with {}: {stderr}", output.status)
            }));
        }
        let raw = std::fs::read_to_string(&output_path).map_err(|err| {
            DiffslicerError::Codex(format!("codex wrote no final message: {err}"))
        })?;
        let parsed = grouping_from_json(&raw).map_err(|err| {
            DiffslicerError::Codex(format!("codex did not return a grouping: {err}"))
        })?;
        messages.push(msg.clone());
        messages.push(Message::assistant(
            serde_json::to_string(&parsed).unwrap_or_else(|_| "invalid grouping".to_owned()),
        ));
        Ok(parsed)
    }
}

/// The `codex` invocation: the configured binary (with any prefix
/// arguments) or `codex` on `PATH`.
fn codex_command(cmd: &[String]) -> Command {
    let mut parts = cmd.iter();
    let binary = parts
        .next()
        .map_or_else(|| "codex".to_owned(), Clone::clone);
    let mut command = Command::new(binary);
    command.args(parts);
    command
}

/// Codex names reasoning levels coarsely; fold rig's finer scale onto
/// the three it accepts.
const fn codex_effort(effort: rig::completion::Effort) -> &'static str {
    match effort {
        rig::completion::Effort::Minimal | rig::completion::Effort::Low => "low",
        rig::completion::Effort::High
        | rig::completion::Effort::XHigh
        | rig::completion::Effort::Max => "high",
        // Effort is non-exhaustive: Medium and any future level stand
        // at the middle.
        _ => "medium",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CodexConfig;

    #[test]
    fn an_empty_profile_stands_for_the_base_config() {
        let mut config = CodexConfig {
            cmd: Vec::new(),
            model: String::new(),
            reasoning: rig::completion::Effort::Medium,
            profile: Some(String::new()),
        };
        assert_eq!(CodexProvider::new(&config).profile, None);
        config.profile = Some("diffslicer".to_owned());
        assert_eq!(
            CodexProvider::new(&config).profile.as_deref(),
            Some("diffslicer")
        );
    }

    #[test]
    fn codex_effort_folds_the_fine_scale_onto_codex_levels() {
        use rig::completion::Effort;
        assert_eq!(codex_effort(Effort::Minimal), "low");
        assert_eq!(codex_effort(Effort::Low), "low");
        assert_eq!(codex_effort(Effort::Medium), "medium");
        assert_eq!(codex_effort(Effort::High), "high");
        assert_eq!(codex_effort(Effort::XHigh), "high");
        assert_eq!(codex_effort(Effort::Max), "high");
    }

    /// A stand-in for the Muse: consumes the stdin prompt, writes a
    /// fixed grouping to the `-o` file. `-m fail` makes it exit
    /// non-zero instead; `FAKE_CODEX_CAPTURE` records the prompt.
    const FAKE_CODEX: &str = r#"#!/bin/sh
out=""
model=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    -m) model="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -n "${FAKE_CODEX_CAPTURE:-}" ]; then cat > "$FAKE_CODEX_CAPTURE"; else cat > /dev/null; fi
if [ "$model" = "fail" ]; then echo "not logged in" >&2; exit 3; fi
printf '%s' '{"patches":[{"hunks":[0,1],"test_hunks":[],"title":"core"}]}' > "$out"
"#;

    #[cfg(unix)]
    fn write_fake_codex(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("codex");
        std::fs::write(&path, FAKE_CODEX).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn codex_provider(cmd: Vec<String>, model: &str) -> CodexProvider {
        CodexProvider::new(&CodexConfig {
            cmd,
            model: model.to_owned(),
            reasoning: rig::completion::Effort::Medium,
            profile: None,
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_backend_groups_through_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        let provider = codex_provider(
            vec![write_fake_codex(dir.path()).to_string_lossy().into_owned()],
            "test-model",
        );
        let mut messages = Vec::new();
        let response = provider
            .group_hunks(&Message::user("summary"), &mut messages)
            .await
            .unwrap();
        assert_eq!(response.patches.len(), 1);
        assert_eq!(response.patches[0].title, "core");
        assert_eq!(response.patches[0].hunks, vec![0, 1]);
        // The exchange lands in the history the next attempt replays.
        assert_eq!(messages.len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_revisions_resend_the_whole_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let capture = dir.path().join("prompt.txt");
        // SAFETY: this test is the only reader/writer of this var, and
        // the fake binary reads it once per spawn.
        unsafe { std::env::set_var("FAKE_CODEX_CAPTURE", &capture) };
        let provider = codex_provider(
            vec![write_fake_codex(dir.path()).to_string_lossy().into_owned()],
            "test-model",
        );
        let mut messages = Vec::new();
        provider
            .group_hunks(&Message::user("original summary"), &mut messages)
            .await
            .unwrap();
        provider
            .group_hunks(&Message::user("revise: fix it"), &mut messages)
            .await
            .unwrap();
        unsafe { std::env::remove_var("FAKE_CODEX_CAPTURE") };
        let sent = std::fs::read_to_string(&capture).unwrap();
        // The stateless process gets the summary, its own earlier
        // grouping, and the revision — not the revision alone.
        assert!(sent.contains("original summary"), "{sent}");
        assert!(sent.contains("\"core\""), "{sent}");
        assert!(sent.contains("revise: fix it"), "{sent}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_codex_reports_its_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let provider = codex_provider(
            vec![write_fake_codex(dir.path()).to_string_lossy().into_owned()],
            "fail",
        );
        let err = provider
            .group_hunks(&Message::user("summary"), &mut Vec::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not logged in"), "{err}");
    }
}
