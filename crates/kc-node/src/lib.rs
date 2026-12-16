//! Node.js native addon for `@kryxjs/core`.
//!
//! # What crossing the boundary costs, and why this file is shaped this way
//!
//! A `MediaBuffer` is refcounted in Rust: cloning it is free and slicing it
//! allocates nothing. None of that reached JavaScript in 1.0.0, because the
//! bindings copied the payload in on the way down and copied it out again on
//! the way up. A round trip of a 1 MB frame took 1.674 ms — twelve times what
//! it costs to copy the same megabyte in plain JavaScript.
//!
//! Measured at 1 MB, the three pieces were:
//!
//! | | |
//! |---|---|
//! | creating the JS wrapper object | 1.65 us |
//! | copying the bytes and building the frame | 45 us |
//! | the whole call | 455 us |
//!
//! Neither the wrapper nor the copy explains the total. The rest is the
//! allocation being held until V8 collects the object: the allocator cannot
//! reuse it, so every frame takes fresh pages from the kernel and gives them
//! straight back. Two things follow, and this file does both.
//!
//! **Tell V8 what a frame weighs.** A wrapper object looks tiny to the garbage
//! collector, which has no idea it is holding a megabyte, so it is in no hurry
//! to collect it. Every frame now reports its payload with
//! `adjust_external_memory` and gives it back when it is finalized.
//!
//! **Stop copying on the way out.** `data()` hands JavaScript a view over the
//! frame's own memory, with a refcounted handle held by the finalizer so the
//! bytes outlive the view. `copyInto` stays for callers who want the bytes in
//! a buffer they own and reuse.

#![deny(clippy::all)]
#![allow(clippy::new_without_default)]

use kc_core::{
    buffer::{AudioMeta, Bytes, MediaBuffer as RustMediaBuffer, VideoMeta},
    types::{CodecId, MediaType, PixelFormat, SampleFormat, Timebase, Timestamp},
};
use napi::bindgen_prelude::{Buffer, ObjectFinalize};
use napi::{Env, Error, JsBuffer, Result, Status};
use napi_derive::napi;

// A recycling pool was tried here and measured worse, so it is not in this
// file. Drawing each frame's allocation from `WorkerPool` and returning it at
// finalize took a 1 MB crossing from 530 us to 586 us, and a 1 KB one from
// 1.27 us to 3.00 us. The reason is the order things happen in: a frame's
// memory comes back only when V8 collects its wrapper, which is long after
// the next frames have already asked for theirs, so the pool is empty exactly
// when it is needed and all it adds is bookkeeping. `Bytes::try_into_vec` and
// `MediaBuffer::try_reclaim` stay in the core for a Rust pipeline that does
// control when its frames die; across this boundary, nothing controls it.

/// Turn a core error into a JavaScript exception.
///
/// 1.0.0 used `.expect()` here, which with `panic = "abort"` in the release
/// profile meant an oversized frame took down the whole Node process instead
/// of throwing something a caller could catch.
fn to_js(e: impl std::fmt::Display) -> Error {
    Error::new(Status::InvalidArg, e.to_string())
}

// ─── Timestamp ───────────────────────────────────────────────────────────────

/// A media timestamp.
#[napi]
pub struct JsTimestamp {
    inner: Timestamp,
}

#[napi]
impl JsTimestamp {
    #[napi(constructor)]
    pub fn new(pts: i64) -> Self {
        Self {
            inner: Timestamp::new(pts),
        }
    }

    #[napi(factory)]
    pub fn none() -> Self {
        Self {
            inner: Timestamp::NONE,
        }
    }

    #[napi(factory)]
    pub fn zero() -> Self {
        Self {
            inner: Timestamp::ZERO,
        }
    }

    #[napi(getter)]
    pub fn pts(&self) -> i64 {
        self.inner.pts()
    }

    #[napi(getter)]
    pub fn is_valid(&self) -> bool {
        self.inner.is_valid()
    }
}

// ─── MediaBuffer ─────────────────────────────────────────────────────────────

/// A refcounted media frame.
#[napi(custom_finalize)]
pub struct JsMediaBuffer {
    inner: RustMediaBuffer,
    /// Payload bytes reported to V8, to be taken back off at finalize. Kept as
    /// a field rather than re-read from the frame so the two calls can never
    /// disagree, whatever happens to the frame in between.
    reported: i64,
}

impl ObjectFinalize for JsMediaBuffer {
    fn finalize(self, mut env: Env) -> Result<()> {
        if self.reported != 0 {
            env.adjust_external_memory(-self.reported)?;
        }
        Ok(())
    }
}

impl JsMediaBuffer {
    /// Wrap a frame and tell V8 how much native memory it is holding, so the
    /// collector treats it as the weight it actually is.
    fn wrap(mut env: Env, inner: RustMediaBuffer) -> Result<Self> {
        let reported = i64::try_from(inner.len()).unwrap_or(i64::MAX);
        if reported != 0 {
            env.adjust_external_memory(reported)?;
        }
        Ok(Self { inner, reported })
    }
}

#[napi]
impl JsMediaBuffer {
    /// Create a video frame.
    #[napi(factory)]
    pub fn video(env: Env, data: Buffer, pts: i64) -> Result<Self> {
        let inner = RustMediaBuffer::builder(MediaType::Video)
            .codec(CodecId::H264)
            .pts(Timestamp::new(pts))
            .timebase(Timebase::VIDEO_90K)
            .data(data.as_ref().to_vec())
            .build()
            .map_err(to_js)?;
        Self::wrap(env, inner)
    }

    /// Create a video frame that carries its dimensions and pixel format.
    ///
    /// A frame built without them reports an unknown format to every stage it
    /// passes through, which leaves a stage no way to configure itself.
    #[napi(factory)]
    pub fn video_with_format(
        env: Env,
        data: Buffer,
        pts: i64,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let inner = RustMediaBuffer::builder(MediaType::Video)
            .codec(CodecId::H264)
            .pts(Timestamp::new(pts))
            .timebase(Timebase::VIDEO_90K)
            .video_meta(VideoMeta {
                width,
                height,
                pixel_format: PixelFormat::Yuv420p,
                dar_num: width,
                dar_den: height,
            })
            .data(data.as_ref().to_vec())
            .build()
            .map_err(to_js)?;
        Self::wrap(env, inner)
    }

    /// Create an audio frame.
    #[napi(factory)]
    pub fn audio(env: Env, data: Buffer, pts: i64) -> Result<Self> {
        let inner = RustMediaBuffer::builder(MediaType::Audio)
            .codec(CodecId::Aac)
            .pts(Timestamp::new(pts))
            .timebase(Timebase::AUDIO_48K)
            .data(data.as_ref().to_vec())
            .build()
            .map_err(to_js)?;
        Self::wrap(env, inner)
    }

    /// Create an audio frame that carries its sample rate and channel count.
    ///
    /// Use this one for anything that will be filtered: a stage that does not
    /// know the sample rate cannot turn a time in milliseconds into a number
    /// of samples, and has to guess.
    #[napi(factory)]
    pub fn audio_with_format(
        env: Env,
        data: Buffer,
        pts: i64,
        sample_rate: u32,
        channels: u8,
    ) -> Result<Self> {
        let nb_samples = if channels == 0 {
            0
        } else {
            (data.len() / (4 * channels as usize)) as u32
        };
        let inner = RustMediaBuffer::builder(MediaType::Audio)
            .codec(CodecId::Aac)
            .pts(Timestamp::new(pts))
            .timebase(Timebase::AUDIO_48K)
            .audio_meta(AudioMeta {
                sample_rate,
                channels,
                sample_format: SampleFormat::F32,
                nb_samples,
            })
            .data(data.as_ref().to_vec())
            .build()
            .map_err(to_js)?;
        Self::wrap(env, inner)
    }

    /// Create an end-of-stream sentinel.
    #[napi(factory)]
    pub fn eos_video(env: Env) -> Result<Self> {
        Self::wrap(env, RustMediaBuffer::end_of_stream(MediaType::Video))
    }

    #[napi(factory)]
    pub fn eos_audio(env: Env) -> Result<Self> {
        Self::wrap(env, RustMediaBuffer::end_of_stream(MediaType::Audio))
    }

    #[napi(getter)]
    pub fn pts(&self) -> i64 {
        self.inner.pts().pts()
    }

    #[napi(getter)]
    pub fn len(&self) -> u32 {
        self.inner.len() as u32
    }

    #[napi(getter)]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    #[napi(getter)]
    pub fn is_keyframe(&self) -> bool {
        self.inner.is_keyframe()
    }

    #[napi(getter)]
    pub fn is_eos(&self) -> bool {
        self.inner.is_eos()
    }

    #[napi(getter)]
    pub fn media_type(&self) -> String {
        self.inner.media_type().to_string()
    }

    #[napi(getter)]
    pub fn codec_id(&self) -> String {
        self.inner.codec_id().to_string()
    }

    /// Samples per second, for an audio frame that carries its format.
    #[napi(getter)]
    pub fn sample_rate(&self) -> Option<u32> {
        match self.inner.meta() {
            kc_core::buffer::FrameMeta::Audio(a) => Some(a.sample_rate),
            _ => None,
        }
    }

    #[napi(getter)]
    pub fn channels(&self) -> Option<u8> {
        match self.inner.meta() {
            kc_core::buffer::FrameMeta::Audio(a) => Some(a.channels),
            _ => None,
        }
    }

    #[napi(getter)]
    pub fn width(&self) -> Option<u32> {
        match self.inner.meta() {
            kc_core::buffer::FrameMeta::Video(v) => Some(v.width),
            _ => None,
        }
    }

    #[napi(getter)]
    pub fn height(&self) -> Option<u32> {
        match self.inner.meta() {
            kc_core::buffer::FrameMeta::Video(v) => Some(v.height),
            _ => None,
        }
    }

    /// The payload, as a view over the frame's own memory. Nothing is copied.
    ///
    /// The returned Buffer borrows the frame's allocation and holds a
    /// refcounted handle to it, so the bytes stay valid for as long as the
    /// Buffer does, even if every `JsMediaBuffer` referring to them is
    /// collected first.
    ///
    /// Treat it as read-only. It is a window onto a frame that other holders
    /// may also be reading, and some runtimes (Electron, notably) do not
    /// support external buffers and may silently discard writes. Use
    /// [`JsMediaBuffer::to_owned_buffer`] when you need bytes you can modify.
    #[napi]
    pub fn data(&self, env: Env) -> Result<JsBuffer> {
        let held: Bytes = self.inner.bytes();
        let len = held.len();
        if len == 0 {
            // A zero-length external buffer has no valid pointer to borrow.
            return env
                .create_buffer_with_data(Vec::new())
                .map(|b| b.into_raw());
        }
        let ptr = held.as_ptr().cast_mut();
        // SAFETY: `held` is a refcounted handle to the payload and is moved
        // into the finalizer below, so the allocation outlives the Buffer that
        // borrows it. `Bytes` never moves or reallocates its payload: it is an
        // immutable view over an allocation owned by an `Arc`, so `ptr` stays
        // valid and nothing can write through it from the Rust side.
        unsafe { env.create_buffer_with_borrowed_data(ptr, len, held, |held: Bytes, _| drop(held)) }
            .map(|b| b.into_raw())
    }

    /// The payload, copied into a buffer JavaScript owns.
    ///
    /// One copy and one allocation. Use it when the bytes must be independent
    /// of the frame, or on a runtime without external buffer support.
    #[napi]
    pub fn to_owned_buffer(&self) -> Buffer {
        self.inner.data().to_vec().into()
    }

    /// Copy the payload into a buffer the caller already has.
    ///
    /// One copy and no allocation at all, so a loop over frames can reuse one
    /// destination instead of producing garbage per frame. Returns how many
    /// bytes were written.
    #[napi]
    pub fn copy_into(&self, mut dest: Buffer) -> Result<u32> {
        let src = self.inner.data();
        let dst: &mut [u8] = dest.as_mut();
        if dst.len() < src.len() {
            return Err(Error::new(
                Status::InvalidArg,
                format!(
                    "destination holds {} bytes, the frame needs {}",
                    dst.len(),
                    src.len()
                ),
            ));
        }
        dst[..src.len()].copy_from_slice(src);
        Ok(src.len() as u32)
    }

    /// A frame over part of this one's payload. Nothing is copied.
    #[napi]
    pub fn slice(&self, env: Env, start: u32, end: u32) -> Result<Self> {
        let inner = self
            .inner
            .slice(start as usize, end as usize)
            .map_err(to_js)?;
        Self::wrap(env, inner)
    }

    /// Another handle to the same frame. Nothing is copied.
    #[napi]
    pub fn clone_handle(&self, env: Env) -> Result<Self> {
        Self::wrap(env, self.inner.clone())
    }

    /// How many handles share this frame's payload, this one included.
    #[napi(getter)]
    pub fn ref_count(&self) -> u32 {
        self.inner.ref_count() as u32
    }

    /// Release the payload now, instead of waiting for the collector.
    ///
    /// A frame's memory is normally freed when V8 collects its wrapper, and
    /// the wrapper reports its weight so the collector knows to bother. That
    /// works whenever the program gives V8 a chance to run — but a decode loop
    /// that never yields does not, and then nothing is ever collected: 2000
    /// frames of 4 MB in a tight loop grew to 6 GB and were killed, while the
    /// same loop yielding every 50 frames held flat at 316 MB.
    ///
    /// So a loop that does not yield should dispose each frame when it is done
    /// with it. Afterwards the frame reads as empty, and disposing twice is
    /// harmless. Views handed out by [`JsMediaBuffer::data`] keep the bytes
    /// they borrowed alive, so this never invalidates one.
    #[napi]
    pub fn dispose(&mut self, mut env: Env) -> Result<()> {
        if self.reported != 0 {
            env.adjust_external_memory(-self.reported)?;
            self.reported = 0;
        }
        let media_type = self.inner.media_type();
        self.inner = RustMediaBuffer::builder(media_type)
            .pts(self.inner.pts())
            .data(Vec::new())
            .build()
            .map_err(to_js)?;
        Ok(())
    }

    /// Whether this frame has been disposed and now holds nothing.
    #[napi(getter)]
    pub fn is_disposed(&self) -> bool {
        self.reported == 0 && self.inner.is_empty()
    }
}

// ─── Version ─────────────────────────────────────────────────────────────────

/// Returns the native module version.
#[napi]
pub fn version() -> String {
    kc_core::VERSION.to_string()
}
