//! Unified error types for the Kryx ecosystem.
//!
//! The `Display` and `Error` implementations here are written out by hand
//! rather than derived. A derive macro for this is a compile-time dependency
//! and a proc-macro crate in the build graph, and what it generates for these
//! four enums is a few dozen lines of `match` — so the macro costs more than it
//! saves. The text of every message lives in this file, where it can be read.

use std::fmt;

pub type Result<T, E = MediaError> = std::result::Result<T, E>;

// ─── MediaError ──────────────────────────────────────────────────────────────

#[derive(Debug)]
#[non_exhaustive]
pub enum MediaError {
    Buffer(BufferError),
    Pipeline(PipelineError),
    Io(std::io::Error),
    Sync(SyncError),
    Unsupported(String),
    InvalidTimestamp { pts: i64 },
    Closed,
    Timeout { ms: u64 },
    Internal(String),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Buffer(e) => write!(f, "buffer error: {e}"),
            Self::Pipeline(e) => write!(f, "pipeline error: {e}"),
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Sync(e) => write!(f, "sync error: {e}"),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
            Self::InvalidTimestamp { pts } => write!(f, "invalid timestamp: {pts}"),
            Self::Closed => write!(f, "resource closed"),
            Self::Timeout { ms } => write!(f, "timeout after {ms}ms"),
            Self::Internal(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

impl std::error::Error for MediaError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Buffer(e) => Some(e),
            Self::Pipeline(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Sync(e) => Some(e),
            _ => None,
        }
    }
}

impl From<BufferError> for MediaError {
    fn from(e: BufferError) -> Self {
        Self::Buffer(e)
    }
}

impl From<PipelineError> for MediaError {
    fn from(e: PipelineError) -> Self {
        Self::Pipeline(e)
    }
}

impl From<std::io::Error> for MediaError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<SyncError> for MediaError {
    fn from(e: SyncError) -> Self {
        Self::Sync(e)
    }
}

// ─── BufferError ─────────────────────────────────────────────────────────────

#[derive(Debug)]
#[non_exhaustive]
pub enum BufferError {
    CapacityExceeded {
        requested: usize,
        maximum: usize,
    },
    Empty,
    OutOfBounds {
        start: usize,
        end: usize,
        len: usize,
    },
}

impl fmt::Display for BufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapacityExceeded { requested, maximum } => {
                write!(f, "capacity {requested} exceeds maximum {maximum}")
            }
            Self::Empty => write!(f, "buffer is empty"),
            Self::OutOfBounds { start, end, len } => {
                write!(f, "slice [{start}..{end}] out of bounds for len {len}")
            }
        }
    }
}

impl std::error::Error for BufferError {}

// ─── PipelineError ───────────────────────────────────────────────────────────

#[derive(Debug)]
#[non_exhaustive]
pub enum PipelineError {
    Empty,
    UnknownStage {
        name: String,
    },
    ChannelClosed {
        stage: String,
    },
    TypeMismatch {
        stage: String,
        expected: String,
        actual: String,
    },
}

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "pipeline has no stages"),
            Self::UnknownStage { name } => {
                write!(f, "no stage registered under the name {name:?}")
            }
            Self::ChannelClosed { stage } => write!(f, "channel closed at stage {stage}"),
            Self::TypeMismatch {
                stage,
                expected,
                actual,
            } => write!(
                f,
                "type mismatch at stage {stage}: expected {expected}, got {actual}"
            ),
        }
    }
}

impl std::error::Error for PipelineError {}

// ─── SyncError ───────────────────────────────────────────────────────────────

#[derive(Debug)]
#[non_exhaustive]
pub enum SyncError {
    ClockUninitialized,
    DriftExceeded { drift_ms: i64, threshold_ms: i64 },
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClockUninitialized => write!(f, "master clock not initialized"),
            Self::DriftExceeded {
                drift_ms,
                threshold_ms,
            } => write!(
                f,
                "a/v drift {drift_ms}ms exceeds threshold {threshold_ms}ms"
            ),
        }
    }
}

impl std::error::Error for SyncError {}

// ─── Constructors and classification ─────────────────────────────────────────

impl MediaError {
    pub fn internal(msg: impl fmt::Display) -> Self {
        Self::Internal(msg.to_string())
    }

    pub fn unsupported(msg: impl fmt::Display) -> Self {
        Self::Unsupported(msg.to_string())
    }

    /// Worth retrying: the condition is transient or the caller can adapt.
    pub fn is_recoverable(&self) -> bool {
        matches!(
            self,
            Self::Sync(SyncError::DriftExceeded { .. })
                | Self::Timeout { .. }
                | Self::Buffer(BufferError::Empty)
        )
    }

    /// Not worth retrying: the stream or the process is in a bad state.
    pub fn is_fatal(&self) -> bool {
        matches!(self, Self::Internal(_) | Self::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_match_the_variants() {
        assert_eq!(
            MediaError::Buffer(BufferError::Empty).to_string(),
            "buffer error: buffer is empty"
        );
        assert_eq!(
            BufferError::OutOfBounds {
                start: 4,
                end: 9,
                len: 6
            }
            .to_string(),
            "slice [4..9] out of bounds for len 6"
        );
        assert_eq!(
            PipelineError::UnknownStage {
                name: "decode".into()
            }
            .to_string(),
            r#"no stage registered under the name "decode""#
        );
        assert_eq!(
            SyncError::DriftExceeded {
                drift_ms: 120,
                threshold_ms: 40
            }
            .to_string(),
            "a/v drift 120ms exceeds threshold 40ms"
        );
        assert_eq!(
            MediaError::Timeout { ms: 500 }.to_string(),
            "timeout after 500ms"
        );
    }

    #[test]
    fn wrapping_variants_expose_their_source() {
        use std::error::Error;
        let e = MediaError::from(BufferError::Empty);
        assert!(e.source().is_some());
        assert!(MediaError::Closed.source().is_none());
    }

    #[test]
    fn classification_is_unchanged() {
        assert!(MediaError::Timeout { ms: 1 }.is_recoverable());
        assert!(MediaError::from(BufferError::Empty).is_recoverable());
        assert!(MediaError::internal("x").is_fatal());
        assert!(MediaError::Closed.is_fatal());
        assert!(!MediaError::Closed.is_recoverable());
    }
}
