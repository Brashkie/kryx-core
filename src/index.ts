/**
 * @kryxjs/core
 *
 * Core engine for the Kryx multimedia ecosystem.
 *
 * This is the public entry point. It loads the native Rust addon (via
 * napi-rs) using a STATIC `import` (which becomes a clean `require()` in
 * CJS output and a literal `import` in ESM output), then re-exports the
 * native classes alongside the pure-TypeScript layer.
 *
 * @packageDocumentation
 */

// ─── Load the native addon ──────────────────────────────────────────────────
//
// Static import — handled correctly by tsup in both CJS and ESM output
// (the `../index.js` path stays external, no `__require` shim).
//
// eslint-disable-next-line @typescript-eslint/no-var-requires
import * as native from '../index.js'

// ─── Native addon type contracts ────────────────────────────────────────────
//
// Declared inline so we're not coupled to napi-rs's auto-generated
// `../index.d.ts` (which can change between versions / be missing during
// initial development).

/** A timestamp wrapping a Rust `Timestamp` value (PTS in some timebase). */
export interface JsTimestamp {
  readonly pts: number
  readonly isValid: boolean
}

/** Static surface of the `JsTimestamp` native class. */
export interface JsTimestampConstructor {
  new (pts: number): JsTimestamp
  none(): JsTimestamp
  zero(): JsTimestamp
}

/** A refcounted media frame wrapping a Rust `MediaBuffer`. */
export interface JsMediaBuffer {
  readonly pts: number
  readonly len: number
  readonly isEmpty: boolean
  readonly isKeyframe: boolean
  readonly isEos: boolean
  readonly mediaType: string
  readonly codecId: string

  /** Samples per second, for an audio frame built with its format. */
  readonly sampleRate: number | null
  readonly channels: number | null
  /** Pixel dimensions, for a video frame built with its format. */
  readonly width: number | null
  readonly height: number | null

  /** How many handles share this frame's payload, this one included. */
  readonly refCount: number
  readonly isDisposed: boolean

  /**
   * The payload as a view over the frame's own memory. Nothing is copied, and
   * the view keeps the bytes alive for as long as it lives.
   *
   * Read-only: other holders may be reading the same bytes, and runtimes
   * without external buffer support (Electron) may discard writes. Use
   * `toOwnedBuffer()` when you need bytes you can modify.
   */
  data(): Buffer

  /** The payload copied into a buffer of its own. One copy, one allocation. */
  toOwnedBuffer(): Buffer

  /**
   * Copy the payload into a buffer you already have — one copy, no allocation,
   * so a loop can reuse one destination. Returns the bytes written, and throws
   * if the destination is too small.
   */
  copyInto(dest: Buffer | Uint8Array): number

  /** A frame over part of this one's payload. Nothing is copied. */
  slice(start: number, end: number): JsMediaBuffer

  /** Another handle to the same frame. Nothing is copied. */
  cloneHandle(): JsMediaBuffer

  /**
   * Release the payload now rather than waiting for the collector.
   *
   * Needed by any loop that does not yield to the event loop: V8 only
   * collects when it gets a turn, so a tight decode loop otherwise holds every
   * frame it has ever made.
   */
  dispose(): void
}

/** Static surface of the `JsMediaBuffer` native class. */
export interface JsMediaBufferConstructor {
  video(data: Buffer | Uint8Array, pts: number): JsMediaBuffer
  /** A video frame that carries its dimensions, so stages know the format. */
  videoWithFormat(
    data: Buffer | Uint8Array,
    pts: number,
    width: number,
    height: number,
  ): JsMediaBuffer
  audio(data: Buffer | Uint8Array, pts: number): JsMediaBuffer
  /** An audio frame that carries its sample rate, so filters can configure. */
  audioWithFormat(
    data: Buffer | Uint8Array,
    pts: number,
    sampleRate: number,
    channels: number,
  ): JsMediaBuffer
  eosVideo(): JsMediaBuffer
  eosAudio(): JsMediaBuffer
}

// ─── Public re-exports (native) ─────────────────────────────────────────────

/**
 * A refcounted media frame.
 *
 * Reading the payload with `data()` costs nothing proportional to its size —
 * it is a view over the frame's own memory, not a copy of it.
 *
 * @example
 * ```ts
 * const buf = MediaBuffer.audioWithFormat(pcm, 0, 48_000, 2)
 * const view = buf.data()          // no copy
 * console.log(buf.sampleRate)      // 48000
 * buf.dispose()                    // in a loop that never yields
 * ```
 */
export const MediaBuffer: JsMediaBufferConstructor =
  (native as unknown as { JsMediaBuffer: JsMediaBufferConstructor }).JsMediaBuffer

/**
 * Native timestamp class (rarely used directly; prefer the `Timestamp`
 * helpers from this module).
 */
export const NativeTimestamp: JsTimestampConstructor =
  (native as unknown as { JsTimestamp: JsTimestampConstructor }).JsTimestamp

/** Returns the version reported by the linked native addon. */
export function nativeAddonVersion(): string {
  return (native as unknown as { version: () => string }).version()
}

// Type alias — let consumers use `MediaBuffer` as a type too.
export type MediaBuffer = JsMediaBuffer

// Make `using frame = MediaBuffer.video(...)` release the payload at the end
// of the block, on runtimes that have explicit resource management. The native
// class cannot declare a symbol-keyed method, so it is added here, and only if
// nothing already provides one.
{
  const ctor = MediaBuffer as unknown as { prototype?: Record<PropertyKey, unknown> }
  const proto = ctor?.prototype
  if (proto && typeof Symbol.dispose === 'symbol' && !(Symbol.dispose in proto)) {
    Object.defineProperty(proto, Symbol.dispose, {
      value(this: JsMediaBuffer) {
        this.dispose()
      },
      writable: true,
      configurable: true,
    })
  }
}

// ─── TypeScript layer ───────────────────────────────────────────────────────

export * from './types'
export * from './pipeline'
export * from './error'

// ─── Package version ────────────────────────────────────────────────────────

/** npm package version of `@kryxjs/core`. */
export const VERSION = '2.0.0'
