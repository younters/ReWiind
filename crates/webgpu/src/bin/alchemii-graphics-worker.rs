//! The browser graphics worker: the exports `graphics-bindings.js` (the loader in
//! `crates/cli/web`) calls, over the renderer on [`alchemii_webgpu::WebGpu`]. JavaScript has
//! opened the device and configured the canvas before `alchemii_gpu_create`.
//!
//! Exports that wait (creation, launches, display changes, error checks, readbacks) take a
//! job id and finish it through the `complete` import, possibly within the call. The waits
//! are Rust futures polled by a small executor here, woken by WebGPU settlements.

#[cfg(target_arch = "wasm32")]
mod worker;

fn main() {}
