//! Streaming pipeline execution — concurrent stages over bounded queues.
//!
//! [`Pipeline::process`](super::Pipeline::process) runs the stages *sequentially*
//! for one frame at a time. [`StreamPipeline`] instead runs **every stage on its
//! own thread**, connected by **bounded** channels, so while stage 2 works on
//! frame *n*, stage 1 is already on frame *n+1* — true pipeline parallelism.
//!
//! - **Bounded queues** between stages give natural producer/consumer flow: a
//!   fast stage can't outrun a slow one, because a full queue makes its `send`
//!   block (the queue capacity is the buffering budget).
//! - **Backpressure is real.** Before a stage processes a frame it derives
//!   generic [`LoadMetrics`](super::LoadMetrics) from its live counters and asks
//!   the caller's [`BackpressurePolicy`](super::BackpressurePolicy) what to do —
//!   `ShedLoad` drops the frame, `Pause` waits. Core still never interprets the
//!   numbers; the policy (in a higher layer) decides.
//! - **Metrics** ([`StageMetrics`]) are fed exactly as in `process`.
//! - **Multi-source**: several input streams are muxed into the first queue.
//!
//! # Threads, not tasks
//!
//! Stages are CPU-bound, so each one gets a thread and the whole run is an
//! ordinary blocking call. That removes the async runtime from the library
//! entirely — a runtime is a large dependency to impose on every consumer for
//! work that never awaits anything. A caller who wants this off the current
//! thread can put it on one; a caller inside a runtime can hand it to whatever
//! blocking pool that runtime provides.
//!
//! # Example
//!
//! ```
//! # use kc_core::pipeline::{StreamPipeline, PassthroughStage};
//! # use kc_core::buffer::MediaBuffer;
//! # use kc_core::types::MediaType;
//! let f = || MediaBuffer::builder(MediaType::Video).data(vec![0u8; 16]).build().unwrap();
//! let sp = StreamPipeline::builder()
//!     .capacity(32)             // bounded queue depth between stages
//!     .stage(PassthroughStage)
//!     .build()
//!     .unwrap();
//!
//! // Two sources, muxed into the pipeline, run concurrently through the stage.
//! let out = sp.run_to_vec(vec![vec![f(), f()], vec![f()]]).unwrap();
//! assert_eq!(out.len(), 3);
//! ```

use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{
    BackpressureDecision, BackpressurePolicy, NoBackpressure, PipelineMetrics, Stage, StageContext,
    StageMetrics, StageOutput, StreamFormat,
};
use crate::buffer::MediaBuffer;
use crate::error::{PipelineError, Result};
use crate::types::SampleFormat;

/// Nanoseconds since `started`, or `None` when the run is not timing stages.
fn elapsed_ns(started: Option<Instant>) -> Option<u64> {
    started.map(|t| t.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64)
}

/// Default bounded-queue capacity between stages.
const DEFAULT_CAPACITY: usize = 64;
/// How long a `Pause` decision backs off before re-checking.
const PAUSE_BACKOFF: Duration = Duration::from_micros(100);

/// A pipeline that runs its stages concurrently over bounded queues.
pub struct StreamPipeline {
    name: Arc<str>,
    stages: Vec<Arc<dyn Stage>>,
    metrics: Vec<StageMetrics>,
    capacity: usize,
    format: StreamFormat,
    measure_latency: bool,
    policy: Mutex<Box<dyn BackpressurePolicy>>,
}

impl std::fmt::Debug for StreamPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamPipeline")
            .field("name", &self.name)
            .field(
                "stages",
                &self.stages.iter().map(|s| s.name()).collect::<Vec<_>>(),
            )
            .field("capacity", &self.capacity)
            .field("format", &self.format)
            .finish()
    }
}

impl StreamPipeline {
    /// Start building a streaming pipeline.
    pub fn builder() -> StreamPipelineBuilder {
        StreamPipelineBuilder::new()
    }

    /// The bounded-queue capacity between stages.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The format this pipeline was built for, if one was declared.
    #[must_use]
    pub const fn format(&self) -> StreamFormat {
        self.format
    }

    /// Snapshot the per-stage metrics gathered so far.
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

    /// Start every stage, handing each the stream format.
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

    /// Run the pipeline to completion over one or more sources, muxed into the
    /// first stage, and collect the output.
    ///
    /// Each stage runs on its own thread, joined by bounded channels; sources
    /// are fed by concurrent producer threads. Returns once every source is
    /// exhausted and all frames have drained through. A stage that errors on a
    /// frame drops that frame (counted in metrics) and keeps running — one bad
    /// frame doesn't tear down the stream.
    ///
    /// This blocks the calling thread until the run finishes.
    pub fn run_to_vec(&self, sources: Vec<Vec<MediaBuffer>>) -> Result<Vec<MediaBuffer>> {
        let n = self.stages.len();
        if n == 0 {
            return Err(PipelineError::Empty.into());
        }

        // n+1 bounded channels: chan[0] feeds stage 0, chan[i] feeds stage i,
        // chan[n] is the output. Wrapped in Option so receivers can be moved out.
        let mut txs = Vec::with_capacity(n + 1);
        let mut rxs = Vec::with_capacity(n + 1);
        for _ in 0..=n {
            let (tx, rx) = sync_channel::<MediaBuffer>(self.capacity);
            txs.push(Some(tx));
            rxs.push(Some(rx));
        }

        let output_rx = rxs[n].take().expect("output receiver present");

        // Scoped threads borrow `self`, so the stages, metrics and policy need
        // no refcounting to cross the boundary.
        let out = std::thread::scope(|scope| {
            for i in 0..n {
                let stage: &dyn Stage = self.stages[i].as_ref();
                let m = &self.metrics[i];
                let policy = &self.policy;
                let name: &str = &self.name;
                let format = self.format;
                let capacity = self.capacity;
                let timed = self.measure_latency;
                let rx = rxs[i].take().expect("stage input receiver present");
                let tx = txs[i + 1].clone().expect("downstream sender present");

                scope.spawn(move || {
                    let started_at = Instant::now();
                    for (seen, frame) in rx.into_iter().enumerate() {
                        // Frame numbers start at 1, as in the sequential
                        // pipeline, so a stage sees the same value either way.
                        let frame_count = seen as u64 + 1;
                        m.record_in(frame.len() as u64);

                        // Generic backpressure check: the stage's own load, plus
                        // the queue capacity, handed to the caller's policy.
                        let mut load = m.to_load_metrics();
                        load.queue_capacity = capacity.min(u32::MAX as usize) as u32;
                        let decision = {
                            let mut guard = policy.lock().unwrap_or_else(|e| e.into_inner());
                            guard.decide(&load)
                        };
                        match decision {
                            BackpressureDecision::ShedLoad { .. } => {
                                m.record_out(0, 0, None); // shed under pressure
                                continue;
                            }
                            BackpressureDecision::Pause => std::thread::sleep(PAUSE_BACKOFF),
                            BackpressureDecision::Proceed => {}
                        }

                        // A frame that carries its own format wins over nothing
                        // declared, exactly as in the sequential pipeline.
                        let ctx = StageContext {
                            pipeline_name: name,
                            frame_count,
                            started_at,
                            format: if format.is_known() {
                                format
                            } else {
                                StreamFormat::from_meta(frame.meta())
                            },
                        };

                        let started = timed.then(Instant::now);
                        let produced = match stage.process(frame, &ctx) {
                            Ok(v) => v,
                            Err(_) => {
                                m.record_out(0, 0, elapsed_ns(started));
                                continue;
                            }
                        };
                        m.record_out(
                            produced.len() as u64,
                            produced.total_bytes(),
                            elapsed_ns(started),
                        );

                        match produced {
                            StageOutput::None => {}
                            StageOutput::One(b) => {
                                if tx.send(b).is_err() {
                                    return; // downstream closed — stop
                                }
                            }
                            StageOutput::Many(v) => {
                                for b in v {
                                    if tx.send(b).is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                });
            }

            // Keep the input sender; drop every other original so each channel
            // closes once the thread feeding it finishes (each stage thread
            // holds its own clone).
            let input_tx: SyncSender<MediaBuffer> = txs[0].clone().expect("input sender present");
            txs.clear();

            // Mux sources: one producer thread per source, all into queue 0.
            for src in sources {
                let tx = input_tx.clone();
                scope.spawn(move || {
                    for frame in src {
                        if tx.send(frame).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(input_tx); // our copy gone → chan[0] closes when feeders finish

            // Drain the output as it arrives. Scoped threads are joined when
            // this closure returns, so there is nothing to await by hand.
            output_rx.into_iter().collect::<Vec<_>>()
        });

        Ok(out)
    }
}

/// Builder for [`StreamPipeline`].
pub struct StreamPipelineBuilder {
    name: String,
    stages: Vec<Arc<dyn Stage>>,
    capacity: usize,
    format: StreamFormat,
    measure_latency: bool,
    policy: Box<dyn BackpressurePolicy>,
}

impl StreamPipelineBuilder {
    fn new() -> Self {
        Self {
            name: "stream".into(),
            stages: Vec::new(),
            capacity: DEFAULT_CAPACITY,
            format: StreamFormat::Unknown,
            measure_latency: false,
            policy: Box::new(NoBackpressure),
        }
    }

    /// Name the pipeline (shows up in `StageContext`).
    #[must_use]
    pub fn name(mut self, n: impl Into<String>) -> Self {
        self.name = n.into();
        self
    }

    /// Set the bounded-queue capacity between stages (the buffering budget).
    #[must_use]
    pub fn capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity.max(1);
        self
    }

    /// Declare what the stream is, so stages can configure themselves once.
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

    /// Time every stage on every frame. Off by default; see
    /// [`PipelineBuilder::measure_latency`](super::PipelineBuilder::measure_latency).
    #[must_use]
    pub fn measure_latency(mut self, on: bool) -> Self {
        self.measure_latency = on;
        self
    }

    /// Append a stage.
    #[must_use]
    pub fn stage(mut self, s: impl Stage + 'static) -> Self {
        self.stages.push(Arc::new(s));
        self
    }

    /// Append a stage already behind an `Arc`.
    #[must_use]
    pub fn stage_arc(mut self, s: Arc<dyn Stage>) -> Self {
        self.stages.push(s);
        self
    }

    /// Install a caller-supplied backpressure policy. The policy lives in the
    /// caller's layer and decides what the generic load numbers mean.
    #[must_use]
    pub fn policy(mut self, p: impl BackpressurePolicy + 'static) -> Self {
        self.policy = Box::new(p);
        self
    }

    /// Finish building.
    pub fn build(self) -> Result<StreamPipeline> {
        if self.stages.is_empty() {
            return Err(PipelineError::Empty.into());
        }
        let name: Arc<str> = Arc::from(self.name.as_str());
        let metrics = (0..self.stages.len())
            .map(|_| StageMetrics::new())
            .collect();
        Ok(StreamPipeline {
            name,
            stages: self.stages,
            metrics,
            capacity: self.capacity,
            format: self.format,
            measure_latency: self.measure_latency,
            policy: Mutex::new(self.policy),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::{CounterStage, DropStage, PassthroughStage};
    use crate::types::MediaType;

    fn frame(size: usize) -> MediaBuffer {
        MediaBuffer::builder(MediaType::Video)
            .data(vec![0u8; size])
            .build()
            .unwrap()
    }

    #[test]
    fn single_source_flows_through() {
        let sp = StreamPipeline::builder()
            .stage(PassthroughStage)
            .build()
            .unwrap();
        let out = sp.run_to_vec(vec![vec![frame(16), frame(16)]]).unwrap();
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn sources_are_muxed() {
        let sp = StreamPipeline::builder()
            .capacity(4)
            .stage(PassthroughStage)
            .build()
            .unwrap();
        let out = sp
            .run_to_vec(vec![
                vec![frame(8), frame(8)],
                vec![frame(8)],
                vec![frame(8), frame(8), frame(8)],
            ])
            .unwrap();
        assert_eq!(out.len(), 6);
    }

    #[test]
    fn stages_run_in_series() {
        let counter = Arc::new(CounterStage::new());
        let sp = StreamPipeline::builder()
            .stage(PassthroughStage)
            .stage_arc(counter.clone())
            .build()
            .unwrap();
        let out = sp.run_to_vec(vec![vec![frame(4); 5]]).unwrap();
        assert_eq!(out.len(), 5);
        assert_eq!(counter.count(), 5);
    }

    #[test]
    fn a_dropping_stage_yields_nothing() {
        let sp = StreamPipeline::builder().stage(DropStage).build().unwrap();
        let out = sp.run_to_vec(vec![vec![frame(4); 3]]).unwrap();
        assert!(out.is_empty());
        assert_eq!(sp.metrics().total_dropped(), 3);
    }

    #[test]
    fn a_queue_smaller_than_the_stream_still_drains() {
        // Capacity 1 with many more frames than that: every send blocks until
        // the next stage takes one, which is the whole point of a bounded queue.
        let sp = StreamPipeline::builder()
            .capacity(1)
            .stage(PassthroughStage)
            .stage(PassthroughStage)
            .build()
            .unwrap();
        let out = sp.run_to_vec(vec![vec![frame(4); 64]]).unwrap();
        assert_eq!(out.len(), 64);
    }
}
