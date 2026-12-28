//! One provider per backend the `[llm]` section can name. A provider
//! owns everything specific to its transport — the HTTP client, the
//! subprocess, its flags and output parsing — and answers one
//! question: group these hunks. The [`crate::llm::LLMClient`] only
//! picks one by `api_type` and forwards.

pub mod anthropic;
pub mod claude_code;
pub mod codex;
pub mod openai;

// `::rig` — the sibling `rig` module would shadow the crate here.
use ::rig::message::{Message, UserContent};

use crate::{
    error::DiffslicerResult,
    llm::types::{GroupResponse, PREAMBLE},
};

/// Group through a rig agent: the preamble, the conversation
/// history, and the reasoning level go in; the typed reply comes
/// back and lands in the history as rig returns it. The HTTP
/// providers share this — only their client construction differs.
pub async fn group_via_agent(
    agent: &rig::Agent,
    reasoning: rig::completion::Effort,
    msg: &Message,
    messages: &mut Vec<Message>,
) -> DiffslicerResult<GroupResponse> {
    let resp = agent
        .prompt_typed::<GroupResponse>(msg.clone())
        .preamble(PREAMBLE)
        .history(messages.iter())
        .reasoning(reasoning)
        .await?;
    messages.extend(resp.messages);
    Ok(resp.output)
}

/// A backend that groups hunks. `msg` is the prompt for this attempt;
/// `messages` is the conversation so far for this split, extended by
/// the provider with the exchange it makes.
pub trait Provider {
    async fn group_hunks(
        &self,
        msg: &Message,
        messages: &mut Vec<Message>,
    ) -> DiffslicerResult<GroupResponse>;
}

/// The whole conversation as one transcript: the preamble, then each
/// earlier turn in order, then the new prompt. A fresh subprocess has
/// no memory of the previous attempt, so a revision must carry the
/// summary and the rejected grouping with it.
pub fn render_transcript(history: &[Message], new_msg: &Message) -> String {
    let mut out = String::from(PREAMBLE);
    for msg in history.iter().chain(std::iter::once(new_msg)) {
        out.push_str("\n\n");
        out.push_str(message_role(msg));
        out.push_str(":\n");
        out.push_str(&message_text(msg));
    }
    out
}

const fn message_role(msg: &Message) -> &'static str {
    match msg {
        Message::System { .. } => "System",
        Message::User { .. } => "User",
        Message::Assistant(_) => "Assistant",
    }
}

fn message_text(msg: &Message) -> String {
    match msg {
        Message::System { content } => content.clone(),
        Message::User { content } => content
            .iter()
            .filter_map(|part| match part {
                UserContent::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Message::Assistant(turn) => turn.text(),
    }
}

/// A grouping as JSON text, tolerating a Markdown code fence around
/// it in case a model emits one despite the schema.
pub fn grouping_from_json(raw: &str) -> Result<GroupResponse, serde_json::Error> {
    let mut text = raw.trim();
    if let Some(rest) = text.strip_prefix("```")
        && let Some((_, body)) = rest.split_once('\n')
    {
        text = body.strip_suffix("```").unwrap_or(body).trim();
    }
    serde_json::from_str(text)
}
