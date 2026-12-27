//! The CLI's error surface: everything that can end a run outside of
//! usage errors — clap owns those and their exit code. Every runtime
//! failure exits 1.

use diffslicer_core::DiffslicerError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CliError {
    #[error(transparent)]
    Config(#[from] crate::config::ConfigError),
    #[error(transparent)]
    Core(#[from] DiffslicerError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
