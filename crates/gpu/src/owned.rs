//! Textures that remember their descriptions and are let go when their last holder drops.
//!
//! Lists name textures by id, so nothing keeps a texture alive for the GPU on its own. Copies,
//! fields, decoded images and the views drawn from them hold an [`OwnedTexture`]. When the last
//! clone drops, the texture is retired, and [`destroy_retired`] lets go of it once every list
//! that might name it has been submitted. In the browser it is destroyed then too: WebGPU frees
//! a texture's memory only on `destroy()` or garbage collection, and EFB copies pile up by the
//! gigabyte long before a collection runs.

use std::{cell::RefCell, ops::Deref, sync::Arc};

use alchemii_gfx::{Backend, Format, Roles, TextureDesc};

/// A texture with its description and the id lists name it by.
#[derive(Debug)]
pub struct GpuTexture<B: Backend> {
    pub id: alchemii_gfx::Texture,
    pub desc: TextureDesc,
    gfx: B,
}

impl<B: Backend> GpuTexture<B> {
    pub fn width(&self) -> u32 {
        self.desc.width
    }

    pub fn height(&self) -> u32 {
        self.desc.height
    }

    pub fn size(&self) -> [u32; 2] {
        [self.desc.width, self.desc.height]
    }

    pub fn sample_count(&self) -> u32 {
        self.desc.samples
    }

    pub fn mip_level_count(&self) -> u32 {
        self.desc.levels
    }

    pub fn format(&self) -> Format {
        self.desc.format
    }

    pub fn roles(&self) -> Roles {
        self.desc.roles
    }

    pub fn backend(&self) -> &B {
        &self.gfx
    }
}

thread_local! {
    static RETIRED: RefCell<Vec<Box<dyn FnOnce()>>> = const { RefCell::new(Vec::new()) };
}

impl<B: Backend> Drop for GpuTexture<B> {
    fn drop(&mut self) {
        let (gfx, id) = (self.gfx.clone(), self.id);
        let retire: Box<dyn FnOnce()> =
            Box::new(move || gfx.release_texture(id, cfg!(target_arch = "wasm32")));
        // A texture dropped while the thread's storage is torn down is let go with it.
        let _ = RETIRED.try_with(|retired| retired.borrow_mut().push(retire));
    }
}

/// Runs `release` at the next [`destroy_retired`], once every list that might name what it
/// releases has been submitted.
pub fn retire(release: Box<dyn FnOnce()>) {
    let _ = RETIRED.try_with(|retired| retired.borrow_mut().push(release));
}

/// Lets go of retired textures, then releases everything let go while lists were open. Call
/// only when every recorded list has been submitted: WebGPU lets submitted work finish with a
/// destroyed texture, but rejects a later submission.
pub fn destroy_retired<B: Backend>(gfx: &B) {
    let retired = RETIRED.with_borrow_mut(std::mem::take);
    for retire in retired {
        retire();
    }
    gfx.release_deferred();
}

/// Retires the textures last dropped on this thread without releasing anything, for threads
/// that only present: the thread that records lists releases them at its next
/// [`destroy_retired`].
pub fn retire_dropped_textures() {
    let retired = RETIRED.with_borrow_mut(std::mem::take);
    for retire in retired {
        retire();
    }
}

/// A shared texture, retired when the last clone drops.
#[derive(Debug)]
pub struct OwnedTexture<B: Backend>(Arc<GpuTexture<B>>);

impl<B: Backend> Clone for OwnedTexture<B> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<B: Backend> OwnedTexture<B> {
    pub fn new(gfx: &B, desc: TextureDesc) -> Self {
        Self(Arc::new(GpuTexture {
            id: gfx.create_texture(&desc),
            desc,
            gfx: gfx.clone(),
        }))
    }

    /// A texture made elsewhere (a surface's), let go with the last clone.
    pub fn adopt(gfx: &B, id: alchemii_gfx::Texture, desc: TextureDesc) -> Self {
        Self(Arc::new(GpuTexture {
            id,
            desc,
            gfx: gfx.clone(),
        }))
    }

    /// A view of every level that keeps this texture alive while bindings still use it.
    pub fn view(&self) -> ImageView<B> {
        ImageView(Some(self.clone()), self.0.id)
    }

    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<B: Backend> Deref for OwnedTexture<B> {
    type Target = GpuTexture<B>;

    fn deref(&self) -> &GpuTexture<B> {
        &self.0
    }
}

/// A sampled view of every level of a texture, with the texture it keeps alive. Lists name
/// the texture by id; there are no view objects.
pub struct ImageView<B: Backend>(Option<OwnedTexture<B>>, alchemii_gfx::Texture);

// By id, without asking the back end for `Debug`.
impl<B: Backend> std::fmt::Debug for ImageView<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ImageView").field(&self.1).finish()
    }
}

impl<B: Backend> Clone for ImageView<B> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), self.1)
    }
}

impl<B: Backend> ImageView<B> {
    /// A view of a texture someone else keeps alive.
    pub fn unowned(id: alchemii_gfx::Texture) -> Self {
        Self(None, id)
    }

    pub fn id(&self) -> alchemii_gfx::Texture {
        self.1
    }

    /// The binding of this view at `binding` in a `bind` record.
    pub fn entry(&self, binding: u32) -> alchemii_gfx::Entry {
        alchemii_gfx::Entry::texture(binding, self.1, 0, 0)
    }
}

impl<B: Backend> PartialEq for ImageView<B> {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => self.1 == other.1,
            _ => false,
        }
    }
}
