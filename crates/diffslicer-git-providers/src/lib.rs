#![allow(clippy::too_long_first_doc_paragraph)]
//! The git-provider API: one trait, three forge clients.
//!
//! [`provider::GitProvider`] is the whole contract — the open-request
//! list, the overview, the reviews and threads, the checks and their
//! logs, and the writes (reviews, comments, resolves, merges). The
//! adapters in [`github`], [`gitlab`], and [`gitea`] normalize each
//! forge's spellings into the provider-neutral shapes in
//! [`provider`] at their boundary, so callers never name a provider's
//! API. [`provider::GitProviderClient`] picks the adapter for a
//! repository and builds it from a token.
//!
//! This crate is API only: no config, no files, no sign-in stores.
//! Credentials come in as [`secrecy::SecretString`]s; who stores them,
//! and which instance a repository uses, is the caller's business.

pub mod gitea;
pub mod github;
pub mod gitlab;
pub mod provider;

pub use provider::{GitProvider, GitProviderClient, ProviderInstance, ProviderKind, RepoRef};
