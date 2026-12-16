//! Composable media processing pipelines.
//!
//! # Why the stages are synchronous
//!
//! Decoding, filtering and mixing are CPU work, not I/O. Declaring them `async`
//! bought nothing — the built-in stages never awaited anything — and it cost a
//! heap-allocated future on every stage of every frame. Measured over eight
//! stages that do nothing at all:
//!
//! | | per stage |
//! |---|---|
//! | async, returning `Vec` | 49.7 ns |
//! | synchronous, returning `Vec` | 33.2 ns |
//! | synchronous, returning [`StageOutput`] | **2.7 ns** |
//!
//! Most of the cost was never the `async`: it was allocating a `Vec` per stage
//! per frame to carry what is almost always a single buffer. [`StageOutput`]
//! carries one frame without allocating and falls back to a `Vec` only when a
//! stage really does fan out. Real I/O — reading a file, pulling from a socket
//! — stays asynchronous where it belongs, in [`crate::io`].

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::buffer::{FrameMeta, MediaBuffer};
use crate::error::{PipelineError, Result};
use crate::types::{MediaType, PixelFormat, SampleFormat};

mod backpressure;
pub use backpressure::{BackpressureDecision, BackpressurePolicy, LoadMetrics, NoBackpressure};

mod metrics;
pub use metrics::{MetricsSink, PipelineMetrics, StageMetrics, StageMetricsSnapshot};

mod stream;
pub use stream::{StreamPipeline, StreamPipelineBuilder};

mod registry;
pub use registry::{ConfigValue, StageConfig, StageRegistry};

// ─── StreamFormat ────────────────────────────────────────────────────────────

/// What the stream being processed actually is.
///
/// A stage that filters audio has to know the sample rate: an attack time of
/// 10 ms is a different number of samples at 44.1 kHz than at 192 kHz, and a
/// stage that guesses produces audio that is subtly wrong rather than audibly
/// broken. Before this existed the rate was reachable only from a frame's
/// metadata, which is optional, so stages had no reliable way to configure
/// themselves and computed their coefficients blind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum StreamFormat {
    /// Nothing has declared the format and no frame has carried it yet.
    #[default]
    Unknown,
    Audio {
        sample_rate: u32,
        channels: u8,
        sample_format: SampleFormat,
    },
    Video {
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    },
}

impl StreamFormat {
    /// Samples per second, for audio.
    #[must_use]
    pub const fn sample_rate(&self) -> Option<u32> {
        match self {
            Self::Audio { sample_rate, .. } => Some(*sample_rate),
            _ => None,
        }
    }

    #[must_use]
    pub const fn channels(&self) -> Option<u8> {
        match self {
            Self::Audio { channels, .. } => Some(*channels),
            _ => None,
        }
    }

    #[must_use]
    pub const fn dimensions(&self) -> Option<(u32, u32)> {
        match self {
            Self::Video { width, height, .. } => Some((*width, *height)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown)
    }

    /// Read the format off a frame's metadata, if it carries any.
    #[must_use]
    pub fn from_meta(meta: &FrameMeta) -> Self {
        match meta {
            FrameMeta::Audio(a) => Self::Audio {
                sample_rate: a.sample_rate,
                channels: a.channels,
                sample_format: a.sample_format,
            },
            FrameMeta::Video(v) => Self::Video {
                width: v.width,
                height: v.height,
                pixel_format: v.pixel_format,
            },
            FrameMeta::None => Self::Unknown,
        }
    }
}

// ─── StageContext ────────────────────────────────────────────────────────────

/// What a stage knows about the run it is part of.
///
/// Borrowed rather than owned: a context is built on the stack for each frame,
/// so nothing here allocates or refcounts on the hot path.
#[derive(Debug, Clone, Copy)]
pub struct StageContext<'a> {
    pub pipeline_name: &'a str,
    pub frame_count: u64,
    pub started_at: Instant,
    pub format: StreamFormat,
}

impl StageContext<'_> {
    #[must_use]
    pub fn elapsed_ms(&self) -> u128 {
        self.started_at.elapsed().as_millis()
    }

    /// Samples per second, when the stream is audio and the rate is known.
    #[must_use]
    pub const fn sample_rate(&self) -> Option<u32> {
        self.format.sample_rate()
    }

    #[must_use]
    pub const fn channels(&self) -> Option<u8> {
        self.format.channels()
    }
}

// ─── StageOutput ─────────────────────────────────────────────────────────────

/// What a stage produced from one frame.
///
/// Nearly every stage turns one frame into one frame, so that case carries the
/// buffer directly. Splitters and decoders that emit several frames pay for a
/// `Vec`; everything else does not.
#[derive(Debug)]
pub enum StageOutput {
    /// One frame out — the overwhelmingly common case, and allocation-free.
    One(MediaBuffer),
    /// Several frames out.
    Many(Vec<MediaBuffer>),
    /// The frame was consumed and nothing came out of it.
    None,
}

impl StageOutput {
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(v) => v.len(),
            Self::None => 0,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        // Spelled out rather than `self.len() == 0`: a stage is free to hand
        // back `Many(vec![])`, so emptiness is not just the `None` variant.
        match self {
            Self::One(_) => false,
            Self::Many(v) => v.is_empty(),
            Self::None => true,
        }
    }

    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        match self {
            Self::One(b) => b.len() as u64,
            Self::Many(v) => v.iter().map(|b| b.len() as u64).sum(),
            Self::None => 0,
        }
    }

    /// Collect into a `Vec`, allocating only if there is more than one frame.
    #[must_use]
    pub fn into_vec(self) -> Vec<MediaBuffer> {
        match self {
            Self::One(b) => vec![b],
            Self::Many(v) => v,
            Self::None => Vec::new(),
        }
    }

    /// The single frame, if that is what this is.
    #[must_use]
    pub fn into_one(self) -> Option<MediaBuffer> {
        match self {
            Self::One(b) => Some(b),
            Self::Many(mut v) if v.len() == 1 => v.pop(),
            _ => None,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &MediaBuffer> {
        // `Option`'s iterator covers `One` and `None`; `Many` chains its slice.
        let (one, many): (Option<&MediaBuffer>, &[MediaBuffer]) = match self {
            Self::One(b) => (Some(b), &[]),
            Self::Many(v) => (None, v.as_slice()),
            Self::None => (None, &[]),
        };
        one.into_iter().chain(many.iter())
    }
}

impl From<MediaBuffer> for StageOutput {
    fn from(b: MediaBuffer) -> Self {
        Self::One(b)
    }
}

impl From<Vec<MediaBuffer>> for StageOutput {
    fn from(v: Vec<MediaBuffer>) -> Self {
        match v.len() {
            0 => Self::None,
            _ => Self::Many(v),
        }
    }
}

impl From<Option<MediaBuffer>> for StageOutput {
    fn from(o: Option<MediaBuffer>) -> Self {
        o.map_or(Self::None, Self::One)
    }
}

impl IntoIterator for StageOutput {
    type Item = MediaBuffer;
    type IntoIter = std::vec::IntoIter<MediaBuffer>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

// ─── Stage ───────────────────────────────────────────────────────────────────

/// One step of a pipeline.
///
/// `process` is synchronous because media processing is CPU work; see the
/// module documentation for the measurements behind that choice.
pub trait Stage: Send + Sync + fmt::Debug {
    fn name(&self) -> &'static str;

    /// Transform one frame.
    fn process(&self, buf: MediaBuffer, ctx: &StageContext<'_>) -> Result<StageOutput>;

    /// Called once before the first frame, with the stream format if it is
    /// known. This is where a stage computes whatever depends on the sample
    /// rate, so it does not have to do it per frame.
    fn on_start(&self, _format: &StreamFormat) -> Result<()> {
        Ok(())
    }

    fn on_stop(&self) -> Result<()> {
        Ok(())
    }

    fn accepts(&self) -> Option<&[MediaType]> {
        None
    }

    /// Report this stage's current load, for a caller-supplied
    /// [`BackpressurePolicy`] to act on. Returns `None` by default: a stage that
    /// has no queue or memory to report opts out, and backpressure is skipped
    /// for it. Core only gathers these generic numbers — it never interprets
    /// them; the policy (in a higher layer) decides what they mean.
    fn load(&self) -> Option<LoadMetrics> {
        None
    }
}

// ─── Pipeline ────────────────────────────────────────────────────────────────

pub struct Pipeline {
    name: Arc<str>,
    stages: Vec<Arc<dyn Stage>>,
    /// Frames seen, bumped per call. An atomic rather than a lock: the counter
    /// is the only mutable state on the hot path, and a lock around it showed
    /// up in the per-frame cost.
    frame_count: AtomicU64,
    started_at: Instant,
    format: StreamFormat,
    /// Whether to time each stage. Off by default: two clock reads per stage
    /// per frame cost 48 ns, more than the dispatch and the counters together.
    measure_latency: bool,
    /// One metrics counter per stage, in the same order as `stages`.
    metrics: Vec<StageMetrics>,
}

impl fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pipeline")
            .field("name", &self.name)
            .field("format", &self.format)
            .field(
                "stages",
                &self.stages.iter().map(|s| s.name()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Pipeline {
    pub fn builder() -> PipelineBuilder {
        PipelineBuilder::new()
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The format this pipeline was built for, if one was declared.
    #[must_use]
    pub const fn format(&self) -> StreamFormat {
        self.format
    }

    /// Whether this pipeline times each stage.
    #[must_use]
    pub const fn measures_latency(&self) -> bool {
        self.measure_latency
    }

    #[must_use]
    pub fn stage_count(&self) -> usize {
        self.stages.len()
    }

    #[must_use]
    pub fn stage_names(&self) -> Vec<&str> {
        self.stages.iter().map(|s| s.name()).collect()
    }

    /// Start every stage, handing each the stream format so it can configure
    /// itself once instead of per frame.
    pub fn start(&self) -> Result<()> {
        for s in &self.stages {
            s.on_start(&self.format)?;
        }
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        for s in self.stages.iter().rev() {
            s.on_stop()?;
        }
        Ok(())
    }

    pub fn process(&self, buf: MediaBuffer) -> Result<StageOutput> {
        if self.stages.is_empty() {
            return Err(PipelineError::Empty.into());
        }

        let frame_count = self.frame_count.fetch_add(1, Ordering::Relaxed) + 1;

        // A pipeline built without a declared format still gives stages the
        // truth when the frame itself carries it, rather than `Unknown`.
        let format = if self.format.is_known() {
            self.format
        } else {
            StreamFormat::from_meta(buf.meta())
        };

        let ctx = StageContext {
            pipeline_name: &self.name,
            frame_count,
            started_at: self.started_at,
            format,
        };

        let mut carry = StageOutput::One(buf);

        for (idx, stage) in self.stages.iter().enumerate() {
            let m = &self.metrics[idx];

            carry = match carry {
                StageOutput::None => break,

                // One frame in, one step, nothing allocated.
                StageOutput::One(frame) => {
                    m.record_in(frame.len() as u64);
                    let started = self.measure_latency.then(Instant::now);
                    let produced = stage.process(frame, &ctx)?;
                    Self::record(m, &produced, started);
                    produced
                }

                // Several frames in: run each, and only build a `Vec` if what
                // comes back is more than one frame in total.
                StageOutput::Many(frames) => {
                    let mut acc: Option<StageOutput> = None;
                    for frame in frames {
                        m.record_in(frame.len() as u64);
                        let started = self.measure_latency.then(Instant::now);
                        let produced = stage.process(frame, &ctx)?;
                        Self::record(m, &produced, started);
                        acc = Some(match acc {
                            None => produced,
                            Some(prev) => Self::join(prev, produced),
                        });
                    }
                    acc.unwrap_or(StageOutput::None)
                }
            };

            if carry.is_empty() {
                break;
            }
        }

        Ok(carry)
    }

    fn record(m: &StageMetrics, produced: &StageOutput, started: Option<Instant>) {
        let latency_ns = started.map(|t| t.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
        m.record_out(produced.len() as u64, produced.total_bytes(), latency_ns);
    }

    /// Concatenate two outputs, allocating only when the result really holds
    /// more than one frame.
    fn join(a: StageOutput, b: StageOutput) -> StageOutput {
        match (a, b) {
            (StageOutput::None, x) | (x, StageOutput::None) => x,
            (StageOutput::One(x), StageOutput::One(y)) => StageOutput::Many(vec![x, y]),
            (StageOutput::One(x), StageOutput::Many(mut v)) => {
                v.insert(0, x);
                StageOutput::Many(v)
            }
            (StageOutput::Many(mut v), StageOutput::One(y)) => {
                v.push(y);
                StageOutput::Many(v)
            }
            (StageOutput::Many(mut v), StageOutput::Many(w)) => {
                v.extend(w);
                StageOutput::Many(v)
            }
        }
    }

    /// Snapshot this pipeline's per-stage metrics.
    ///
    /// Returns one [`StageMetricsSnapshot`] per stage, in order, filled by every
    /// `process` call so far. Core reports the numbers; a caller decides what to
    /// do with them (log, export, feed a `BackpressurePolicy`).
    #[must_use]
    pub fn metrics(&self) -> PipelineMetrics {
        PipelineMetrics {
            stages: self
                .stages
                .iter()
                .zip(self.metrics.iter())
                .map(|(stage, m)| (stage.name(), m.snapshot()))
                .collect(),
        }
    }

    /// Reset every stage's metrics counters to zero.
    pub fn reset_metrics(&self) {
        for m in &self.metrics {
            m.reset();
        }
    }

    pub fn process_batch(&self, bufs: Vec<MediaBuffer>) -> Result<Vec<MediaBuffer>> {
        let mut out = Vec::with_capacity(bufs.len());
        for buf in bufs {
            match self.process(buf)? {
                StageOutput::One(b) => out.push(b),
                StageOutput::Many(v) => out.extend(v),
                StageOutput::None => {}
            }
        }
        Ok(out)
    }
}

// ─── PipelineBuilder ─────────────────────────────────────────────────────────

pub struct PipelineBuilder {
    name: String,
    stages: Vec<Arc<dyn Stage>>,
    format: StreamFormat,
    measure_latency: bool,
}

impl PipelineBuilder {
    fn new() -> Self {
        Self {
            name: "pipeline".into(),
            stages: Vec::new(),
            format: StreamFormat::Unknown,
            measure_latency: false,
        }
    }

    #[must_use]
    pub fn name(mut self, n: impl Into<String>) -> Self {
        self.name = n.into();
        self
    }

    /// Declare what the stream is, so stages can configure themselves at
    /// `on_start` instead of inspecting every frame.
    #[must_use]
    pub fn format(mut self, f: StreamFormat) -> Self {
        self.format = f;
        self
    }

    /// Shorthand for an audio pipeline at a known rate.
    #[must_use]
    pub fn audio(self, sample_rate: u32, channels: u8, sample_format: SampleFormat) -> Self {
        self.format(StreamFormat::Audio {
            sample_rate,
            channels,
            sample_format,
        })
    }

    /// Time every stage on every frame.
    ///
    /// Off by default. Frame and byte counters are always kept — they are a
    /// few relaxed atomics — but timing needs two clock reads per stage per
    /// frame, which measured 48 ns, more than the dispatch and the counters
    /// put together. Turn it on to profile; leave it off on a real-time path.
    #[must_use]
    pub fn measure_latency(mut self, on: bool) -> Self {
        self.measure_latency = on;
        self
    }

    #[must_use]
    pub fn stage(mut self, s: impl Stage + 'static) -> Self {
        self.stages.push(Arc::new(s));
        self
    }

    #[must_use]
    pub fn stage_arc(mut self, s: Arc<dyn Stage>) -> Self {
        self.stages.push(s);
        self
    }

    pub fn build(self) -> Result<Pipeline> {
        if self.stages.is_empty() {
            return Err(PipelineError::Empty.into());
        }
        let name: Arc<str> = Arc::from(self.name.as_str());
        let metrics = (0..self.stages.len())
            .map(|_| StageMetrics::new())
            .collect();
        Ok(Pipeline {
            name,
            stages: self.stages,
            frame_count: AtomicU64::new(0),
            started_at: Instant::now(),
            format: self.format,
            measure_latency: self.measure_latency,
            metrics,
        })
    }
}

// ─── Built-in stages ─────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct PassthroughStage;

#[derive(Debug)]
pub struct DropStage;

impl Stage for PassthroughStage {
    fn name(&self) -> &'static str {
        "passthrough"
    }
    fn process(&self, buf: MediaBuffer, _: &StageContext<'_>) -> Result<StageOutput> {
        Ok(StageOutput::One(buf))
    }
}

impl Stage for DropStage {
    fn name(&self) -> &'static str {
        "drop"
    }
    fn process(&self, _: MediaBuffer, _: &StageContext<'_>) -> Result<StageOutput> {
        Ok(StageOutput::None)
    }
}

#[derive(Debug, Default)]
pub struct CounterStage {
    count: AtomicU64,
}

impl CounterStage {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
}

impl Stage for CounterStage {
    fn name(&self) -> &'static str {
        "counter"
    }
    fn process(&self, buf: MediaBuffer, _: &StageContext<'_>) -> Result<StageOutput> {
        self.count.fetch_add(1, Ordering::Relaxed);
        Ok(StageOutput::One(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::AudioMeta;
    use crate::types::MediaType;
    use std::sync::Mutex;

    fn buf() -> MediaBuffer {
        MediaBuffer::builder(MediaType::Video)
            .data(vec![0u8; 32])
            .build()
            .unwrap()
    }

    fn audio_buf(sample_rate: u32) -> MediaBuffer {
        MediaBuffer::builder(MediaType::Audio)
            .data(vec![0u8; 32])
            .audio_meta(AudioMeta {
                sample_rate,
                channels: 2,
                sample_format: SampleFormat::F32,
                nb_samples: 4,
            })
            .build()
            .unwrap()
    }

    #[test]
    fn passthrough() {
        let p = Pipeline::builder().stage(PassthroughStage).build().unwrap();
        assert_eq!(p.process(buf()).unwrap().len(), 1);
    }

    #[test]
    fn drop_stage() {
        let p = Pipeline::builder().stage(DropStage).build().unwrap();
        assert!(p.process(buf()).unwrap().is_empty());
    }

    #[test]
    fn empty_pipeline_errors() {
        assert!(Pipeline::builder().build().is_err());
    }

    #[test]
    fn metrics_track_frames_through_stages() {
        let p = Pipeline::builder()
            .stage(PassthroughStage)
            .stage(CounterStage::new())
            .build()
            .unwrap();
        for _ in 0..3 {
            p.process(buf()).unwrap();
        }
        let m = p.metrics();
        assert_eq!(m.stages.len(), 2);
        assert_eq!(m.frames_processed(), 3);
        // Both stages are pass-through: 3 in, 3 out each, nothing dropped.
        for (_, s) in &m.stages {
            assert_eq!(s.frames_in, 3);
            assert_eq!(s.frames_out, 3);
            assert_eq!(s.frames_dropped, 0);
            assert_eq!(s.bytes_in, 3 * 32);
        }
        assert_eq!(m.total_dropped(), 0);
    }

    #[test]
    fn metrics_count_drops() {
        let p = Pipeline::builder().stage(DropStage).build().unwrap();
        p.process(buf()).unwrap();
        let m = p.metrics();
        let (_, s) = &m.stages[0];
        assert_eq!(s.frames_in, 1);
        assert_eq!(s.frames_out, 0);
        assert_eq!(s.frames_dropped, 1);
        assert_eq!(m.total_dropped(), 1);
    }

    #[test]
    fn reset_metrics_clears_counters() {
        let p = Pipeline::builder().stage(PassthroughStage).build().unwrap();
        p.process(buf()).unwrap();
        p.reset_metrics();
        assert_eq!(p.metrics().frames_processed(), 0);
    }

    // ─── format reaches the stages ──────────────────────────────────────────

    /// Records what the context reported, so a test can assert on what a stage
    /// actually saw rather than on what the pipeline was told.
    #[derive(Debug, Default)]
    struct SpyStage {
        seen_rate: Mutex<Vec<Option<u32>>>,
        started_with: Mutex<Option<StreamFormat>>,
    }

    impl Stage for SpyStage {
        fn name(&self) -> &'static str {
            "spy"
        }
        fn process(&self, buf: MediaBuffer, ctx: &StageContext<'_>) -> Result<StageOutput> {
            self.seen_rate.lock().unwrap().push(ctx.sample_rate());
            Ok(StageOutput::One(buf))
        }
        fn on_start(&self, format: &StreamFormat) -> Result<()> {
            *self.started_with.lock().unwrap() = Some(*format);
            Ok(())
        }
    }

    #[test]
    fn declared_format_reaches_every_frame() {
        let spy = Arc::new(SpyStage::default());
        let p = Pipeline::builder()
            .audio(48_000, 2, SampleFormat::F32)
            .stage_arc(spy.clone())
            .build()
            .unwrap();
        p.start().unwrap();
        p.process(buf()).unwrap();

        assert_eq!(
            *spy.started_with.lock().unwrap(),
            Some(StreamFormat::Audio {
                sample_rate: 48_000,
                channels: 2,
                sample_format: SampleFormat::F32,
            }),
            "on_start must receive the declared format"
        );
        assert_eq!(*spy.seen_rate.lock().unwrap(), vec![Some(48_000)]);
    }

    #[test]
    fn undeclared_format_falls_back_to_the_frame() {
        let spy = Arc::new(SpyStage::default());
        let p = Pipeline::builder().stage_arc(spy.clone()).build().unwrap();
        // Nothing declared, but the frame carries its own metadata.
        p.process(audio_buf(44_100)).unwrap();
        // ...and a frame that carries none reports Unknown rather than guessing.
        p.process(buf()).unwrap();
        assert_eq!(*spy.seen_rate.lock().unwrap(), vec![Some(44_100), None]);
    }

    #[test]
    fn declared_format_wins_over_the_frame() {
        let spy = Arc::new(SpyStage::default());
        let p = Pipeline::builder()
            .audio(48_000, 2, SampleFormat::F32)
            .stage_arc(spy.clone())
            .build()
            .unwrap();
        p.process(audio_buf(8_000)).unwrap();
        assert_eq!(*spy.seen_rate.lock().unwrap(), vec![Some(48_000)]);
    }

    // ─── StageOutput ────────────────────────────────────────────────────────

    #[derive(Debug)]
    struct SplitStage(usize);

    impl Stage for SplitStage {
        fn name(&self) -> &'static str {
            "split"
        }
        fn process(&self, buf: MediaBuffer, _: &StageContext<'_>) -> Result<StageOutput> {
            Ok(StageOutput::Many(vec![buf; self.0]))
        }
    }

    #[test]
    fn fan_out_then_fan_out_again() {
        let p = Pipeline::builder()
            .stage(SplitStage(3))
            .stage(SplitStage(2))
            .build()
            .unwrap();
        assert_eq!(p.process(buf()).unwrap().len(), 6);
    }

    #[test]
    fn fan_out_then_drop_leaves_nothing() {
        let p = Pipeline::builder()
            .stage(SplitStage(4))
            .stage(DropStage)
            .build()
            .unwrap();
        assert!(p.process(buf()).unwrap().is_empty());
    }

    #[test]
    fn stage_output_conversions_round_trip() {
        let b = buf();
        assert_eq!(StageOutput::from(b.clone()).len(), 1);
        assert_eq!(StageOutput::from(vec![b.clone(), b.clone()]).len(), 2);
        assert_eq!(StageOutput::from(Vec::<MediaBuffer>::new()).len(), 0);
        assert_eq!(StageOutput::from(Some(b.clone())).len(), 1);
        assert_eq!(StageOutput::from(None::<MediaBuffer>).len(), 0);

        assert_eq!(StageOutput::One(b.clone()).into_vec().len(), 1);
        assert!(StageOutput::One(b.clone()).into_one().is_some());
        assert!(StageOutput::Many(vec![b.clone()]).into_one().is_some());
        assert!(StageOutput::Many(vec![b.clone(), b.clone()])
            .into_one()
            .is_none());

        assert_eq!(
            StageOutput::Many(vec![b.clone(), b.clone()]).iter().count(),
            2
        );
        assert_eq!(StageOutput::One(b.clone()).iter().count(), 1);
        assert_eq!(StageOutput::None.iter().count(), 0);
        assert_eq!(StageOutput::Many(vec![b.clone(), b]).total_bytes(), 64);
    }

    #[test]
    fn frame_count_advances_across_calls() {
        let spy = Arc::new(CountingContext::default());
        let p = Pipeline::builder().stage_arc(spy.clone()).build().unwrap();
        p.process(buf()).unwrap();
        p.process(buf()).unwrap();
        p.process(buf()).unwrap();
        assert_eq!(*spy.seen.lock().unwrap(), vec![1, 2, 3]);
    }

    #[derive(Debug, Default)]
    struct CountingContext {
        seen: Mutex<Vec<u64>>,
    }

    impl Stage for CountingContext {
        fn name(&self) -> &'static str {
            "counting-context"
        }
        fn process(&self, buf: MediaBuffer, ctx: &StageContext<'_>) -> Result<StageOutput> {
            self.seen.lock().unwrap().push(ctx.frame_count);
            Ok(StageOutput::One(buf))
        }
    }
}
