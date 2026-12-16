'use strict'

/**
 * JS <-> native boundary benchmark for @kryxjs/core.
 *
 * Dependency-free on purpose: `process.hrtime.bigint()` and nothing else, so
 * the harness itself never shows up in the numbers and the file can run from a
 * clean checkout.
 *
 * What it measures is one thing: what it costs to move a frame across the
 * boundary. A `MediaBuffer` is refcounted on the Rust side, so the interesting
 * question is whether that property survives the crossing. The pure-JS rows are
 * the reference: `Buffer.from` is what a copy costs, `subarray` is what a view
 * costs. A zero-copy boundary should land near `subarray`, not near `from`.
 *
 * Usage:
 *   node bench/boundary.cjs            full run
 *   node bench/boundary.cjs --smoke    one tiny pass, for CI
 */

const native = require('../index.js')

const SMOKE = process.argv.includes('--smoke')

// Frame sizes worth caring about: an audio packet, a compressed video frame,
// a 1080p keyframe, and a raw-ish frame.
const SIZES = SMOKE
  ? [[1024, '1 KB']]
  : [
      [1024, '1 KB'],
      [64 * 1024, '64 KB'],
      [1024 * 1024, '1 MB'],
      [4 * 1024 * 1024, '4 MB'],
    ]

/** Median of `runs` batches, each of `iters` calls. Returns ns per call. */
function measure(fn, iters, runs) {
  const times = []
  for (let r = 0; r < runs; r++) {
    if (global.gc) global.gc()
    const t0 = process.hrtime.bigint()
    for (let i = 0; i < iters; i++) fn()
    const t1 = process.hrtime.bigint()
    times.push(Number(t1 - t0) / iters)
  }
  times.sort((a, b) => a - b)
  return times[times.length >> 1]
}

function fmt(ns) {
  if (ns < 1000) return `${ns.toFixed(1)} ns`
  if (ns < 1e6) return `${(ns / 1000).toFixed(2)} us`
  return `${(ns / 1e6).toFixed(3)} ms`
}

function throughput(ns, bytes) {
  const gbps = bytes / ns // bytes per ns == GB/s
  return `${gbps.toFixed(2)} GB/s`
}

const results = []

for (const [size, label] of SIZES) {
  const src = Buffer.alloc(size, 0xab)
  const held = native.JsMediaBuffer.video(src, 90_000)

  // Keep every batch to the same byte budget rather than the same call count.
  // Each crossing allocates native memory that is only released when V8
  // collects the wrapper, so a fixed call count at 4 MB a frame exhausts the
  // heap long before the batch ends.
  const BUDGET = 16 * 1024 * 1024
  const iters = SMOKE ? 50 : Math.min(20_000, Math.max(5, Math.floor(BUDGET / size)))
  const runs = SMOKE ? 3 : 7

  // Warm up: let the JIT and the allocator settle before anything is timed.
  for (let i = 0; i < Math.min(iters, 200); i++) {
    native.JsMediaBuffer.video(src, 0).data()
    Buffer.from(src)
  }

  const intoNative = measure(() => native.JsMediaBuffer.video(src, 0), iters, runs)
  const outOfNative = measure(() => held.data(), iters, runs)
  const roundTrip = measure(() => native.JsMediaBuffer.video(src, 0).data(), iters, runs)
  const jsCopy = measure(() => Buffer.from(src), iters, runs)
  const jsView = measure(() => src.subarray(0, size), iters, runs)

  results.push({ label, size, intoNative, outOfNative, roundTrip, jsCopy, jsView })
}

console.log('')
console.log('@kryxjs/core - JS <-> native boundary')
console.log(`node ${process.version}  ${process.platform}-${process.arch}`)
console.log('')

const head = [
  'frame'.padEnd(8),
  'into native'.padStart(13),
  'out of native'.padStart(14),
  'round trip'.padStart(12),
  'JS copy'.padStart(11),
  'JS view'.padStart(11),
].join('')
console.log(head)
console.log('-'.repeat(head.length))

for (const r of results) {
  console.log(
    [
      r.label.padEnd(8),
      fmt(r.intoNative).padStart(13),
      fmt(r.outOfNative).padStart(14),
      fmt(r.roundTrip).padStart(12),
      fmt(r.jsCopy).padStart(11),
      fmt(r.jsView).padStart(11),
    ].join(''),
  )
}

console.log('')
console.log('throughput of the round trip, against what a plain JS copy achieves:')
for (const r of results) {
  const ratio = r.roundTrip / r.jsView
  console.log(
    `  ${r.label.padEnd(8)} ${throughput(r.roundTrip, r.size).padStart(10)}` +
      `   vs JS copy ${throughput(r.jsCopy, r.size).padStart(10)}` +
      `   ${ratio.toFixed(0)}x the cost of a view`,
  )
}
console.log('')
