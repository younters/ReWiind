//! Object ids: 20 bits of slot and 12 of generation, so a stale id names no live object.
//! Slot 0 is never used, so the zero word stays `NONE`.

use std::marker::PhantomData;

const INDEX_BITS: u32 = 20;
const INDEX_MASK: u32 = (1 << INDEX_BITS) - 1;

/// The shared shape of the id types.
pub trait Id: Copy + Eq {
    fn from_word(word: u32) -> Self;
    fn word(self) -> u32;

    fn index(self) -> u32 {
        self.word() & INDEX_MASK
    }

    fn is_none(self) -> bool {
        self.word() == 0
    }
}

macro_rules! id_type {
    ($($(#[$meta:meta])* $name:ident),* $(,)?) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u32);

        impl $name {
            pub const NONE: Self = Self(0);
        }

        impl Id for $name {
            fn from_word(word: u32) -> Self {
                Self(word)
            }

            fn word(self) -> u32 {
                self.0
            }
        }
    )*};
}

id_type!(
    /// A texture, or the surface texture of one field.
    Texture,
    Sampler,
    /// A render pipeline of one [`crate::PipelineKind`].
    Pipeline,
    /// Host-visible memory a `read` record copies into.
    ReadSlot,
    /// A compiled shader module.
    Shader,
);

/// An id table. A back end keeps one per kind of object and the slot index of each id
/// indexes its own object array.
#[derive(Debug)]
pub struct Ids<T> {
    generations: Vec<u16>,
    free: Vec<u32>,
    live: u32,
    kind: PhantomData<T>,
}

impl<T> Default for Ids<T> {
    fn default() -> Self {
        Self {
            generations: Vec::new(),
            free: Vec::new(),
            live: 0,
            kind: PhantomData,
        }
    }
}

impl<T: Id> Ids<T> {
    pub fn alloc(&mut self) -> T {
        if self.generations.is_empty() {
            self.generations.push(0);
        }
        let slot = self.free.pop().unwrap_or_else(|| {
            let next = self.generations.len() as u32;
            assert!(next <= INDEX_MASK, "gfx id table full");
            self.generations.push(1);
            next
        });
        self.live += 1;
        T::from_word(slot | u32::from(self.generations[slot as usize]) << INDEX_BITS)
    }

    /// Releasing a stale or unknown id is a bug in the caller and stops the program.
    pub fn release(&mut self, id: T) {
        assert!(self.valid(id), "gfx id released twice or never allocated");
        let slot = id.index() as usize;
        let mut generation = self.generations[slot].wrapping_add(1) & 0xfff;
        if generation == 0 {
            generation = 1;
        }
        self.generations[slot] = generation;
        self.free.push(slot as u32);
        self.live -= 1;
    }

    pub fn valid(&self, id: T) -> bool {
        let slot = id.index() as usize;
        !id.is_none()
            && slot < self.generations.len()
            && u32::from(self.generations[slot]) == id.word() >> INDEX_BITS
    }

    pub fn live(&self) -> u32 {
        self.live
    }
}
