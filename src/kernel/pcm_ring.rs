//! Single-producer / single-consumer ring of mono 16-bit PCM samples
//! (2026-12-13) for live speech playback: the main thread pushes what the
//! voice model synthesised, the I2S transmit interrupt pops it into the
//! hardware FIFO, so speech keeps playing while the language model
//! generates the next words.
//!
//! Pure and allocation-free.  One side only ever writes `head`, the other
//! only `tail`; a sample is published by the `head` store after it is
//! written, so the consumer (an interrupt on the same core, or another
//! core) never reads a slot that is still being filled.  `N` must be a
//! power of two; one slot stays empty to tell full from empty.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

pub struct PcmRing<const N: usize> {
    buf: UnsafeCell<[i16; N]>,
    /// Next slot the producer writes.
    head: AtomicUsize,
    /// Next slot the consumer reads.
    tail: AtomicUsize,
}

// Safety: SPSC by contract (see the module text); slots are handed over by
// the atomic index stores.
unsafe impl<const N: usize> Sync for PcmRing<N> {}

impl<const N: usize> PcmRing<N> {
    #[must_use]
    pub const fn new() -> Self {
        assert!(N.is_power_of_two() && N >= 2);
        Self {
            buf: UnsafeCell::new([0; N]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// Samples waiting to be played.
    #[must_use]
    pub fn len(&self) -> usize {
        self.head
            .load(Ordering::Acquire)
            .wrapping_sub(self.tail.load(Ordering::Acquire))
            & (N - 1)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Most samples the ring holds at once.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        N - 1
    }

    /// Producer: queue as many of `samples` as fit; returns how many.
    pub fn push(&self, samples: &[i16]) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let free = (N - 1) - (head.wrapping_sub(tail) & (N - 1));
        let n = samples.len().min(free);
        for (i, s) in samples[..n].iter().enumerate() {
            // Safety: slots head..head+n are free (not readable by the
            // consumer until the `head` store below publishes them).
            unsafe { (*self.buf.get())[(head + i) & (N - 1)] = *s };
        }
        self.head.store((head + n) & (N - 1), Ordering::Release);
        n
    }

    /// Consumer: take the oldest sample.
    pub fn pop(&self) -> Option<i16> {
        let tail = self.tail.load(Ordering::Relaxed);
        if tail == self.head.load(Ordering::Acquire) {
            return None;
        }
        // Safety: slot `tail` was published by the producer's `head` store.
        let s = unsafe { (*self.buf.get())[tail] };
        self.tail.store((tail + 1) & (N - 1), Ordering::Release);
        Some(s)
    }

    /// Drop everything queued and zero the samples (speech does not stay
    /// in RAM).  Only while NEITHER side is running.
    pub fn clear(&self) {
        // Safety: caller contract - no producer or consumer is active.
        unsafe { (*self.buf.get()).fill(0) };
        self.head.store(0, Ordering::Release);
        self.tail.store(0, Ordering::Release);
    }
}
