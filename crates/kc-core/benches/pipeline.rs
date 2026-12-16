//! What one frame costs to walk a pipeline, per stage.
//!
//! The other benches measure the pool. None of them measure the thing every
//! frame actually goes through: `Pipeline::process`. That matters because the
//! per-stage overhead is paid on every frame of every stream, so at 48 kHz with
//! small audio buffers it is not a rounding error — it is the work.
//!
//! The stages here do nothing at all (`PassthroughStage` returns its input), so
//! whatever this reports is pure framework cost. Sweeping the stage count
//! separates the fixed per-frame cost from the marginal per-stage cost: the
//! slope is what each extra stage adds, the intercept is what the pipeline
//! charges before any stage runs.

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
use kc_core::buffer::MediaBuffer;
use kc_core::pipeline::{PassthroughStage, Pipeline};
use kc_core::types::{CodecId, MediaType, Timebase, Timestamp};

/// A small audio-shaped frame: 512 stereo f32 samples is a typical callback.
const FRAME_BYTES: usize = 512 * 2 * 4;

fn frame() -> MediaBuffer {
    MediaBuffer::builder(MediaType::Audio)
        .codec(CodecId::Aac)
        .pts(Timestamp::new(0))
        .timebase(Timebase::AUDIO_48K)
        .data(vec![0x5A_u8; FRAME_BYTES])
        .build()
        .expect("frame")
}

fn bench_pipeline(c: &mut Criterion) {
    let mut group = c.benchmark_group("pipeline_process");

    for (timed, label) in [(false, "stages"), (true, "stages_timed")] {
        for stages in [1_usize, 2, 4, 8] {
            let mut b = Pipeline::builder().name("bench").measure_latency(timed);
            for _ in 0..stages {
                b = b.stage(PassthroughStage);
            }
            let pipeline = b.build().expect("pipeline");

            // One frame, reused: `MediaBuffer` is refcounted, so cloning it is the
            // cheap part and does not pollute the measurement with allocation.
            let f = frame();

            group.bench_with_input(BenchmarkId::new(label, stages), &stages, |bencher, _| {
                bencher.iter(|| {
                    let out = pipeline.process(black_box(f.clone()));
                    black_box(out.expect("process"))
                })
            });
        }
    }

    group.finish();
}

criterion_group!(benches, bench_pipeline);
criterion_main!(benches);
