//! Claude Code (`claude -p`), signed in with a Claude subscription:
//! no API key, base URL, or API credits. Every call spawns a fresh
//! print-mode run with no tools and no session persistence; the
//! `--json-schema` constrains the answer to the
//! [`GroupResponse`](crate::llm::types::GroupResponse) shape, which
//! arrives in the `--output-format json` result envelope.

use std::process::Stdio;

use rig::message::Message;
use tokio::{io::AsyncWriteExt as _, process::Command};

use super::{Provider, grouping_from_json, render_transcript};
use crate::{
    config::ClaudeCodeConfig,
    error::{DiffslicerError, DiffslicerResult},
    llm::types::GroupResponse,
};

#[derive(Clone)]
pub struct ClaudeCodeProvider {
    cmd: Vec<String>,
    model: String,
    reasoning: rig::completion::Effort,
    settings: Option<String>,
}

impl ClaudeCodeProvider {
    pub fn new(config: &ClaudeCodeConfig) -> Self {
        Self {
            cmd: config.cmd.clone(),
            model: config.model.clone(),
            reasoning: config.reasoning,
            settings: config.settings.clone(),
        }
    }
}

impl Provider for ClaudeCodeProvider {
    async fn group_hunks(
        &self,
        msg: &Message,
        messages: &mut Vec<Message>,
    ) -> DiffslicerResult<GroupResponse> {
        let schema = grouping_schema()?;
        let mut cmd = claude_command(&self.cmd);
        if let Some(settings) = &self.settings {
            cmd.arg("--settings").arg(settings);
        }
        cmd.args([
            "-p",
            "--output-format",
            "json",
            "--json-schema",
            &schema,
            // The prompt is self-contained: no tools, no edits, no
            // session file for the next split to inherit. Restricted
            // mode drops the code-running tools and user/project
            // settings outright (--settings still applies).
            "--restricted",
            "--tools",
            "",
            "--permission-mode",
            "dontAsk",
            "--no-session-persistence",
            "--effort",
            claude_effort(self.reasoning),
        ]);
        if !self.model.is_empty() {
            cmd.arg("--model").arg(&self.model);
        }
        // The prompt rides stdin: a summary can be long, and an argv
        // slot has a hard length limit.
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|err| {
            DiffslicerError::ClaudeCode(format!(
                "cannot start `claude` (is Claude Code installed and on PATH?): {err}"
            ))
        })?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(render_transcript(messages, msg).as_bytes())
                .await
                .map_err(|err| {
                    DiffslicerError::ClaudeCode(format!("cannot send the prompt to claude: {err}"))
                })?;
        }
        let output = child
            .wait_with_output()
            .await
            .map_err(|err| DiffslicerError::ClaudeCode(format!("claude did not finish: {err}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(DiffslicerError::ClaudeCode(if stderr.is_empty() {
                format!("claude exited with {}", output.status)
            } else {
                format!("claude exited with {}: {stderr}", output.status)
            }));
        }
        let parsed = parse_envelope(&String::from_utf8_lossy(&output.stdout))?;
        messages.push(msg.clone());
        messages.push(Message::assistant(
            serde_json::to_string(&parsed).unwrap_or_else(|_| "invalid grouping".to_owned()),
        ));
        Ok(parsed)
    }
}

/// The grouping schema as JSON text for `--json-schema`. Claude
/// Code's schema validator has no draft 2020-12 meta-schema
/// registered, so the `$schema` marker schemars emits makes it
/// reject the schema outright; the shape itself is plain JSON
/// Schema, so drop the marker.
fn grouping_schema() -> DiffslicerResult<String> {
    let mut schema: serde_json::Value = serde_json::to_value(schemars::schema_for!(GroupResponse))
        .map_err(|err| {
            DiffslicerError::ClaudeCode(format!("cannot build the grouping schema: {err}"))
        })?;
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
    }
    serde_json::to_string(&schema).map_err(|err| {
        DiffslicerError::ClaudeCode(format!("cannot build the grouping schema: {err}"))
    })
}

/// The `claude` invocation: the configured binary (with any prefix
/// arguments) or `claude` on `PATH`.
fn claude_command(cmd: &[String]) -> Command {
    let mut parts = cmd.iter();
    let binary = parts
        .next()
        .map_or_else(|| "claude".to_owned(), Clone::clone);
    let mut command = Command::new(binary);
    command.args(parts);
    command
}

/// Claude Code names reasoning levels directly; only the finer
/// `minimal` folds onto the coarsest level it accepts.
const fn claude_effort(effort: rig::completion::Effort) -> &'static str {
    match effort {
        rig::completion::Effort::Minimal | rig::completion::Effort::Low => "low",
        rig::completion::Effort::High => "high",
        rig::completion::Effort::XHigh => "xhigh",
        rig::completion::Effort::Max => "max",
        // Effort is non-exhaustive: a future level stands at the middle.
        _ => "medium",
    }
}

/// The grouping out of a `--output-format json` result envelope: the
/// `result` field carries the schema-shaped answer as JSON text (or,
/// in some versions, already parsed), and an error envelope reports
/// its failure in the same field.
fn parse_envelope(stdout: &str) -> DiffslicerResult<GroupResponse> {
    let envelope: serde_json::Value = serde_json::from_str(stdout.trim()).map_err(|err| {
        DiffslicerError::ClaudeCode(format!("claude did not return a result: {err}"))
    })?;
    if envelope
        .get("is_error")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        let detail = envelope
            .get("result")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown error");
        return Err(DiffslicerError::ClaudeCode(format!(
            "claude reported an error: {detail}"
        )));
    }
    let Some(result) = envelope.get("result") else {
        return Err(DiffslicerError::ClaudeCode(
            "claude's result carried no grouping".to_owned(),
        ));
    };
    match result {
        serde_json::Value::String(text) => grouping_from_json(text).map_err(|err| {
            DiffslicerError::ClaudeCode(format!("claude did not return a grouping: {err}"))
        }),
        _ => serde_json::from_value(result.clone()).map_err(|err| {
            DiffslicerError::ClaudeCode(format!("claude did not return a grouping: {err}"))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ClaudeCodeConfig;

    #[test]
    fn grouping_schema_carries_no_draft_marker() {
        let schema = grouping_schema().expect("schema builds");
        assert!(!schema.contains("$schema"), "{schema}");
        let parsed: serde_json::Value = serde_json::from_str(&schema).unwrap();
        assert_eq!(parsed["properties"]["patches"]["type"], "array");
    }

    #[test]
    fn claude_effort_maps_the_fine_scale() {
        use rig::completion::Effort;
        assert_eq!(claude_effort(Effort::Minimal), "low");
        assert_eq!(claude_effort(Effort::Low), "low");
        assert_eq!(claude_effort(Effort::Medium), "medium");
        assert_eq!(claude_effort(Effort::High), "high");
        assert_eq!(claude_effort(Effort::XHigh), "xhigh");
        assert_eq!(claude_effort(Effort::Max), "max");
    }

    #[test]
    fn parse_envelope_reads_a_string_or_object_result() {
        let as_string = r#"{"is_error":false,"result":"{\"patches\":[{\"hunks\":[0],\"test_hunks\":[],\"title\":\"core\"}]}"}"#;
        let response = parse_envelope(as_string).unwrap();
        assert_eq!(response.patches[0].title, "core");

        let as_object = r#"{"is_error":false,"result":{"patches":[{"hunks":[1],"test_hunks":[],"title":"obj"}]}}"#;
        let response = parse_envelope(as_object).unwrap();
        assert_eq!(response.patches[0].title, "obj");

        let err = parse_envelope(r#"{"is_error":true,"result":"not signed in"}"#).unwrap_err();
        assert!(err.to_string().contains("not signed in"), "{err}");
        assert!(parse_envelope("not json").is_err());
    }

    /// A stand-in for Claude Code: consumes the stdin prompt and
    /// prints a result envelope on stdout. `--model fail` makes it
    /// exit non-zero instead.
    const FAKE_CLAUDE: &str = r#"#!/bin/sh
model=""
while [ $# -gt 0 ]; do
  case "$1" in
    --model) model="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat > /dev/null
if [ "$model" = "fail" ]; then echo "not signed in" >&2; exit 3; fi
printf '%s' '{"is_error":false,"result":"{\"patches\":[{\"hunks\":[0,1],\"test_hunks\":[],\"title\":\"core\"}]}"}'
"#;

    #[cfg(unix)]
    fn write_fake_claude(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("claude");
        std::fs::write(&path, FAKE_CLAUDE).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn claude_provider(cmd: Vec<String>, model: &str) -> ClaudeCodeProvider {
        ClaudeCodeProvider::new(&ClaudeCodeConfig {
            cmd,
            model: model.to_owned(),
            reasoning: rig::completion::Effort::Medium,
            settings: None,
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_code_backend_groups_through_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        let provider = claude_provider(
            vec![write_fake_claude(dir.path()).to_string_lossy().into_owned()],
            "test-model",
        );
        let mut messages = Vec::new();
        let response = provider
            .group_hunks(&Message::user("summary"), &mut messages)
            .await
            .unwrap();
        assert_eq!(response.patches.len(), 1);
        assert_eq!(response.patches[0].title, "core");
        assert_eq!(messages.len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_claude_code_reports_its_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let provider = claude_provider(
            vec![write_fake_claude(dir.path()).to_string_lossy().into_owned()],
            "fail",
        );
        let err = provider
            .group_hunks(&Message::user("summary"), &mut Vec::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not signed in"), "{err}");
    }
}
