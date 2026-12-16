# Changelog

All notable changes to `@kryxjs/core` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [2.0.0] — 2026-12-16

**The boundary release.** `@kryxjs/core` advertised zero-copy buffers and
delivered them in Rust only: every crossing into JavaScript copied the payload
in and copied it out again. A round trip of a 1 MB frame took 1.674 ms, twelve
times what it costs to copy the same megabyte in plain JavaScript. This release
is mostly about closing that gap, and about the dependencies the "foundational"
package was carrying on behalf of everything above it.

Breaking, and worth reading before upgrading: `Stage::process` is synchronous
and returns `StageOutput`; `Pipeline::process` and `StreamPipeline::run_to_vec`
are no longer `async`; `Stage::on_start` takes the stream format; the GPU and
Zig FFI modules are gone; per-stage latency timing is off unless asked for.

### Fixed
- **The exported `VERSION` said `0.7.0`** while the package was `1.0.0`. It is
  generated from nothing and was simply never updated; it now matches.
- **A frame larger than `MAX_BUFFER_SIZE` killed the Node process.** The
  bindings used `.expect()` and the release profile set `panic = "abort"`, so
  what should have been a catchable error aborted the runtime. Both are gone:
  oversized input now throws a JavaScript exception.
- **Native memory was invisible to the garbage collector.** Nothing told V8
  that a wrapper object was holding a megabyte, so it was in no hurry to
  collect one, and memory grew without bound. Every frame now reports its
  payload with `adjust_external_memory`. A loop over 4 MB frames that yields to
  the event loop holds flat at 316 MB where it used to grow until it was
  killed.

### Added
- **`MediaBuffer.data()` is now a view, not a copy.** It borrows the frame's own
  memory and holds a refcounted handle so the bytes outlive the view. Reading a
  1 MB frame went from **790 us to 1.63 us** — it no longer depends on the size
  of the frame at all.
- **`copyInto(dest)`** — one copy into a buffer you already own, no allocation,
  so a loop can reuse one destination. **`toOwnedBuffer()`** for an independent
  copy, which is also what to use on a runtime without external buffer support.
- **`dispose()`**, and `Symbol.dispose` so `using` works. A loop that never
  yields gives V8 no chance to collect anything: 2000 frames of 4 MB in a tight
  loop grew to 6 GB and were killed. The same loop calling `dispose()` holds at
  **53 MB**.
- **`StreamFormat` on the pipeline and in `StageContext`.** A filter has to know
  the sample rate — 10 ms of attack is a different number of samples at 44.1 kHz
  than at 192 kHz. Until now the rate was reachable only from a frame's optional
  metadata, so stages computed their coefficients blind. Declare it with
  `PipelineBuilder::audio(rate, channels, format)`, read it in `on_start`, and
  a frame that carries its own metadata still reports it when nothing was
  declared.
- `audioWithFormat` / `videoWithFormat` factories, so a frame crossing from
  JavaScript can carry its format instead of losing it.
- `slice`, `cloneHandle` and `refCount` on the JavaScript side — the refcounting
  that Rust always had, finally visible from the SDK.
- `Bytes::try_into_vec` / `MediaBuffer::try_reclaim`, for a Rust pipeline that
  wants its allocations back.
- `StageMetricsSnapshot::latency_samples` and `latency_measured()`, which
  distinguish "never timed" from "took no time".

### Changed
- **Zero third-party dependencies.** The core compiled 35 crates; it now
  compiles none. Five of the twelve direct ones (`anyhow`, `arc-swap`,
  `crossbeam-channel`, `smallvec`, `bytemuck`) were declared and used in no
  line of the crate. The rest were replaced with code in this repository:
  `bytes` by a `Bytes`/`BytesMut` of our own, `bitflags` by a written-out
  `FrameFlags`, `thiserror` by hand-written `Display` and `Error` impls,
  `parking_lot` by `std::sync`, and `async-trait` and `tokio` by the change
  below. `serde` remains, opt-in and off by default.
- **Stages are synchronous and return `StageOutput`.** Over eight stages that
  do nothing, the old shape cost 49.7 ns each; synchronous with a `Vec` costs
  33.2 ns; synchronous returning `StageOutput` costs **2.7 ns**. Most of it was
  never the `async` — it was allocating a `Vec` per stage per frame to carry
  what is almost always one buffer. Decoding and filtering are CPU work and
  never awaited anything; real I/O in `kc_core::io` is still asynchronous.
- **`StreamPipeline` runs its stages on threads**, over `std` bounded channels,
  and `run_to_vec` is an ordinary blocking call.
- **Per-stage latency timing is off by default.** Two clock reads per stage per
  frame measured 48 ns, more than the dispatch and the counters together, for a
  statistic most runs never read. Frame and byte counters are always kept. Turn
  timing on with `measure_latency(true)`.
- Together, a frame through 8 stages went from **1077 ns to 356 ns** (3.0x), and
  a round trip of a 1 MB frame from **1.674 ms to 543 us** (3.1x).
- Clippy runs with `all = "deny"` and `dead_code` is denied rather than
  allowed, so the crate no longer hides unused surface. CI did not run clippy
  or `cargo fmt` at all; it now runs both, plus the boundary benchmark as a
  smoke test.

- **The test suite's mock of the native addon never ran.** `__tests__/setup.ts`
  patched `require()` to substitute a pure-JavaScript addon so that tests would
  not need Rust built, but `src/index.ts` loads the addon through a static
  `import` that Vite resolves itself, so the patch was never reached — every
  test has been running against the real binary, and the CI step that builds it
  is labelled "needed by Vitest". A second, unreferenced copy of the same mock
  sat in `__tests__/__mocks__/native.ts`. Both are removed; the suite now says
  that it tests the real addon and fails with an explanation when it is
  missing.

- **`version_constant_set` could not fail.** It asserted that a compile-time
  constant was non-empty, which the compiler proves, so it tested nothing —
  caught by a newer clippy than the one the project pins. Replaced with
  `version_is_the_same_everywhere`, which checks the Cargo version against
  `package.json` and against `src/index.ts`, the drift that actually shipped.
  `scripts/sync-versions.js` never touched `src/index.ts`; it does now.
- **CI's lint gate ignored the pinned toolchain.** The job installed
  `dtolnay/rust-toolchain@stable`, which overrides `rust-toolchain.toml`, so
  the gate moved whenever clippy added a lint and a contributor's green local
  run meant nothing. It now runs on the pinned 1.90.0, with a separate
  advisory job on current stable that reports new lints without blocking. That
  advisory job earned its place on its first run, flagging a `map_or` that was
  really an `unwrap_or` in `realtime` — without turning it into a failed
  build.
- **`rust-version` claimed 1.80** while the code used `Waker::noop()`, which
  needs 1.85, and nothing ever built on 1.80 to notice. It now states 1.90,
  the version actually compiled and gated.

### Removed
- **`buffer::gpu` — 500 lines, and its only backend was `CpuFallbackBackend`**,
  which is the CPU pretending to be a GPU. Kryx is built to run well on a
  machine with no graphics card, and an abstraction with nothing behind it is
  not a foundation for one. `GpuBuffer`, `GpuBackend`, `GpuError`,
  `CpuFallbackBackend`, `best_backend`, `WgpuBackend` and the `gpu-wgpu`
  feature are gone, with the optional `wgpu` and `pollster` dependencies.
- **`ffi` — the Rust-to-Zig bridge**, 255 lines whose default path was internal
  stubs, for Zig modules that were never built. The `link-zig` feature is gone
  with it.
- `trace-spans` and the `tracing` dependency. `MetricsSink` already reports what
  the spans did, without a crate.

### Measured on
Linux x64, Node 22, release build. Every figure above is reproducible with
`node bench/boundary.cjs` and `cargo bench -p kc-core`.

### A thing that was tried and removed
Drawing each frame's allocation from the recycling pool and returning it at
finalize made the crossing **worse** — 530 us to 586 us at 1 MB, and 1.27 us to
3.00 us at 1 KB. A frame's memory comes back only when V8 collects its wrapper,
long after the next frames have asked for theirs, so the pool is empty exactly
when it is needed. It is not in the release.

---

## [1.0.0] — 2026-11-19

**Stable release — API freeze.** `kc-core` now follows Semantic Versioning; the
public surface re-exported from the crate root is covered by the `1.x`
compatibility guarantee. See `STABILITY.md`.

The API was validated against a real consumer (`@kryxjs/dsp`, which exercises
`Stage` / `Pipeline` / `StageRegistry` end to end) before freezing.

### Changed
- Public enums that will grow across `1.x` are now `#[non_exhaustive]`:
  `GpuError`, `FrameMeta`, `ClockSource`, `ZigResult` (joining the error and
  type enums already marked). Match them with a `_ => …` arm.
- `StageMetrics::record_in` / `record_out` are now `pub(crate)` — they are
  pipeline-internal recorders, never part of the public API. Reading metrics is
  unchanged (`snapshot`, `PipelineMetrics`, `MetricsSink`).

### Stability
- Added `STABILITY.md` (what `1.x` guarantees, the `#[non_exhaustive]` list,
  MSRV `1.80`, deprecation policy).

### Notes
- Enums kept deliberately exhaustive: `ConfigValue`, `JitterPush`,
  `BackpressureDecision`, `SeekMode` — you can match them without a wildcard.
- No functional/behavioural changes; this release is about the stability
  contract.

---

## [0.7.0] — 2026-10-28

**Stage plugin registry — Phase 6 under way.** The same extensible pattern the
codec registry uses, now for pipeline stages: assemble a pipeline from named,
third-party stages described by configuration instead of hard-coded types.

### Added
- **`StageRegistry`** — maps a stage name to a factory. `register(name, factory)`,
  `build(name, &config)`, `contains`, `names`, `len`. Cloning is cheap (factories
  behind `Arc`), so a configured registry is shareable across threads.
- **`StageRegistry::build_pipeline(&[(name, config)])`** — assembles a whole
  `Pipeline` from an ordered list of names + configs. This is what lets a pipeline
  be described by a file or request rather than hard-coded.
- **`StageConfig` + `ConfigValue`** — a generic parameter bag (`Str`/`Int`/`Float`/
  `Bool`) handed to a factory, with typed accessors (`str`/`int`/`float`/`bool`;
  `int` promotes to `float`). Core carries config without interpreting it — the
  stage decides what the values mean.
- `PipelineError::UnknownStage { name }` for a build against an unregistered name.

### Design
- Core never knows what a registered stage does — only how to map a name to a
  factory and pass a generic config. Third parties extend the pipeline without
  touching core, the same mechanism-not-policy boundary as the rest of the crate.

## [0.6.0] — 2026-10-21

**Real GPU backend behind a feature — Phase 4 deepens.** The `GpuBuffer`
abstraction from 0.4.0 now has a real backend over `wgpu` (Vulkan / Metal /
D3D12 / WebGPU), opt-in and never required. The CPU fallback stays the default,
so the crate builds and tests with no GPU.

### Added
- **`WgpuBackend`** (feature `gpu-wgpu`) — implements `GpuBackend` over `wgpu`:
  device buffers, `write_buffer` uploads, staging-buffer readback that blocks on
  `device.poll(Wait)`. The synchronous trait bridges wgpu's async via `pollster`.
- **`best_backend()`** — returns the best available backend as a trait object:
  tries `WgpuBackend` when the feature is on (falls back to CPU if no adapter),
  otherwise the CPU backend. **Call sites never change** — only the backend
  behind the handle does. This is the whole point of the 0.4.0 abstraction paying
  off: a real GPU swaps in without touching any code that uses `GpuBuffer`.

### Notes
- `gpu-wgpu` is **off by default**: zero new dependencies and zero cost unless
  enabled. Build it on a GPU machine with `cargo build --features gpu-wgpu`.
- The wgpu code is written against **wgpu 0.20 + pollster 0.3**; wgpu's API moves
  between releases, so a newer wgpu may need a small tweak at device creation and
  buffer mapping (noted in the module). The `GpuBackend` contract is stable.
- Multi-language direction: `wgpu` is a Rust crate that drives Vulkan/Metal/D3D12.
  It's the first real GPU backend — the path to codec reuse (C/C++ libs via FFI)
  and Zig-as-build-tool follows the same opt-in, measured pattern.

## [0.5.0] — 2026-10-21

**Real-time primitives — Phase 5 under way.** Low-latency building blocks, all
generic, clock-agnostic, and testable without sleeping.

### Added
- **`JitterBuffer`** — a presentation-timestamp reorder buffer. Frames arriving
  out of order are held in a min-heap by `pts` and released in order once the
  buffer primes to a target depth, then continuously. A frame whose `pts` is at
  or before the last released one is dropped as too late (`dropped_late()`); a
  full buffer reports `JitterPush::Full`.
- **`BitrateEstimator`** — sliding-window bits/second. The caller supplies the
  clock (seconds) per sample, so it's deterministic; samples older than the
  window are evicted. Reports `bits_per_sec()` and `bytes_in_window()`.
- **`RealtimePolicy`** — a `BackpressurePolicy` that sheds when a per-frame
  latency budget is blown or the queue nears full. Concrete *timing* logic (no
  codec specifics), so it ships in core; perceptual/R-D dropping still belongs in
  a codec layer reading the generic metrics.

### Performance / cleanup
- `JitterBuffer` pre-sizes its heap to `capacity`, so it never reallocates during
  steady operation; hot accessors are `#[inline]`.
- Priming semantics fixed: once a jitter buffer reaches target depth it releases
  continuously instead of re-buffering to target on every pop.

### Notes
- RTP / WebRTC-friendly types are deferred (network-interop concerns) to keep
  core transport-agnostic. The primitives here carry no codec or transport
  knowledge — same boundary as the rest of the pipeline.

## [0.4.0] — 2026-10-20

**Observability finished + GPU foundation laid.** Phase 3 reaches completion and
Phase 4 opens with a backend-agnostic GPU buffer that runs today on a CPU
fallback — no graphics dependencies pulled in.

### Added — Phase 3 (Observability, complete)
- **Latency spread / jitter** — `StageMetrics` now tracks per-frame latency min
  and max (atomics). `StageMetricsSnapshot` gains `min_latency_ms()`,
  `max_latency_ms()`, and `jitter_ms()` (max − min). Pure drops (latency 0) are
  excluded so they don't collapse the minimum.
- **`MetricsSink` trait** — a caller-supplied export destination. `PipelineMetrics::export(&mut sink)`
  walks each stage into the sink and flushes; the sink decides the wire format
  (Prometheus, StatsD, logs). Core emits, never depends on an exporter — the same
  mechanism-not-policy boundary as backpressure.

### Added — Phase 4 (GPU primitives, foundation)
- **`GpuBuffer`** — an RAII handle to an opaque device buffer, freed on drop.
  `alloc`, `from_slice`, `upload`, `download`, `len`, `handle`, `backend_name`.
- **`GpuBackend` trait** — the alloc/upload/download/free contract a real backend
  (Vulkan/Metal/D3D12) implements later. Core owns the *architecture* of GPU
  memory, not any one API.
- **`CpuFallbackBackend`** — implements `GpuBackend` with host memory, so code
  written against `GpuBuffer` runs and is testable now with zero GPU present. A
  real backend swaps in without changing call sites.
- `GpuError` / `GpuResult` for the GPU surface.

### Notes
- Everything stays agnostic and zero-dependency: no `metrics` crate, no graphics
  crates. The exporter and the GPU backend are both caller/feature concerns that
  plug into core's traits. Phase 3 is complete; Phase 4 is under way.

## [0.3.0] — 2026-10-20

**Streaming execution — Phase 2 complete.** The headline change: a pipeline that
runs every stage concurrently over bounded queues, instead of one frame at a time.
This ties together everything from the 0.2.x line — `WorkerPool`, the backpressure
hook, and the metrics — into one working execution model.

### Added
- **`StreamPipeline`** + `StreamPipelineBuilder` — each stage runs as its own
  task, connected by **bounded** channels. While a downstream stage works on
  frame *n*, upstream is already on *n+1*: true pipeline parallelism, not
  sequential `process`. The queue `capacity` is the buffering budget between
  stages; a fast stage can't outrun a slow one.
- **Real backpressure.** Before processing each frame, a stage derives generic
  `LoadMetrics` from its live counters and asks the caller's `BackpressurePolicy`:
  `ShedLoad` drops the frame, `Pause` backs off. The policy from 0.2.6 is no
  longer theoretical — it now governs a running pipeline.
- **Multi-source.** `run_to_vec(sources)` muxes several input streams into the
  first stage via concurrent producer tasks.
- Per-stage metrics are fed exactly as in `Pipeline::process`, readable with
  `StreamPipeline::metrics()`.

### Changed / fixed
- Avoided a classic async pitfall in the stream executor: the backpressure
  decision is taken into a binding so the (non-`Send`) lock guard is dropped
  before any `.await` — the pipeline stays `Send` and spawnable.
- Minor cleanup in the executor's channel/receiver handling.

### Performance
- Concurrent stages overlap work across cores; a multi-stage pipeline no longer
  serializes on the slowest stage per frame. Bounded queues keep memory flat
  under load (the capacity caps in-flight frames), and `WorkerPool` gives each
  stage task its own lock-free pool.

### Notes
- `Pipeline` (sequential, one-frame `process`) stays as the simple path; nothing
  about it changed. `StreamPipeline` is the choice when throughput matters.

## [0.2.7] — 2026-10-19

**Phase 3 — Observability.** The pipeline now measures itself: per-stage metrics
filled as it runs, plus feature-gated tracing spans. Closes the loop opened in
0.2.6 — the backpressure hook finally has real numbers to read.

### Added
- `StageMetrics` — lock-free (atomic) per-stage counters: frames in/out/dropped,
  bytes in/out, cumulative latency. Recorded automatically inside `Pipeline::process`
  with no API change to any stage.
- `StageMetricsSnapshot` — an immutable readout with `mean_latency_ms()` and
  `fanout()` (output frames per input: 1.0 pass-through, <1 drop/merge, >1 split).
- `PipelineMetrics` — one snapshot per stage in order, with `frames_processed()`
  and `total_dropped()`. Returned by `Pipeline::metrics()`; `reset_metrics()` clears.
- `StageMetrics::to_load_metrics()` — turns real measurements into the generic
  `LoadMetrics` a `BackpressurePolicy` reads (connects Phase 3 → the 0.2.6 hook).
- `trace-spans` feature — emits a `tracing` span around every stage execution,
  via `.instrument()` (async-correct; the span is entered only while the future
  is polled). Off by default: zero cost when not enabled.

### Design
- Observability stays generic: core counts frames, bytes, and time — it never
  interprets them. What the numbers mean (quality, perceptual budget, R-D) is the
  caller's decision, in a higher layer. Metrics use `Relaxed` atomics (statistics,
  not synchronization) so a stage under `&self` records without a lock.

## [0.2.6] — 2026-10-08

**Pool threading model adopted + generic backpressure hook.** Resolves the open
Phase 2 question with the v0.2.5 benchmark result, and lays the core side of the
backpressure boundary — the mechanism, never the policy.

### Added
- `WorkerPool` — a `Send + Sync`, per-thread pooling handle. Each worker thread
  transparently uses its own `BufferPool` (backed by `thread_local!`), with no
  lock and no cross-thread sharing. This is the pattern the threading benchmark
  chose: a private pool per worker won at every frame size, while a shared
  `Arc<Mutex<BufferPool>>` lost to no pooling at all on small frames (the lock
  cost more than it saved). Unlike `SharedPool` (`Rc<RefCell<_>>`, single-thread),
  `WorkerPool` owns no data, so it *can* live inside a `Send + Sync` `Stage`.
- `LoadMetrics` — a generic, uninterpreted snapshot of stage load: queue depth
  and capacity, retained bytes, latency, dropped count, plus a `queue_depth_ratio()`
  helper. Built with chainable `with_*` setters.
- `BackpressurePolicy` trait + `BackpressureDecision` (`Proceed` / `ShedLoad { severity }`
  / `Pause`) + `NoBackpressure` null policy. A caller in a higher layer implements
  the policy; core only defines the trait and carries the verdict.
- `Stage::load() -> Option<LoadMetrics>` — default `None`, so every existing stage
  is unaffected. A stage with a queue or memory to report overrides it.

### Design
- **Core provides the mechanism, never the policy.** A codec that wants
  rate-distortion or perceptual (JND) control reads these generic saturation
  numbers and decides *inside the codec* what to prune or requantize. `kc-core`
  never learns what a dictionary atom or a perceptual threshold is — interpretation
  rises to the layer that has the knowledge (Kryx Rule 1 & 2). The sparse-matrix /
  R-D structures from the research notes belong in a future codec package, not here.

## [0.2.5] — 2026-08-16

**Threading benchmark + Phase 1 completion.** Measures how the pool should be
shared across concurrent workers (the open Phase 2 question), and adds the
memory-pressure knobs that finish Phase 1's pool surface.

### Added
- `benches/threading.rs` — Criterion benchmark comparing three ways to use the
  pool under `WORKERS` concurrent threads: `no_pool` (baseline, fresh alloc per
  frame — what a `Stage` does today), `arc_mutex` (one `Arc<Mutex<BufferPool>>`
  shared by all workers, with lock contention), and `thread_local` (a private
  pool per worker, no lock). The numbers decide whether core should ship a
  `Send + Sync` shared pool, a per-worker pool pattern, or leave the pool
  single-threaded — resolving the v0.2.2 finding with measurement, not guesswork.
- `BufferPool::shrink_to(max_per_bucket)` — cap every bucket to at most `max`
  retained buffers, freeing the rest. The companion to `memory_used()`: shed
  footprint under memory pressure without clearing the pool entirely.
- `BufferPool::shrink_to_bytes(budget)` — drop whole buffers, largest bucket
  first, until retained memory is at or below `budget` bytes.

### Notes
- `shrink_to` / `shrink_to_bytes` complete Phase 1 (Buffer foundation): the pool
  now covers acquire/recycle, pre-warm, RAII, stats, memory observability, and
  memory-pressure relief. `PoolConfig` (configurable buckets) remains the only
  planned Phase 1 item, deferred until a real use case needs non-default buckets.
- Run `cargo bench --bench threading` to see the concurrency numbers on your
  hardware; the right threading model is machine- and workload-dependent, so the
  bench is the tool for deciding, shipped alongside the honest trade-off notes.

## [0.2.4] — 2026-08-14

**Phase 1 hardening + roadmap restructure.** Strengthens the buffer-pool
foundation with pre-warming and memory observability, and reorganizes the roadmap
around phases instead of version numbers.

### Added
- `BufferPool::reserve(size, count)` — pre-warm the pool by allocating `count`
  buffers sized for `size`, so a pipeline's first acquires are hits instead of
  misses (pay the allocation + page-fault cost at startup, not on the first
  frames). Respects the per-bucket cap; ignores sizes above the largest bucket.
- `BufferPool::memory_used()` — total bytes currently retained by pooled buffers,
  for footprint observability (distinct from `pooled_count()` and the hit-rate
  stats).

### Changed
- **Roadmap restructured into phases.** `docs/ROADMAP.md` now describes phases of
  evolution (Buffer foundation, Pipeline & execution, Observability, GPU, Real-time,
  Stability) with each shipped item annotated by the version it landed in, rather
  than a version-by-version list. Versions are a consequence of releases; the phase
  is what the work builds toward. Also removed duplicate v0.4/v0.5 sections the old
  structure had accumulated.

### Notes
- Phase 1 (Buffer foundation) is now feature-complete for the pool's core: still
  open are `PoolConfig` (configurable buckets) and `shrink_to()` (shed memory
  under pressure), both marked planned.

## [0.2.3] — 2026-08-13

**API polish — closes the 0.2.x series.** No new mechanics; makes the buffer-pool
surface pleasant to use and adds the ergonomic RAII layer deferred in 0.2.0.

### Added
- `PoolGuard` + `acquire_guard(pool, size)` — an RAII wrapper that derefs to the
  underlying `BytesMut` and recycles itself on drop, so scope-based use never
  forgets to recycle. `PoolGuard::into_inner()` opts out (takes ownership, no
  recycle) when the buffer must outlive the guard. This is the layer over the
  explicit `acquire` / `recycle` primitive, promised in 0.2.0.

### Changed
- Pool types are now re-exported at the crate root: `kc_core::BufferPool`,
  `PoolStats`, `SharedPool`, `shared_pool`, `PoolGuard`, `acquire_guard` — no
  need to reach into `kc_core::buffer::*`. The explicit primitive and the
  `MediaBufferMut` freeze routes are unchanged.

### The 0.2.x series
- **0.2.0** — `BufferPool` + Criterion benchmarks (pool wins ~4×–830×).
- **0.2.1** — pool integrated into `MediaBufferMut` (copy+recycle and zero-copy
  freeze routes).
- **0.2.2** — end-to-end decoder-loop validation (~99% hit rate; found that
  `SharedPool` is single-threaded, an input to v0.3's threading decision).
- **0.2.3** — API polish + RAII guard (this release).

## [0.2.2] — 2026-08-12

**End-to-end pool validation.** Adds a decoder-shaped benchmark that measures the
`BufferPool` the way a real decoder uses it — a sequence of frames, each built,
written, and `freeze()`d — rather than in isolation.

### Added
- `benches/decoder_loop.rs` — Criterion benchmark comparing pooled vs. poolless
  `MediaBufferMut` over a run of frames at several sizes, and a `hit_rate` report
  showing the pool's steady-state reuse fraction via `PoolStats`.

### Notes
- Confirms the pool reaches ~99% hit rate for a steady frame size (one initial
  miss, then reuse). The end-to-end win is smaller than the isolated micro-bench
  because `freeze()` still copies scratch → owned `Bytes` — a real cost the pool
  does not remove. This is the honest, decoder-shaped number.
- **Architectural finding:** `SharedPool` is `Rc<RefCell<_>>` (single-threaded),
  so it cannot be a field of a `Stage` (which is `Send + Sync`). The pool is used
  synchronously here, modeling one decoder worker. Whether v0.3 needs a
  thread-local pool, a `Send + Sync` pool, or leaves this as-is is a decision to
  make with numbers, not preemptively — no architecture was changed to fit the
  benchmark.

## [0.2.1] — 2026-08-11

**`BufferPool` integration into `MediaBufferMut`.** The pool from 0.2.0 is now
wired into the growable write buffer, so decoders and stages can recycle their
scratch allocations. No existing API changes — the poolless path is untouched.

### Added
- `MediaBufferMut::with_pool(pool, media_type, capacity)` — draw the scratch
  allocation from a `BufferPool` instead of allocating fresh.
- `MediaBufferMut::freeze_zero_copy()` — freeze with **no copy**, converting the
  scratch directly into shared `Bytes` (the resulting `MediaBuffer` owns the
  allocation; nothing returns to the pool).
- `SharedPool` (`Rc<RefCell<BufferPool>>`) type alias + `shared_pool()` helper
  for single-threaded, per-stage pool sharing.

### Changed
- `MediaBufferMut::freeze()` now recycles its scratch back to the pool (when the
  buffer was created via `with_pool`), after copying the bytes out. Behavior for
  buffers created with `with_capacity` (no pool) is unchanged.

### Notes
- Two freeze routes let the caller pick by data lifetime: `freeze()` for
  reusable pipelines (copy + recycle, bounded memory), `freeze_zero_copy()` for
  long-lived data (share allocation, skip the copy).

## [0.2.0] — 2026-08-08

**Performance.** First measured optimization: a buffer pool that recycles
allocations instead of hitting the allocator on every frame.

### Added
- `BufferPool` — size-bucketed allocation recycling (power-of-two buckets from
  4 KiB to 4 MiB), explicit `acquire(size)` / `recycle(buf)`, per-bucket caps
  (default 32) so a spike of large frames can't pin memory indefinitely, and
  direct allocation (dropped on recycle) for anything above the largest bucket.
- `PoolStats` — hits, misses, recycled, dropped, and `hit_rate()`, so pool
  effectiveness can be measured in production rather than assumed.
- Criterion benchmark suite (`benches/buffer_pool.rs`) comparing the pool
  against direct allocation across frame sizes, tight churn, and mixed load.

### Performance
Measured with Criterion (`cargo bench`), pool vs. a fresh allocation per frame.
The pool wins across every shape tested — reusing an already-warm allocation
skips the malloc + page-fault + free cycle:

| Workload | Baseline | Pool | Speedup |
|----------|----------|------|---------|
| 4 KiB frame | 48.6 ns | 12.3 ns | ~4× |
| 64 KiB frame | 159.6 ns | 12.0 ns | ~13× |
| 1 MiB frame | 10.3 µs | 12.4 ns | ~830× |
| churn (256 × 64 KiB) | 68.5 µs | 2.62 µs | ~26× |
| mixed load | 1.19 µs | 82.8 ns | ~14× |

Figures are best-case (100% reuse); real-world gains depend on hit rate, which
`PoolStats.hit_rate()` reports.

## [0.1.0] — 2026-06-08

**First public release of `@kryxjs/core`.**

This package is the direct successor of [`@brashkie/media-core@0.1.4`](https://www.npmjs.com/package/@brashkie/media-core), rebranded under the new `@kryxjs/*` scope. The public TypeScript API is **identical**; only the package name, repository, and one binding-level fix change.

### Added
- Initial release under `@kryxjs/core`.
- `MediaBuffer` — zero-copy refcounted frame buffer (Rust + napi-rs).
- `Pipeline` + `PipelineBuilder` with async stages, fan-out, `AbortSignal`.
- Built-in stages: `PassthroughStage`, `DropStage`, `CounterStage`, `tapStage`.
- `Timebase` + `Timestamp` for rational timestamp arithmetic with BigInt rescale.
- `MediaError` hierarchy: `BufferError`, `PipelineError`, `IoError`, `FfiError`, `SyncError`.
- `MediaType`, `CodecId`, `PixelFormat`, `SampleFormat` discriminants.
- Dual ESM + CJS build via tsup with proper `.d.mts` / `.d.cts`.
- 7 platforms supported via per-platform npm sub-packages (`@kryxjs/core-<platform>`).
- CI on Windows / macOS / Linux (x64 + arm64, gnu + musl).

### Changed (vs `@brashkie/media-core@0.1.4`)
- **Naming**: `@brashkie/media-core` → `@kryxjs/core`.
- **Repository**: now lives at <https://github.com/Brashkie/kryx-core>.
- **Rust crate names**: `mc-core` → `kc-core`, `mc-node` → `kc-node`.

### Fixed
- **Buffer types in napi binding** — `MediaBuffer.video()` and `MediaBuffer.audio()` now accept `Buffer | Uint8Array` directly, using `napi::bindgen_prelude::Buffer` in the Rust binding. Previously required `Array<number>` due to a binding bug that forced ugly casts like `[1, 2, 3] as unknown as Buffer`. The `data()` method now also returns `Buffer` directly.

### Migration
See [docs/MIGRATION.md](docs/MIGRATION.md).

---

## Pre-history — `@brashkie/media-core`

The following entries are from the predecessor package `@brashkie/media-core`. They are preserved here for continuity but apply to the **old** package name. Versions of `@kryxjs/core` start fresh at `0.1.0`.

---

## [0.1.4] — 2026-05-26

### Fixed
- **Critical for downstream consumers**: tsup's `shims: true` option rewrote
  the runtime `require('../index.js')` into a `__require()` helper that
  throws `'Dynamic require of "../index.js" is not supported'` whenever
  `require` is not available at runtime. This broke any consumer running
  inside Vitest, Vite, or other tools that load CJS via an ESM wrapper —
  including `@kryxjs/codecs` tests.
- Removed `shims: true` from `tsup.config.ts`.
- Rewrote `src/index.ts` to use `createRequire` from `node:module`
  explicitly, with a CJS/ESM dual-path that resolves the module base from
  either `__filename` or `import.meta.url`. Now works identically in
  Node CJS, Node ESM, and Vitest.

### Notes
- Consumers of `@kryxjs/core` should upgrade to `^0.1.4`.
- `0.1.3` is being deprecated on npm.

---

## [0.1.3] — 2026-05-25

### Fixed
- tsup build only emitted a single `.d.mts` file even though `outExtension`
  requested both `.d.cts` and `.d.mts`. Switched to a post-build script
  (`scripts/fix-dts.js`) that duplicates `index.d.ts` into the per-format
  variants required by the `exports` map.

### Known issues
- The `shims: true` config still broke downstream consumers (fixed in 0.1.4).

---

## [0.1.2] — 2026-05-25

### Fixed
- `tsup` DTS build failed because the auto-generated `index.d.ts` from napi
  wasn't recognized as a module. `src/index.ts` now declares the native
  addon's shape inline, decoupling the TypeScript layer from napi's codegen.
- Native addon loading: `index.js` placeholder now gracefully stubs when
  the `.node` binary is missing, throwing only on actual use.
- ESM build: enabled `tsup` `shims: true` so the runtime `require()` of the
  native addon works in both CJS and ESM outputs. **NOTE**: this turned out
  to be incorrect — fixed in 0.1.4.

### Changed
- `MediaBuffer` is now exported as both a value (constructor) and a type alias.

---

## [0.1.1] — 2026-05-24

### Fixed
- CI/build: migrated from `@napi-rs/cli` v2 to v3 syntax — but later reverted
  in 0.1.2 because v3 requires Node 20+, breaking our Alpine CI on Node 18.
- `scripts/create-npm-dirs.js` now also copies the `.node` binaries from
  CI artifacts into each per-platform npm package directory.

---

## [0.1.0] — 2026-05-24

**First public release.** Foundation layer of the Kryx ecosystem.

### Added
- `MediaBuffer` — zero-copy refcounted frame buffer with metadata
- `Pipeline` + `PipelineBuilder` with async stages, fan-out, AbortSignal
- Built-in stages: `PassthroughStage`, `DropStage`, `CounterStage`, `tapStage`
- `Timebase` + `Timestamp` for exact rational timestamp arithmetic
- `MediaType`, `CodecId`, `PixelFormat`, `SampleFormat` discriminants
- `MediaError` hierarchy with `kind`, `context`, `details`, ES2022 `cause`
- `MasterClock` + `StreamClock` for A/V synchronization
- `MediaSource` + `MediaSink` async I/O traits
- FFI bridge for Zig modules (feature-gated)
- Dual ESM + CJS build via `tsup` with proper `.d.mts` / `.d.cts`
- TypeScript 6.0 strict mode
- 7 platforms supported via per-platform npm sub-packages
- Cross-platform CI
- 16 Rust tests + 85+ TypeScript tests
- ≥95% coverage target

---

[Unreleased]: https://github.com/Brashkie/kryx-core/compare/v0.1.4...HEAD
[0.1.4]: https://github.com/Brashkie/kryx-core/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/Brashkie/kryx-core/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/Brashkie/kryx-core/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/Brashkie/kryx-core/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/Brashkie/kryx-core/releases/tag/v0.1.0

