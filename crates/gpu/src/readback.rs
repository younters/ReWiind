use alchemii_gfx::{Aspect, Backend, Format, List, Read, ReadSlot, ReadState, Rect, Roles};
use alchemii_gx::State;
use alchemii_render::{CopyPixels, Frame, HEIGHT, WIDTH};

use crate::{Picture, blit::quantize, owned::GpuTexture};

/// The row pitch of read-backs, as WebGPU requires.
const ROW_ALIGNMENT: u32 = 256;

#[derive(PartialEq, Eq)]
pub struct EfbSnapshot {
    colour: Vec<u8>,
    depth: Vec<u8>,
    stride: usize,
    scale: usize,
}

impl EfbSnapshot {
    /// Colour, depth, row stride in bytes and scale, for op logs.
    #[cfg(feature = "record-ops")]
    pub(crate) fn raw(&self) -> (&[u8], &[u8], usize, usize) {
        (&self.colour, &self.depth, self.stride, self.scale)
    }

    pub fn read(&self, state: &State, pe: &[u16; 5], address: u32) -> u32 {
        self.read_format(state.bp(0x43) & 7, pe, address)
    }

    pub fn read_format(&self, format: u32, pe: &[u16; 5], address: u32) -> u32 {
        let (x, y) = (
            (address >> 2 & 1023) as usize,
            (address >> 12 & 1023) as usize,
        );
        if x >= WIDTH as usize || y >= HEIGHT as usize {
            return 0;
        }
        let at =
            (y * self.scale + self.scale / 2) * self.stride + (x * self.scale + self.scale / 2) * 4;
        let depth = (f32::from_le_bytes(
            self.depth[at..at + 4]
                .try_into()
                .expect("fixed-width slice"),
        ) * 16_777_215.0)
            .round() as u32;
        if address & (1 << 22) != 0 {
            return if format == 2 { depth & 0xffff00 } else { depth };
        }
        let [r, g, b, a] = if format == 3 {
            let [_, r, g, b] = depth.to_be_bytes();
            [r, g, b, 255]
        } else {
            quantize(
                self.colour[at..at + 4]
                    .try_into()
                    .expect("fixed-width slice"),
                format,
            )
        };
        let a = match pe[4] & 3 {
            1 => 255,
            2 => a,
            _ => 0,
        };
        u32::from_be_bytes([a, r, g, b])
    }

    pub fn clear_value(state: &State, pe: &[u16; 5], address: u32) -> u32 {
        if address & (1 << 22) != 0
            || (address >> 2 & 1023) >= WIDTH
            || (address >> 12 & 1023) >= HEIGHT
        {
            0
        } else if pe[4] & 3 == 1 || (pe[4] & 3 == 2 && state.bp(0x43) & 7 != 1) {
            0xff00_0000
        } else {
            0
        }
    }
}

/// A read slot holding a whole texture's mip 0, rows `stride` apart. Dropping it destroys the
/// slot, which also aborts a pending read.
pub(crate) struct Transfer<B: Backend> {
    gfx: B,
    slot: ReadSlot,
    stride: usize,
}

impl<B: Backend> Drop for Transfer<B> {
    fn drop(&mut self) {
        self.gfx.destroy_read_slot(self.slot);
    }
}

fn stride<B: Backend>(texture: &GpuTexture<B>) -> u32 {
    (texture.width() * 4).next_multiple_of(ROW_ALIGNMENT)
}

/// Submits the reads recorded into `list`, at once.
fn submit_reads<B: Backend>(gfx: &B, list: &List) -> alchemii_gfx::Serial {
    gfx.submit(list)
}

impl<B: Backend> Transfer<B> {
    fn allocate(texture: &GpuTexture<B>) -> Self {
        let gfx = texture.backend().clone();
        let stride = stride(texture);
        Self {
            slot: gfx.create_read_slot(stride * texture.height()),
            gfx,
            stride: stride as usize,
        }
    }

    /// Records the read of `texture` into `list`.
    fn record(&self, list: &mut List, texture: &GpuTexture<B>, aspect: Aspect) {
        list.read(Read {
            texture: texture.id,
            mip: 0,
            aspect,
            rect: Rect::sized(texture.width(), texture.height()),
            slot: self.slot,
            offset: 0,
            bytes_per_row: stride(texture),
        });
    }

    /// A transfer reading `texture` as soon as the list it is recorded into is submitted.
    fn encode(list: &mut List, texture: &GpuTexture<B>, aspect: Aspect) -> Self {
        let transfer = Self::allocate(texture);
        transfer.record(list, texture, aspect);
        transfer
    }

    fn result(&self) -> Option<Result<(), String>> {
        match self.gfx.read_state(self.slot) {
            ReadState::Idle | ReadState::Pending => None,
            ReadState::Ready => Some(Ok(())),
            ReadState::Failed => Some(Err("GPU read-back failed to map".into())),
        }
    }

    #[cfg(target_arch = "wasm32")]
    async fn wait(&self) -> Result<(), String> {
        std::future::poll_fn(|cx| match self.result() {
            Some(result) => std::task::Poll::Ready(result),
            None => {
                let waker = cx.waker().clone();
                self.gfx.on_read(self.slot, Box::new(move || waker.wake()));
                std::task::Poll::Pending
            }
        })
        .await
    }

    fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        self.gfx.read_with(self.slot, f)
    }

    fn bytes(&self) -> Vec<u8> {
        self.gfx.take_read(self.slot)
    }
}

pub(crate) struct EfbRead<B: Backend> {
    colour: Transfer<B>,
    depth: Transfer<B>,
}

impl<B: Backend> EfbRead<B> {
    pub fn new(colour: &GpuTexture<B>, depth: &GpuTexture<B>) -> Self {
        let mut list = List::new();
        let read = Self {
            colour: Transfer::encode(&mut list, colour, Aspect::All),
            depth: Transfer::encode(&mut list, depth, Aspect::Depth),
        };
        submit_reads(colour.backend(), &list);
        read
    }

    pub fn completed(&mut self, scale: u32) -> Option<Option<EfbSnapshot>> {
        for transfer in [&self.colour, &self.depth] {
            match transfer.result() {
                Some(Ok(())) => {}
                Some(Err(_)) => return Some(None),
                None => return None,
            }
        }
        Some(Some(EfbSnapshot {
            colour: self.colour.bytes(),
            depth: self.depth.bytes(),
            stride: self.colour.stride,
            scale: scale as usize,
        }))
    }
}

pub(crate) struct CopyRead<B: Backend> {
    transfer: Transfer<B>,
    size: [usize; 2],
    scale: usize,
}

impl<B: Backend> CopyRead<B> {
    pub fn new(texture: &GpuTexture<B>, [w, h]: [u32; 2], scale: u32) -> Self {
        let mut list = List::new();
        let transfer = Transfer::encode(&mut list, texture, Aspect::All);
        submit_reads(texture.backend(), &list);
        Self {
            transfer,
            size: [w as usize, h as usize],
            scale: scale as usize,
        }
    }

    pub fn completed(&self) -> Option<Option<CopyPixels>> {
        if self.transfer.result()?.is_err() {
            return Some(None);
        }
        let [w, h] = self.size;
        let centre = self.scale / 2;
        let stride = self.transfer.stride;
        let rgba = self.transfer.with_bytes(|bytes| {
            let mut rgba = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let row = (y * self.scale + centre) * stride;
                if self.scale == 1 {
                    rgba.extend_from_slice(&bytes[row..row + w * 4]);
                } else {
                    for x in 0..w {
                        let at = row + (x * self.scale + centre) * 4;
                        rgba.extend_from_slice(&bytes[at..at + 4]);
                    }
                }
            }
            rgba
        });
        Some(Some(CopyPixels {
            size: self.size,
            rgba,
        }))
    }
}

fn begin_capture<B: Backend>(texture: &GpuTexture<B>) -> (alchemii_gfx::Serial, Transfer<B>) {
    let mut list = List::new();
    let transfer = Transfer::encode(&mut list, texture, Aspect::All);
    (submit_reads(texture.backend(), &list), transfer)
}

pub struct DisplayRead<B: Backend> {
    size: [usize; 2],
    reduction: usize,
    top: Transfer<B>,
    bottom: Option<Transfer<B>>,
}

impl<B: Backend> DisplayRead<B> {
    pub(crate) fn new(picture: &crate::DisplayPicture<B>, reduction: usize) -> Option<Self> {
        let top = &picture.top;
        let bottom = picture.bottom.as_ref();
        if !std::iter::once(top).chain(bottom).all(|texture| {
            texture.roles().contains(Roles::COPY_SOURCE) && texture.format() == Format::Rgba8
        }) {
            return None;
        }
        let mut list = List::new();
        let top_transfer = Transfer::encode(&mut list, top, Aspect::All);
        let bottom_transfer =
            bottom.map(|texture| Transfer::encode(&mut list, texture, Aspect::All));
        submit_reads(top.backend(), &list);
        Some(Self {
            size: picture.size(),
            reduction,
            top: top_transfer,
            bottom: bottom_transfer,
        })
    }

    /// Returns a completed picture, or an error if the transfer failed.
    pub fn completed(&self) -> Option<Result<Vec<u8>, String>> {
        let gfx = &self.top.gfx;
        gfx.poll(false);
        if let Err(error) = self.top.result()? {
            return Some(Err(error));
        }
        if let Some(bottom) = &self.bottom
            && let Err(error) = bottom.result()?
        {
            return Some(Err(error));
        }
        let [width, height] = self.size;
        let stride = self.top.stride;
        // One slot at a time: the back end is locked while a slot's bytes are borrowed.
        let bottom = self
            .bottom
            .as_ref()
            .map(|bottom| bottom.with_bytes(<[u8]>::to_vec));
        let rgb = self.top.with_bytes(|top| {
            let mut rgb = Vec::with_capacity(width * height * 3);
            for y in 0..height {
                let row = match &bottom {
                    Some(bottom) if y % 2 != 0 => &bottom[y / 2 * stride..],
                    Some(_) => &top[y / 2 * stride..],
                    None => &top[y * stride..],
                };
                for pixel in row[..width * 4].as_chunks::<4>().0 {
                    rgb.extend_from_slice(&pixel[..3]);
                }
            }
            rgb
        });
        Some(Ok(reduced(rgb, width, self.reduction)))
    }
}

/// Averages squares of `n` by `n` pixels.
fn reduced(rgb: Vec<u8>, width: usize, n: usize) -> Vec<u8> {
    if n == 1 {
        return rgb;
    }
    let mut out = Vec::with_capacity(rgb.len() / (n * n));
    for rows in rgb.chunks_exact(width * 3 * n) {
        let mut sums = vec![[0_u32; 3]; width / n];
        for row in rows.chunks_exact(width * 3) {
            for (sum, square) in sums.iter_mut().zip(row.chunks_exact(3 * n)) {
                for pixel in square.as_chunks::<3>().0 {
                    for (sum, &value) in sum.iter_mut().zip(pixel) {
                        *sum += u32::from(value);
                    }
                }
            }
        }
        let area = (n * n) as u32;
        out.extend(
            sums.into_iter()
                .flatten()
                .map(|sum| ((sum + area / 2) / area) as u8),
        );
    }
    out
}

#[cfg(test)]
#[test]
fn a_reduced_read_averages_whole_squares() {
    // Two by two squares of 4x2 pixels.
    let grey = |values: [u8; 8]| values.into_iter().flat_map(|v| [v; 3]).collect::<Vec<_>>();
    let rgb = grey([0, 10, 100, 100, 20, 30, 100, 104]);
    assert_eq!(reduced(rgb.clone(), 4, 2), [[15; 3], [101; 3]].concat());
    assert_eq!(reduced(rgb.clone(), 4, 1), rgb);
}

/// On a thread of its own: a back end locked twice would never return.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn a_picture_of_two_fields_is_read_with_its_rows_woven() {
    let Some(gfx) = crate::gpu_test::gfx() else {
        return;
    };
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let field = |rows: [u8; 2]| {
            let rgb: Vec<u8> = rows.into_iter().flat_map(|row| [row; 4 * 3]).collect();
            let size = [4, 2];
            let roles = Roles::COPY_DEST | Roles::COPY_SOURCE | Roles::SAMPLED;
            let texture = crate::images::texture(&gfx, size, 1, roles);
            let rgba: Vec<u8> = (rgb.as_chunks::<3>().0.iter())
                .flat_map(|&[r, g, b]| [r, g, b, 255])
                .collect();
            crate::images::write(&gfx, &texture, 0, size, &rgba);
            texture
        };
        let picture = crate::DisplayPicture {
            top: field([10, 30]),
            bottom: Some(field([20, 40])),
        };
        let read = picture.observe().expect("a small picture can be read");
        let _ = tell.send(wait_for(&gfx, || read.completed()));
    });
    let rgb = told
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("reading both fields never returned");
    let expected: Vec<u8> = [10, 20, 30, 40]
        .into_iter()
        .flat_map(|row| [row; 4 * 3])
        .collect();
    assert_eq!(rgb, Some(Ok(expected)));
}

/// Poll before blocking. Metal's blocking wait checks its command buffer about once per
/// millisecond, which delays delivery of synchronous reads and completed frames.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn wait_for<B: Backend, T>(gfx: &B, mut ready: impl FnMut() -> Option<T>) -> Option<T> {
    use std::time::{Duration, Instant};

    const SPIN: Duration = Duration::from_millis(100);
    let start = Instant::now();
    while start.elapsed() < SPIN {
        gfx.poll(false);
        if let Some(result) = ready() {
            return Some(result);
        }
        std::thread::yield_now();
    }
    gfx.poll(true);
    ready()
}

pub(crate) enum CaptureWait {
    Block,
    #[cfg(not(target_arch = "wasm32"))]
    Poll,
}

pub(crate) fn capture<B: Backend>(picture: Picture<B>, wait: CaptureWait) -> Result<Frame, String> {
    let gfx = picture.texture.backend().clone();
    let (serial, transfer) = begin_capture(&picture.texture);
    let result = match wait {
        CaptureWait::Block => {
            if B::KIND.blocking_wait {
                gfx.wait(serial);
            }
            gfx.poll(false);
            transfer.result()
        }
        #[cfg(not(target_arch = "wasm32"))]
        CaptureWait::Poll => wait_for(&gfx, || transfer.result()),
    };
    result.ok_or("GPU capture did not complete")??;
    Ok(decode(picture, &transfer))
}

/// Waits until the GPU has finished every submission so far, without copying the picture
/// back. The returned frame keeps its numbers and size but carries no pixels.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn finish_without_pixels<B: Backend>(
    picture: Picture<B>,
    waits: &mut crate::FieldWaits,
) -> Frame {
    use std::time::{Duration, Instant};

    const SPIN: Duration = Duration::from_millis(100);
    let gfx = picture.texture.backend().clone();
    let start = Instant::now();
    let serial = gfx.submit(&List::new());
    let mut idle = false;
    while start.elapsed() < SPIN && !idle {
        waits.polls += 1;
        idle = gfx.completed() >= serial;
        if !idle {
            std::thread::yield_now();
        }
    }
    if !idle {
        waits.blocked += 1;
        gfx.wait(serial);
    }
    waits.fields += 1;
    waits.time += start.elapsed();
    without_pixels(picture)
}

/// Unread fields finished one field behind the GPU: the end of field N waits only for field
/// N-1, so the GPU renders field N while the worker encodes field N+1. At most one finished
/// field's work is still on the GPU when the next field ends.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct FieldLag {
    /// The serial of the previous field's end.
    previous: Option<alchemii_gfx::Serial>,
}

#[cfg(not(target_arch = "wasm32"))]
impl FieldLag {
    /// `submitted` is the field's last submission of the renderer's own work, if it made one
    /// since the field before: it already carries every command of the field so far, so it
    /// marks the field's end without another submission.
    pub(crate) fn finish<B: Backend>(
        &mut self,
        submitted: Option<alchemii_gfx::Serial>,
        picture: Picture<B>,
        waits: &mut crate::FieldWaits,
    ) -> Frame {
        let gfx = picture.texture.backend().clone();
        let start = std::time::Instant::now();
        let serial = if let Some(serial) = submitted {
            waits.own_marks += 1;
            serial
        } else {
            // An empty submission marks the end of the field.
            waits.empty_marks += 1;
            gfx.submit(&List::new())
        };
        if let Some(previous) = self.previous.replace(serial) {
            Self::wait(&gfx, previous, waits);
        }
        waits.fields += 1;
        waits.time += start.elapsed();
        without_pixels(picture)
    }

    /// Waits until the GPU has finished every field handed to [`Self::finish`].
    pub(crate) fn drain<B: Backend>(&mut self, gfx: &B, waits: &mut crate::FieldWaits) {
        if let Some(previous) = self.previous.take() {
            let start = std::time::Instant::now();
            Self::wait(gfx, previous, waits);
            waits.time += start.elapsed();
        }
    }

    fn wait<B: Backend>(gfx: &B, serial: alchemii_gfx::Serial, waits: &mut crate::FieldWaits) {
        if gfx.completed() < serial {
            waits.blocked += 1;
            gfx.wait(serial);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn without_pixels<B: Backend>(picture: Picture<B>) -> Frame {
    let Picture {
        mut frame, texture, ..
    } = picture;
    frame.width = texture.width() as usize;
    frame.height = texture.height() as usize;
    frame.rgb.clear();
    frame
}

fn decode<B: Backend>(picture: Picture<B>, transfer: &Transfer<B>) -> Frame {
    let Picture {
        mut frame, texture, ..
    } = picture;
    frame.width = texture.width() as usize;
    frame.height = texture.height() as usize;
    let width = frame.width;
    frame.rgb.clear();
    transfer.with_bytes(|bytes| {
        let rows = bytes.chunks_exact(transfer.stride).take(frame.height);
        frame.rgb.resize(rows.len() * width * 3, 0);
        // Fixed-size pixel copies per row vectorize; byte-slice appends per pixel do not.
        for (row, out) in rows.zip(frame.rgb.chunks_exact_mut(width * 3)) {
            let pixels = row[..width * 4].as_chunks::<4>().0;
            for (rgb, rgba) in out.as_chunks_mut::<3>().0.iter_mut().zip(pixels) {
                *rgb = [rgba[0], rgba[1], rgba[2]];
            }
        }
    });
    frame
}

/// Settles with the error scope's outcome: `None` when it caught nothing.
#[cfg(target_arch = "wasm32")]
async fn pop_error_scope<B: Backend>(gfx: &B) -> Option<String> {
    use std::{cell::RefCell, rc::Rc};
    let state: Rc<RefCell<(Option<alchemii_gfx::Settlement>, Option<std::task::Waker>)>> =
        Rc::default();
    let settled = Rc::clone(&state);
    gfx.pop_error_scope(Box::new(move |settlement| {
        let waker = {
            let mut state = settled.borrow_mut();
            state.0 = Some(settlement);
            state.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }));
    let settlement = std::future::poll_fn(|cx| {
        let mut state = state.borrow_mut();
        match state.0.take() {
            Some(settlement) => std::task::Poll::Ready(settlement),
            None => {
                state.1 = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        }
    })
    .await;
    (settlement.status != alchemii_gfx::Status::Ok).then_some(settlement.message)
}

#[cfg(target_arch = "wasm32")]
async fn checked_readback<B: Backend, T>(
    gfx: &B,
    allocate: impl Fn(bool) -> T,
) -> Result<T, String> {
    // WebGPU returns a handle even on failure. Resolve each allocation
    // group before encoding, so no invalid handle reaches a command buffer.
    // Dropping the group destroys all its transfers, including valid ones.
    let mut retry = false;
    loop {
        gfx.push_error_scope(alchemii_gfx::ErrorFilter::OutOfMemory);
        let transfers = allocate(retry);
        let Some(error) = pop_error_scope(gfx).await else {
            return Ok(transfers);
        };
        drop(transfers);
        if retry {
            return Err(format!(
                "GPU readback allocation failed after retry: {error}"
            ));
        }
        retry = true;
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn capture_async<B: Backend>(
    picture: Picture<B>,
    slot: &mut Option<Transfer<B>>,
) -> Result<Frame, String> {
    let texture = &picture.texture;
    let gfx = texture.backend().clone();
    // A capture is synchronous from the machine's point of view. Reuse
    // the staging slot instead of allocating one per field.
    let size = stride(texture) * texture.height();
    let transfer = match slot.take().filter(|t| gfx.read_size(t.slot) == size) {
        Some(mut transfer) => {
            transfer.stride = stride(texture) as usize;
            transfer
        }
        None => checked_readback(&gfx, |_| Transfer::allocate(texture)).await?,
    };
    let mut list = List::new();
    transfer.record(&mut list, texture, Aspect::All);
    submit_reads(&gfx, &list);
    transfer.wait().await?;
    let frame = decode(picture, &transfer);
    *slot = Some(transfer);
    Ok(frame)
}

#[cfg(target_arch = "wasm32")]
impl<B: Backend> EfbRead<B> {
    /// Reads both textures again into the same slots.
    pub fn submit(&mut self, colour: &GpuTexture<B>, depth: &GpuTexture<B>) {
        let mut list = List::new();
        self.colour.record(&mut list, colour, Aspect::All);
        self.depth.record(&mut list, depth, Aspect::Depth);
        submit_reads(colour.backend(), &list);
    }

    pub async fn exact(
        colour: &GpuTexture<B>,
        depth: &GpuTexture<B>,
        scale: u32,
        slot: &mut Option<Self>,
    ) -> Result<EfbSnapshot, String> {
        let mut read = match slot.take() {
            Some(read) => read,
            None => {
                checked_readback(colour.backend(), |_| Self {
                    colour: Transfer::allocate(colour),
                    depth: Transfer::allocate(depth),
                })
                .await?
            }
        };
        read.submit(colour, depth);
        read.colour.wait().await?;
        read.depth.wait().await?;
        let snapshot = read
            .completed(scale)
            .flatten()
            .ok_or_else(|| "GPU EFB read-back did not complete".to_string())?;
        *slot = Some(read);
        Ok(snapshot)
    }
}

#[cfg(target_arch = "wasm32")]
impl<B: Backend> CopyRead<B> {
    /// Submit all copies before starting any map, so each transfer owns an
    /// independent result and can be dropped as soon as its generation dies.
    pub async fn batch<'a>(
        gfx: &B,
        copies: impl Iterator<
            Item = (
                alchemii_render::Range,
                &'a crate::owned::OwnedTexture<B>,
                [u32; 2],
            ),
        >,
        scale: u32,
    ) -> Result<Vec<(alchemii_render::Range, Self)>, String>
    where
        B: 'a,
    {
        let copies: Vec<_> = copies.collect();
        let reads = checked_readback(gfx, |retry| {
            // On a retry only the requested generation is essential.
            copies
                .iter()
                .take(if retry { 1 } else { copies.len() })
                .map(|&(range, texture, size)| {
                    (
                        range,
                        Self {
                            transfer: Transfer::allocate(texture),
                            size: size.map(|n| n as usize),
                            scale: scale as usize,
                        },
                    )
                })
                .collect::<Vec<_>>()
        })
        .await?;
        let mut list = List::new();
        for ((_, texture, _), (_, read)) in copies.iter().zip(&reads) {
            read.transfer.record(&mut list, texture, Aspect::All);
        }
        submit_reads(gfx, &list);
        Ok(reads)
    }

    pub async fn exact(self) -> Result<CopyPixels, String> {
        self.transfer.wait().await?;
        self.completed()
            .flatten()
            .ok_or_else(|| "GPU copy read-back did not complete".into())
    }
}
