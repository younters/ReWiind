//! Moving Metal objects between the graphics thread, the presenter thread and Metal's
//! completion threads.

/// A Metal object handed to another thread.
///
/// `objc2-metal` 0.2 does not mark its protocol objects `Send`. The objects this crate moves
/// (devices, queues, command buffers, textures, samplers, buffers, pipeline and depth states,
/// drawables and layers) are reference counted with atomic counts, and every use on the
/// receiving thread is ordered after the send by the channel or semaphore that carried it.
/// No object is encoded into from two threads at once: a command buffer handed to the
/// presenter thread is encoded only there.
pub struct Shared<T>(pub T);

// SAFETY: see the type's documentation. Retain and release are thread-safe, and each wrapped
// object is used by one thread at a time, in an order fixed by the hand-over.
unsafe impl<T> Send for Shared<T> {}
// SAFETY: shared references only read immutable state (pipeline states, samplers, textures
// bound for reading) or call thread-safe methods (`status`, `waitUntilCompleted`).
unsafe impl<T> Sync for Shared<T> {}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared(self.0.clone())
    }
}
