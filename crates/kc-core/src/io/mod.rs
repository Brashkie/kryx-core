//! Unified I/O abstractions — source and sink traits.
//!
//! These stay asynchronous while the processing stages are not, and the reason
//! is the work: reading from a socket or a file is waiting, and a thread parked
//! on a `read` is a thread doing nothing. Processing a frame is arithmetic,
//! which never waits on anything.
//!
//! The futures are boxed by hand rather than by a macro. `async fn` in a trait
//! does not make the trait usable behind `dyn`, and a source has to be, so the
//! desugared form is written out: it is exactly what the macro produced, minus
//! the proc-macro dependency. Nothing here needs an async runtime — these are
//! plain `std::future::Future`s, and the caller brings whatever drives them.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use crate::buffer::MediaBuffer;
use crate::error::Result;
use crate::types::StreamInfo;

/// A boxed future, the shape every async trait method here returns.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekMode {
    Backward,
    Forward,
    Exact,
}

pub trait MediaSource: Send + Sync + fmt::Debug {
    fn name(&self) -> &str;
    fn open(&mut self) -> BoxFuture<'_, Result<()>>;
    fn close(&mut self) -> BoxFuture<'_, Result<()>>;
    fn read(&mut self) -> BoxFuture<'_, Result<Option<MediaBuffer>>>;
    fn seek(&mut self, position: i64, mode: SeekMode) -> BoxFuture<'_, Result<()>>;
    fn streams(&self) -> &[StreamInfo];
    fn is_seekable(&self) -> bool {
        false
    }
    fn duration_us(&self) -> Option<i64> {
        None
    }
}

pub trait MediaSink: Send + Sync + fmt::Debug {
    fn name(&self) -> &str;
    fn open(&mut self) -> BoxFuture<'_, Result<()>>;
    fn close(&mut self) -> BoxFuture<'_, Result<()>>;
    fn write(&mut self, buf: MediaBuffer) -> BoxFuture<'_, Result<()>>;
    fn flush(&mut self) -> BoxFuture<'_, Result<()>>;
}

// ─── In-memory implementations (testing / pipelines) ─────────────────────────

#[derive(Debug)]
pub struct MemorySource {
    name: String,
    buffers: std::collections::VecDeque<MediaBuffer>,
    streams: Vec<StreamInfo>,
}

impl MemorySource {
    pub fn new(name: impl Into<String>, buffers: Vec<MediaBuffer>) -> Self {
        Self {
            name: name.into(),
            buffers: buffers.into(),
            streams: vec![],
        }
    }

    #[must_use]
    pub fn remaining(&self) -> usize {
        self.buffers.len()
    }
}

impl MediaSource for MemorySource {
    fn name(&self) -> &str {
        &self.name
    }
    fn open(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn close(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            self.buffers.clear();
            Ok(())
        })
    }
    fn read(&mut self) -> BoxFuture<'_, Result<Option<MediaBuffer>>> {
        Box::pin(async { Ok(self.buffers.pop_front()) })
    }
    fn seek(&mut self, _: i64, _: SeekMode) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
}

#[derive(Debug, Default)]
pub struct MemorySink {
    buffers: Vec<MediaBuffer>,
}

impl MemorySink {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn buffers(&self) -> &[MediaBuffer] {
        &self.buffers
    }

    pub fn take(&mut self) -> Vec<MediaBuffer> {
        std::mem::take(&mut self.buffers)
    }
}

impl MediaSink for MemorySink {
    fn name(&self) -> &str {
        "memory-sink"
    }
    fn open(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn close(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn write(&mut self, buf: MediaBuffer) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.buffers.push(buf);
            Ok(())
        })
    }
    fn flush(&mut self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MediaType;

    /// Drive a future to completion on this thread, with no runtime.
    ///
    /// Everything in this module resolves on the first poll, so a waker that
    /// does nothing is enough to prove the futures are plain `std` futures and
    /// need nobody's executor.
    fn block_on<F: Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut fut = Box::pin(fut);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    fn frame(n: usize) -> MediaBuffer {
        MediaBuffer::builder(MediaType::Video)
            .data(vec![0u8; n])
            .build()
            .unwrap()
    }

    #[test]
    fn memory_source_reads_in_order_then_ends() {
        let mut src = MemorySource::new("test", vec![frame(1), frame(2), frame(3)]);
        assert_eq!(src.remaining(), 3);
        block_on(src.open()).unwrap();
        assert_eq!(block_on(src.read()).unwrap().unwrap().len(), 1);
        assert_eq!(block_on(src.read()).unwrap().unwrap().len(), 2);
        assert_eq!(block_on(src.read()).unwrap().unwrap().len(), 3);
        assert!(block_on(src.read()).unwrap().is_none());
    }

    #[test]
    fn closing_a_source_discards_what_is_left() {
        let mut src = MemorySource::new("test", vec![frame(1), frame(2)]);
        block_on(src.close()).unwrap();
        assert_eq!(src.remaining(), 0);
        assert!(block_on(src.read()).unwrap().is_none());
    }

    #[test]
    fn memory_sink_collects_what_it_is_given() {
        let mut sink = MemorySink::new();
        block_on(sink.write(frame(4))).unwrap();
        block_on(sink.write(frame(8))).unwrap();
        block_on(sink.flush()).unwrap();
        assert_eq!(sink.buffers().len(), 2);
        let taken = sink.take();
        assert_eq!(taken.len(), 2);
        assert!(sink.buffers().is_empty());
    }

    #[test]
    fn the_traits_are_usable_behind_dyn() {
        // The reason the futures are boxed at all: a source has to be storable
        // as a trait object.
        let mut sources: Vec<Box<dyn MediaSource>> =
            vec![Box::new(MemorySource::new("a", vec![frame(1)]))];
        let s = &mut sources[0];
        assert_eq!(s.name(), "a");
        assert!(!s.is_seekable());
        assert!(block_on(s.read()).unwrap().is_some());
    }
}
