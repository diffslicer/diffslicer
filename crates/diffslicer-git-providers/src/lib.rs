#![allow(clippy::too_long_first_doc_paragraph)]
//! Git-provider instances, per-repository provider selection, and
//! the per-provider sign-in stores.
//!
//! [`git_providers`] owns the instance registry (`providers.json`),
//! the per-repository selections (`repo-providers.json`), remote
//! resolution, and the token sign-in that validates a pasted PAT
//! against an instance. The three `*_auth` modules own each forge's
//! on-disk credential store and its device-flow driver (GitHub and
//! GitLab) or token store (Gitea). The desktop app reads them
//! through this crate; nothing here touches the UI.

pub mod git_providers;
pub mod gitea_auth;
pub mod github_auth;
pub mod gitlab_auth;
