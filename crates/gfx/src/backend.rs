//! The calls a back end offers. The renderer is generic over one `Backend`, chosen per
//! target, so every call is direct.

use crate::{
    Caps, ErrorFilter, Format, Kind, Limit, List, Pipeline, PipelineDesc, ReadSlot, ReadState,
    Ring, Sampler, SamplerDesc, Serial, Shader, ShaderCode, Span, Status, Texture, TextureDesc,
};

/// The result of an asynchronous call: a status, a value that depends on the call (a
/// pipeline id's word for an asynchronous pipeline) and, for a failed error scope, the
/// back end's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settlement {
    pub status: Status,
    pub value: u32,
    pub message: String,
}

/// Called once, later, from [`Backend::poll`], [`Backend::wait`] or the browser's event loop.
pub type Settled = Box<dyn FnOnce(Settlement)>;

/// Called once when a read slot's bytes are ready or failed.
pub type Waiter = Box<dyn FnOnce()>;

/// Objects are made at once by calls, not by records, because lists submitted before the
/// renderer's own (uploads, read-backs, other renderers) may use them. A list may be
/// submitted long after it was recorded, so releases take effect at
/// [`Backend::release_deferred`], which the renderer calls once every open list has been
/// submitted. A failed create returns the `NONE` id (the open error scope has the reason);
/// releasing `NONE` does nothing.
///
/// An implementor is a handle to one device: clones share it, because several renderers
/// (main, presentation, widescreen) and the window thread use the same device. Methods take
/// `&self`; the handle keeps its state behind interior mutability. Callbacks run inside
/// `poll`, `wait` or the browser's event loop and must not call back into the handle.
pub trait Backend: Clone + 'static {
    const KIND: Kind;

    /// What the device can do, queried at start-up.
    fn caps(&self) -> Caps;
    fn limit(&self, which: Limit) -> u32;

    // Textures and the surface.
    fn create_texture(&self, desc: &TextureDesc) -> Texture;
    /// Destroys the texture now when `destroy` (its contents are no longer needed) and lets
    /// go of the id at the next `release_deferred`.
    fn release_texture(&self, id: Texture, destroy: bool);
    /// The surface's format, or `None` without a surface this back end can draw.
    fn surface_format(&self) -> Option<Format>;
    /// The texture to present this field into (browser and the compat back end).
    fn acquire_surface(&self) -> Texture;
    /// Lets go of the surface texture once the list that presents into it is submitted.
    fn release_surface(&self, id: Texture);

    // Samplers, shaders and pipelines.
    fn create_sampler(&self, desc: &SamplerDesc) -> Sampler;
    fn release_sampler(&self, id: Sampler);
    fn create_shader(&self, code: ShaderCode<'_>) -> Shader;
    /// Shaders are only referenced while pipelines are made, so this is immediate.
    fn destroy_shader(&self, id: Shader);
    /// Compiles at once: for the general variants and utility pipelines a draw needs now.
    fn create_pipeline(&self, desc: &PipelineDesc) -> Pipeline;
    /// Settles with the new id's word as `value`, or `Status::Failed` and value 0.
    fn create_pipeline_async(&self, desc: &PipelineDesc, settled: Settled);
    fn release_pipeline(&self, id: Pipeline);

    // Errors and completion.
    fn push_error_scope(&self, filter: ErrorFilter);
    /// Settles with `Status::Ok` when the scope caught nothing.
    fn pop_error_scope(&self, settled: Settled);
    /// Settles when every list submitted so far has completed.
    fn on_submitted_work_done(&self, settled: Settled);
    /// Applies the releases requested since the last call. Every list that may name a
    /// released object must have been submitted.
    fn release_deferred(&self);

    // Memory.
    /// Memory in `list` for the renderer to write once, through [`Backend::span_mut`].
    fn reserve(&self, list: &mut List, ring: Ring, size: u32, alignment: u32) -> Span {
        list.host.reserve(ring, size, alignment)
    }

    fn span_mut<'a>(&self, list: &'a mut List, span: Span) -> &'a mut [u8] {
        list.host.span_mut(span)
    }

    // Read slots.
    fn create_read_slot(&self, size: u32) -> ReadSlot;
    fn destroy_read_slot(&self, id: ReadSlot);
    fn read_size(&self, id: ReadSlot) -> u32;
    fn read_state(&self, id: ReadSlot) -> ReadState;
    /// Runs `f` on a ready slot's bytes, in place.
    /// `f` must not call this back end, which may be locked meanwhile.
    fn read_with<R>(&self, id: ReadSlot, f: impl FnOnce(&[u8]) -> R) -> R;
    /// A ready slot's bytes, moved out; the slot becomes idle.
    fn take_read(&self, id: ReadSlot) -> Vec<u8>;
    /// Calls `waiter` once the slot is ready or failed (at once if it already is).
    fn on_read(&self, id: ReadSlot, waiter: Waiter);

    // Submission.
    /// Runs the list and returns its serial. The list may be cleared and reused after.
    fn submit(&self, list: &List) -> Serial;
    /// The newest serial known complete. Polls the device without blocking.
    fn completed(&self) -> Serial;
    /// Runs callbacks of finished work; with `block`, waits for all submitted work first.
    fn poll(&self, block: bool);
    /// Blocks until `serial` completes. Only when `KIND.blocking_wait`.
    fn wait(&self, serial: Serial) {
        assert!(
            Self::KIND.blocking_wait,
            "gfx wait is not available on this back end"
        );
        while self.completed() < serial {
            self.poll(true);
        }
    }
}
