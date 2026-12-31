use rig::completion::StructuredOutputError;

pub type DiffslicerResult<T> = Result<T, DiffslicerError>;

#[derive(Debug, thiserror::Error)]
pub enum DiffslicerError {
    #[error("Misconfigured LSP: {0}")]
    IncorrectLSPCommand(String),
    #[error("LSP error: {0}")]
    LSPError(String),
    /// A server answered a query with `ContentModified` (-32801): the
    /// document it was just told about is still settling, and the answer
    /// may come once it has. The client's settling loop retries on this.
    #[error("LSP server reports the document still settling: {0}")]
    LSPContentModified(String),
    #[error("LLM calling error: {0}")]
    RigError(#[from] Box<StructuredOutputError>),
    /// The `codex` backend failed: the binary is missing, it exited
    /// non-zero (not signed in, no subscription quota, …), or its
    /// final message was not the expected grouping.
    #[error("Codex error: {0}")]
    Codex(String),
    /// The `claude` (Claude Code) backend failed: the binary is
    /// missing, it exited non-zero, or its result was not the
    /// expected grouping.
    #[error("Claude Code error: {0}")]
    ClaudeCode(String),
    #[error("IO Error: {0}")]
    IOError(#[from] std::io::Error),
    #[error("Git error: {0}")]
    Git(String),
    #[error("GitHub error: {0}")]
    GitHub(String),
    /// A git-provider error from a forge other than GitHub — the
    /// GitLab or Gitea adapter's own failures, normalized into one shape.
    #[error("Provider error: {0}")]
    Provider(String),
    #[error("cannot parse diff: {0}")]
    DiffParse(#[from] diffy::patch_set::PatchSetParseError),
    #[error("LLM grouping is invalid: {0}")]
    Rearrange(#[from] crate::arranger::RearrangeError),
}

// The StructuredOutput error is too large.
// So why not boxing it?
impl From<StructuredOutputError> for DiffslicerError {
    fn from(err: StructuredOutputError) -> Self {
        Self::RigError(Box::new(err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_convert_and_keep_their_message() {
        let err = DiffslicerError::from(std::io::Error::new(std::io::ErrorKind::NotFound, "gone"));
        assert!(matches!(err, DiffslicerError::IOError(_)));
        assert!(err.to_string().contains("gone"), "{err}");
    }

    #[test]
    fn parse_and_simple_variants_render_their_messages() {
        let err = DiffslicerError::from(crate::arranger::RearrangeError::Parse("bad @@".into()));
        assert!(matches!(err, DiffslicerError::Rearrange(_)));
        assert_eq!(
            err.to_string(),
            "LLM grouping is invalid: cannot parse diff: bad @@"
        );
        assert_eq!(
            DiffslicerError::LSPError("no server".into()).to_string(),
            "LSP error: no server"
        );
        assert_eq!(
            DiffslicerError::Git("boom".into()).to_string(),
            "Git error: boom"
        );
        assert_eq!(
            DiffslicerError::GitHub("boom".into()).to_string(),
            "GitHub error: boom"
        );
        assert_eq!(
            DiffslicerError::IncorrectLSPCommand("empty cmd".into()).to_string(),
            "Misconfigured LSP: empty cmd"
        );
    }
}
