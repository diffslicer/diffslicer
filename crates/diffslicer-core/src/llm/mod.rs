//! The grouping model layer: [`LLMClient`] asks a backend to group a
//! diff's hunks into reviewable patches. The client is only dispatch;
//! each backend's transport lives in its own module under
//! [`providers`] — rig for the HTTP APIs, `codex` and `claude_code`
//! for the subscription CLIs.

mod client;
mod prompt;
mod providers;
mod types;

pub use client::LLMClient;
pub use prompt::PromptConfig;
pub use types::{GroupResponse, GroupedPatch};
