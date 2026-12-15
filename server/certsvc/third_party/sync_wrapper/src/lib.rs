//! NexusAI clean-room `sync_wrapper` (2026-11-28).
//!
//! Why: the crates.io crate of the same name is Apache-2.0 only, which
//! GPL-2.0-only certsvc cannot be combined with for distribution (owner
//! licence decision 2026-11-28, see server/certsvc/deny.toml).  Written from
//! the public API used by axum, axum-core, tower and reqwest and from the
//! documented behaviour; the upstream source was not opened or copied.
//!
//! The idea: a value of type `T` that is `Send` but not `Sync` (a boxed
//! `dyn Future + Send`, a body stream, a boxed service) is wrapped so the
//! wrapper is `Sync`.  That is sound because the wrapper never hands out a
//! shared reference `&T`.  Every accessor needs `&mut self`, `Pin<&mut Self>`
//! or `self` by value, i.e. exclusive access, and exclusive access cannot
//! happen on two threads at once.  A `&SyncWrapper<T>` shared between threads
//! is therefore inert: nothing can be done with it that touches `T`.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

use core::fmt;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Makes any `T` `Sync` by allowing only exclusive (`&mut` / owned) access.
///
/// Pinning is structural: `get_pin_mut` projects `Pin<&mut Self>` to
/// `Pin<&mut T>`, and the wrapper is `Unpin` exactly when `T` is (auto trait,
/// no manual impl).
#[repr(transparent)]
pub struct SyncWrapper<T> {
    inner: T,
}

// SAFETY: `Sync` promises that `&SyncWrapper<T>` may be used from several
// threads at once.  No method of this type (nor any trait impl below) reads
// or writes `inner` through `&self`: `new`/`from`/`default` construct,
// `get_mut` and `get_pin_mut` require exclusive access, `into_inner` consumes,
// and `Debug` prints a fixed placeholder without touching `inner`.  A shared
// reference therefore grants no access to `T` at all, so sharing it cannot
// race on `T`, whatever `T` is.  INVARIANT for future edits: never add a
// `&self` method or impl (Clone, PartialEq, Deref, AsRef, Display, Hash, ...)
// that touches `inner` -- that would make this impl unsound for `!Sync` `T`.
// `Send` is NOT forced: it stays the auto-derived `T: Send`.
unsafe impl<T> Sync for SyncWrapper<T> {}

impl<T> SyncWrapper<T> {
    /// Wraps `value`.
    pub const fn new(value: T) -> Self {
        Self { inner: value }
    }

    /// Exclusive access to the inner value.
    pub fn get_mut(&mut self) -> &mut T {
        &mut self.inner
    }

    /// Pinned exclusive access to the inner value (structural pinning).
    pub fn get_pin_mut(self: Pin<&mut Self>) -> Pin<&mut T> {
        // SAFETY: structural pin projection onto the only field.  `inner` is
        // never moved out of a pinned `SyncWrapper` (the only by-value
        // accessor, `into_inner`, needs `self` by value, which a pinned
        // `!Unpin` wrapper cannot give), there is no `Drop` impl that could
        // move it, and the type is not `#[repr(packed)]`.
        unsafe { self.map_unchecked_mut(|s| &mut s.inner) }
    }

    /// Unwraps the inner value.
    pub fn into_inner(self) -> T {
        self.inner
    }
}

impl<T> fmt::Debug for SyncWrapper<T> {
    /// Does not print (or touch) the inner value: formatting takes `&self`,
    /// and reading `T` through a shared reference would break the `Sync`
    /// argument above.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("SyncWrapper")
    }
}

impl<T: Default> Default for SyncWrapper<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for SyncWrapper<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

/// A `Future` that is `Sync` whatever the inner future is; polling needs
/// `Pin<&mut Self>`, i.e. exclusive access, so the `SyncWrapper` argument
/// carries over.
#[derive(Default)]
#[repr(transparent)]
pub struct SyncFuture<F> {
    inner: SyncWrapper<F>,
}

impl<F> fmt::Debug for SyncFuture<F> {
    /// Fixed text, inner future untouched (see `SyncWrapper`'s `Debug`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("SyncFuture")
    }
}

impl<F: Future> SyncFuture<F> {
    /// Wraps `future`.
    pub const fn new(future: F) -> Self {
        Self {
            inner: SyncWrapper::new(future),
        }
    }

    /// Unwraps the inner future.
    pub fn into_inner(self) -> F {
        self.inner.into_inner()
    }

    fn project(self: Pin<&mut Self>) -> Pin<&mut F> {
        // SAFETY: structural projection onto the only field, same reasoning
        // as `SyncWrapper::get_pin_mut` (no Drop impl, not packed, `inner`
        // only moved out by value).
        unsafe { self.map_unchecked_mut(|s| &mut s.inner) }.get_pin_mut()
    }
}

impl<F: Future> Future for SyncFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.project().poll(cx)
    }
}

#[cfg(feature = "futures-core")]
pub use stream::SyncStream;

#[cfg(feature = "futures-core")]
mod stream {
    use super::SyncWrapper;
    use core::pin::Pin;
    use core::task::{Context, Poll};
    use futures_core::Stream;

    /// A `Stream` that is `Sync` whatever the inner stream is; `poll_next`
    /// needs `Pin<&mut Self>`.  `size_hint` takes `&self`, so it is NOT
    /// forwarded (it would read the inner stream through a shared reference
    /// and void the `Sync` argument): it returns the default `(0, None)`.
    #[derive(Default)]
    #[repr(transparent)]
    pub struct SyncStream<S> {
        inner: SyncWrapper<S>,
    }

    impl<S> core::fmt::Debug for SyncStream<S> {
        /// Fixed text, inner stream untouched (see `SyncWrapper`'s `Debug`).
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.pad("SyncStream")
        }
    }

    impl<S: Stream> SyncStream<S> {
        /// Wraps `stream`.
        pub const fn new(stream: S) -> Self {
            Self {
                inner: SyncWrapper::new(stream),
            }
        }

        /// Unwraps the inner stream.
        pub fn into_inner(self) -> S {
            self.inner.into_inner()
        }
    }

    impl<S: Stream> Stream for SyncStream<S> {
        type Item = S::Item;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<S::Item>> {
            // SAFETY: structural projection onto the only field (no Drop
            // impl, not packed, `inner` only moved out by value).
            unsafe { self.map_unchecked_mut(|s| &mut s.inner) }
                .get_pin_mut()
                .poll_next(cx)
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use core::cell::Cell;
    use core::pin::pin;
    use core::task::Waker;
    use std::format;

    const fn assert_sync<T: Sync>() {}
    const fn assert_send<T: Send>() {}

    // Compile-time: a `!Sync` inner type (Cell) still gives a `Sync` wrapper,
    // and `Send` carries over from the inner type.
    const _: () = {
        assert_sync::<SyncWrapper<Cell<u8>>>();
        assert_send::<SyncWrapper<Cell<u8>>>();
        assert_sync::<SyncFuture<core::future::Ready<Cell<u8>>>>();
    };

    #[test]
    fn get_mut_and_into_inner() {
        let mut w = SyncWrapper::new(Cell::new(1u8));
        w.get_mut().set(7);
        assert_eq!(w.into_inner().get(), 7);
    }

    #[test]
    fn from_and_default() {
        let w: SyncWrapper<u32> = 5.into();
        assert_eq!(w.into_inner(), 5);
        assert_eq!(SyncWrapper::<u32>::default().into_inner(), 0);
    }

    #[test]
    fn debug_hides_inner() {
        let w = SyncWrapper::new("secret-value");
        let s = format!("{w:?}");
        assert_eq!(s, "SyncWrapper");
        assert!(!s.contains("secret"));
    }

    #[test]
    fn pin_projection_polls_inner_future() {
        let mut cx = Context::from_waker(Waker::noop());
        let w = pin!(SyncWrapper::new(core::future::ready(42u8)));
        assert_eq!(w.get_pin_mut().poll(&mut cx), Poll::Ready(42));
        let f = pin!(SyncFuture::new(core::future::ready(9u8)));
        assert_eq!(f.poll(&mut cx), Poll::Ready(9));
    }

    #[cfg(feature = "futures-core")]
    #[test]
    fn sync_stream_yields_items() {
        use futures_core::Stream;
        struct Count(u8);
        impl Stream for Count {
            type Item = u8;
            fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<u8>> {
                if self.0 == 0 {
                    return Poll::Ready(None);
                }
                self.0 -= 1;
                Poll::Ready(Some(self.0))
            }
        }
        assert_sync::<SyncStream<Count>>();
        let mut cx = Context::from_waker(Waker::noop());
        let mut s = pin!(SyncStream::new(Count(2)));
        assert_eq!(s.as_mut().poll_next(&mut cx), Poll::Ready(Some(1)));
        assert_eq!(s.as_mut().poll_next(&mut cx), Poll::Ready(Some(0)));
        assert_eq!(s.as_mut().poll_next(&mut cx), Poll::Ready(None));
    }
}
