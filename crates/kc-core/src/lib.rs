//! # kc-core
//!
//! Pure Rust core logic for the `@kryxjs/core` package.
//! No Node.js dependencies — usable standalone in any Rust project.

pub mod buffer;
pub mod error;
pub mod io;
pub mod pipeline;
pub mod realtime;
pub mod sync;
pub mod types;
pub mod utils;

pub use buffer::{
    acquire_guard, shared_pool, BufferPool, Bytes, BytesMut, MediaBuffer, PoolGuard, PoolStats,
    SharedPool, WorkerPool,
};
pub use error::{MediaError, Result};
pub use pipeline::{
    BackpressureDecision, BackpressurePolicy, ConfigValue, LoadMetrics, MetricsSink,
    NoBackpressure, Pipeline, PipelineMetrics, StageConfig, StageMetrics, StageMetricsSnapshot,
    StageRegistry, StreamPipeline, StreamPipelineBuilder,
};
pub use realtime::{BitrateEstimator, JitterBuffer, JitterPush, RealtimePolicy};
pub use types::{MediaType, Timestamp};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod smoke_tests {
    //! Cross-module smoke tests — verify that all public APIs link together.

    use super::*;
    use crate::buffer::{FrameFlags, MediaBuffer};
    use crate::pipeline::{PassthroughStage, Pipeline};
    use crate::types::{CodecId, MediaType, Timebase, Timestamp};

    /// The three places this project writes its version must agree.
    ///
    /// This replaces an `assert!(!VERSION.is_empty())`, which the compiler can
    /// prove true and which therefore tested nothing. What actually went wrong
    /// here was drift: 1.0.0 shipped with the TypeScript layer exporting
    /// `0.7.0`, because `scripts/sync-versions.js` updated the manifests and
    /// not `src/index.ts`. The script covers it now, and this fails the build
    /// if anyone edits one place by hand.
    #[test]
    fn version_is_the_same_everywhere() {
        const PACKAGE_JSON: &str = include_str!("../../../package.json");
        const INDEX_TS: &str = include_str!("../../../src/index.ts");

        // The first `"version":` in package.json is the package's own; the
        // ones under optionalDependencies come later and are values, not keys.
        let npm = PACKAGE_JSON
            .lines()
            .find_map(|line| line.trim().strip_prefix(r#""version":"#))
            .map(|v| v.trim().trim_matches(|c| c == '"' || c == ',').trim())
            .expect("package.json declares a version");

        let ts = INDEX_TS
            .lines()
            .find_map(|line| line.trim().strip_prefix("export const VERSION = "))
            .map(|v| v.trim().trim_matches('\''))
            .expect("src/index.ts exports a VERSION constant");

        assert_eq!(VERSION, npm, "Cargo version and package.json disagree");
        assert_eq!(VERSION, ts, "Cargo version and src/index.ts disagree");
    }

    #[test]
    fn end_to_end_pipeline_flow() {
        let buf = MediaBuffer::builder(MediaType::Video)
            .codec(CodecId::H264)
            .pts(Timestamp::new(90_000))
            .timebase(Timebase::VIDEO_90K)
            .flags(FrameFlags::KEYFRAME)
            .data(vec![0xAB_u8; 256])
            .build()
            .expect("buffer build");

        let pipeline = Pipeline::builder()
            .name("smoke")
            .stage(PassthroughStage)
            .build()
            .expect("pipeline build");

        let out = pipeline.process(buf).expect("process");
        assert_eq!(out.len(), 1);
        assert!(out.into_one().expect("one frame out").is_keyframe());
    }
}
