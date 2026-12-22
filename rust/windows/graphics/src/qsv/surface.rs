//! Owned system-memory frames and D3D11 staging readback for the QSV encoder.

use crate::capture::Device;
use anyhow::{Context, Result, bail, ensure};
use butterpollo_media_policy::rtsp::Negotiated;
use butterpollo_win_abi::qsv::*;
use std::{
    alloc::{Layout, alloc_zeroed, dealloc},
    mem::zeroed,
    ptr::NonNull,
    time::{Duration, Instant},
};
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT};

/// Bound on the GPU copy into the readback staging texture.
const READBACK_TIMEOUT: Duration = Duration::from_secs(2);

/// A C-owned aligned buffer for oneVPL surface planes and bitstreams.
pub(super) struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

impl AlignedBuffer {
    pub(super) fn new_zeroed(len: usize) -> Result<Self> {
        let layout = Layout::from_size_align(len.max(1), 32)
            .map_err(|error| anyhow::anyhow!("invalid aligned buffer layout: {error}"))?;
        // SAFETY: `layout` has a nonzero size and valid alignment; the returned block is owned
        // by this buffer and freed with the same layout in Drop.
        let ptr = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(ptr) else {
            bail!(
                "out of memory allocating {} bytes for Intel Quick Sync",
                len.max(1)
            );
        };
        Ok(Self { ptr, len, layout })
    }

    pub(super) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` came from `alloc_zeroed(self.layout)` and is freed exactly once.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

/// Dimensions and plane layout of a system-memory NV12 or P010 frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) row_bytes: usize,
    pub(super) pitch: usize,
    pub(super) uv_offset: usize,
    pub(super) total: usize,
}

impl Shape {
    pub(super) fn new(coded: &Negotiated) -> Result<Self> {
        let width = coded.width as usize;
        let height = coded.height as usize;
        ensure!(
            width > 0 && height > 0 && width.is_multiple_of(2) && height.is_multiple_of(2),
            "Intel Quick Sync requires even nonzero dimensions for NV12/P010"
        );
        let row_bytes = width
            .checked_mul(if coded.ten_bit() { 2 } else { 1 })
            .context("Quick Sync surface pitch overflow")?;
        let pitch = row_bytes.next_multiple_of(32);
        let rows = height.next_multiple_of(16);
        ensure!(
            pitch <= u16::MAX as usize,
            "Intel Quick Sync surface pitch is too large"
        );
        let y_size = pitch
            .checked_mul(rows)
            .context("Quick Sync luma plane size overflow")?;
        let uv_offset = y_size.next_multiple_of(32);
        let uv_size = pitch
            .checked_mul(rows / 2)
            .context("Quick Sync chroma plane size overflow")?;
        let total = uv_offset
            .checked_add(uv_size)
            .context("Quick Sync surface size overflow")?;
        Ok(Self {
            width,
            height,
            row_bytes,
            pitch,
            uv_offset,
            total,
        })
    }
}

/// One reusable system-memory `mfxFrameSurface1`. The rectangle stays boxed
/// so oneVPL may safely retain its address while the frame is in flight.
pub(super) struct SurfaceSlot {
    pub(super) surface: Box<mfxFrameSurface1>,
    _data: AlignedBuffer,
    pitch: usize,
    height: usize,
}

impl SurfaceSlot {
    pub(super) fn new(
        info: mfxFrameInfo,
        shape: Shape,
        vpl: bool,
        set_mem_type: bool,
    ) -> Result<Self> {
        let mut data = AlignedBuffer::new_zeroed(shape.total)?;
        let mut surface: Box<mfxFrameSurface1> = Box::new(unsafe {
            // SAFETY: mfxFrameSurface1 is a plain C struct; zeroing initializes all reserved and
            // union fields before the controls and plane pointers are set.
            zeroed()
        });
        // MFX_FRAMESURFACE1_VERSION = MFX_STRUCT_VERSION(1, 1).
        // Media SDK 1.x reserves this prefix and requires all zeros.
        if vpl {
            surface.Version.Version = 257;
        }
        surface.Info = info;
        // `mfxFrameData::MemType` was introduced in Media SDK 1.19; API 1.13–1.18 reserve that
        // word and require zero initialization.
        if set_mem_type {
            surface.Data.MemType = MFX_MEMTYPE_SYSTEM_MEMORY as u16;
        }
        surface.Data.__bindgen_anon_2.Pitch = shape.pitch as u16;
        let base = data.as_mut_ptr();
        surface.Data.__bindgen_anon_3.Y = base;
        // SAFETY: `uv_offset < shape.total` was checked when the Shape was built, so the chroma
        // pointer stays inside this buffer.
        surface.Data.__bindgen_anon_4.UV = unsafe { base.add(shape.uv_offset) };
        Ok(Self {
            surface,
            _data: data,
            pitch: shape.pitch,
            height: shape.height,
        })
    }

    pub(super) fn unlocked(&self) -> bool {
        self.surface.Data.Locked == 0
    }

    pub(super) fn as_mut_ptr(&mut self) -> *mut mfxFrameSurface1 {
        self.surface.as_mut() as *mut mfxFrameSurface1
    }
}

pub(super) struct StagingTexture {
    key: (u32, u32, DXGI_FORMAT),
    pub(super) texture: ID3D11Texture2D,
}

/// Serializes a D3D11 staging readback with the capture and conversion work
/// sharing the device context.
struct DeviceLock<'a>(&'a ID3D11Multithread);

impl<'a> DeviceLock<'a> {
    fn enter(lock: &'a ID3D11Multithread) -> Self {
        // SAFETY: `lock` is the live ID3D11Multithread interface of this encoder's D3D11 context;
        // Leave is called once in Drop.
        unsafe { lock.Enter() };
        Self(lock)
    }
}

impl Drop for DeviceLock<'_> {
    fn drop(&mut self) {
        // SAFETY: Enter was called on this live interface when the guard was created.
        unsafe { self.0.Leave() };
    }
}

/// # Safety
/// The mapping must remain readable for height * 3 / 2 rows of RowPitch bytes
/// from a separate staging texture of the requested NV12 or P010 dimensions.
unsafe fn copy_mapped_rows(
    mapped: &D3D11_MAPPED_SUBRESOURCE,
    slot: &mut SurfaceSlot,
    shape: Shape,
) -> Result<()> {
    ensure!(!mapped.pData.is_null(), "D3D11 returned no staging pointer");
    let row_pitch = mapped.RowPitch as usize;
    ensure!(
        row_pitch >= shape.row_bytes,
        "D3D11 staging row pitch {row_pitch} is smaller than the frame pitch {}",
        shape.row_bytes
    );
    ensure!(
        shape
            .height
            .checked_mul(shape.pitch)
            .is_some_and(|y_end| y_end <= shape.uv_offset)
            && shape
                .uv_offset
                .checked_add((shape.height / 2).saturating_mul(shape.pitch))
                .is_some_and(|end| end <= shape.total),
        "Quick Sync surface plane layout overflow"
    );
    ensure!(
        shape.pitch == slot.pitch
            && shape.height == slot.height
            && shape.total == slot._data.len()
            && shape.row_bytes <= shape.pitch,
        "Quick Sync surface shape does not match its allocation"
    );
    let chroma_start = row_pitch
        .checked_mul(shape.height)
        .context("D3D11 NV12/P010 chroma offset overflow")?;
    // SAFETY: the mapped staging texture has at least `height` luma rows and `height / 2`
    // interleaved chroma rows; the destination plane buffers were allocated for exactly this
    // shape and the two pointers and lengths stay inside the allocation and mapped region.
    unsafe {
        let source = mapped.pData.cast::<u8>();
        let source_uv = source.add(chroma_start);
        let destination = slot._data.as_mut_ptr();
        let destination_uv = destination.add(shape.uv_offset);
        if row_pitch == shape.pitch && shape.row_bytes == shape.pitch {
            std::ptr::copy_nonoverlapping(source, destination, shape.height * shape.pitch);
            std::ptr::copy_nonoverlapping(
                source_uv,
                destination_uv,
                (shape.height / 2) * shape.pitch,
            );
        } else {
            for row in 0..shape.height {
                std::ptr::copy_nonoverlapping(
                    source.add(row * row_pitch),
                    destination.add(row * shape.pitch),
                    shape.row_bytes,
                );
            }
            for row in 0..shape.height / 2 {
                std::ptr::copy_nonoverlapping(
                    source_uv.add(row * row_pitch),
                    destination_uv.add(row * shape.pitch),
                    shape.row_bytes,
                );
            }
        }
    }
    Ok(())
}

/// Copies a GPU NV12/P010 conversion target through a bounded staging texture
/// into `slot`'s system-memory plane buffers.
pub(super) fn readback(
    gpu: &Device,
    lock: &ID3D11Multithread,
    staging: &mut Option<StagingTexture>,
    source: &ID3D11Texture2D,
    slot: &mut SurfaceSlot,
    shape: Shape,
    format: DXGI_FORMAT,
) -> Result<()> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `source` is a live D3D11 texture and `desc` is a live out-structure.
    unsafe { source.GetDesc(&mut desc) };
    ensure!(
        desc.Width as usize == shape.width
            && desc.Height as usize == shape.height
            && desc.Format == format,
        "converted texture does not match the Quick Sync {}x{} input frame",
        shape.width,
        shape.height
    );
    let key = (desc.Width, desc.Height, desc.Format);
    if staging.as_ref().is_none_or(|texture| texture.key != key) {
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut created = None;
        // SAFETY: `staging_desc` is live and valid for a same-device staging texture; `created`
        // is a live out-pointer.
        unsafe {
            gpu.device
                .CreateTexture2D(&staging_desc, None, Some(&mut created))
        }
        .context("Quick Sync staging texture allocation")?;
        *staging = Some(StagingTexture {
            key,
            texture: created.context("D3D11 returned no Quick Sync staging texture")?,
        });
    }
    let staging_texture = &staging.as_ref().expect("staging set above").texture;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    let start = Instant::now();
    let mut guard = DeviceLock::enter(lock);
    // SAFETY: the staging texture and source belong to this device, have matching size and
    // format, and Map/Unmap pair around the copy. `slot`'s system-memory planes are sized for
    // the mapped frame and remain live in the slot.
    unsafe {
        gpu.context.CopyResource(staging_texture, source);
        gpu.context.Flush();
    }
    let mut spins = 0u32;
    loop {
        // SAFETY: `guard` holds the context lock and `staging_texture` matches this device.
        let status = unsafe {
            gpu.context.Map(
                staging_texture,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
        };
        match status {
            Ok(()) => {
                // SAFETY: `Map` succeeded under `guard`; copy while mapped, then unmap once.
                let result = unsafe { copy_mapped_rows(&mapped, slot, shape) };
                // SAFETY: pairs with the successful `Map` above while `guard` is held.
                unsafe { gpu.context.Unmap(staging_texture, 0) };
                return result;
            }
            Err(error)
                if error.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING =>
            {
                // Release the D3D11 multithread lock before backing off so capture and
                // conversion work sharing this context can continue while the copy retires.
                drop(guard);
                ensure!(
                    start.elapsed() < READBACK_TIMEOUT,
                    "timed out waiting for the Quick Sync staging texture"
                );
                if spins < 4 {
                    spins += 1;
                    std::thread::yield_now();
                } else {
                    crate::timing::wait(Duration::from_micros(200));
                }
                guard = DeviceLock::enter(lock);
            }
            Err(error) => return Err(error).context("mapping Quick Sync staging texture"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_lays_out_nv12_and_p010_with_aligned_chroma() {
        let nv12 = Negotiated {
            width: 1920,
            height: 1080,
            ..Negotiated::default()
        };
        let shape = Shape::new(&nv12).unwrap();
        assert_eq!(shape.pitch, 1920);
        assert_eq!(shape.uv_offset % 32, 0);
        assert_eq!(shape.uv_offset, 1920 * 1088);
        assert_eq!(shape.total, shape.uv_offset + 1920 * 544);

        let p010 = Negotiated {
            width: 1920,
            height: 1080,
            hdr: true,
            ..Negotiated::default()
        };
        let shape = Shape::new(&p010).unwrap();
        assert_eq!(shape.pitch, 3840);
        assert_eq!(shape.uv_offset, 3840 * 1088);
        assert_eq!(shape.total, shape.uv_offset + 3840 * 544);

        let odd = Negotiated {
            width: 1919,
            height: 1080,
            ..Negotiated::default()
        };
        assert!(Shape::new(&odd).is_err());
    }

    #[test]
    fn p010_readback_skips_source_padding_and_leaves_encoded_padding_zero() {
        let config = Negotiated {
            width: 18,
            height: 18,
            hdr: true,
            ..Negotiated::default()
        };
        let shape = Shape::new(&config).unwrap();
        assert_eq!(
            (shape.row_bytes, shape.pitch, shape.uv_offset),
            (36, 64, 64 * 32)
        );
        let info = super::super::config::frame_info(&config);
        let mut slot = SurfaceSlot::new(info, shape, false, false).unwrap();
        let legacy_19 = SurfaceSlot::new(info, shape, false, true).unwrap();
        let modern = SurfaceSlot::new(info, shape, true, true).unwrap();
        // SAFETY: all headers are fully initialized, including the version union.
        unsafe {
            assert_eq!(slot.surface.Version.Version, 0);
            assert_eq!(slot.surface.Data.MemType, 0);
            assert_eq!(legacy_19.surface.Version.Version, 0);
            assert_eq!(
                legacy_19.surface.Data.MemType,
                MFX_MEMTYPE_SYSTEM_MEMORY as u16
            );
            assert_eq!(modern.surface.Version.Version, 257);
            assert_eq!(
                modern.surface.Data.MemType,
                MFX_MEMTYPE_SYSTEM_MEMORY as u16
            );
        }
        let mut pixels = vec![0xA5u8; 48 * 27];
        for (row, line) in pixels.as_chunks_mut::<48>().0.iter_mut().enumerate() {
            line[..36].fill((row + 1) as u8);
        }
        let mut mapping = D3D11_MAPPED_SUBRESOURCE {
            pData: pixels.as_mut_ptr().cast(),
            RowPitch: 48,
            DepthPitch: 0,
        };
        // SAFETY: pixels holds all 27 rows, with 48 bytes of stride, separate from the slot.
        unsafe { copy_mapped_rows(&mapping, &mut slot, shape) }.unwrap();
        // SAFETY: the entire aligned block is initialized and still owned by slot.
        let result = unsafe { std::slice::from_raw_parts(slot._data.as_mut_ptr(), shape.total) };
        for (row, line) in result.as_chunks::<64>().0.iter().enumerate() {
            let expected = match row {
                0..=17 => row + 1,
                32..=40 => row - 32 + 19,
                _ => 0,
            };
            assert!(line[..36].iter().all(|&b| b == expected as u8));
            assert!(line[36..].iter().all(|&b| b == 0));
        }
        mapping.RowPitch = 35;
        // SAFETY: a short pitch needs fewer bytes than the original mapping.
        assert!(unsafe { copy_mapped_rows(&mapping, &mut slot, shape) }.is_err());
    }

    #[test]
    fn nv12_contiguous_readback_coalesces_planes_and_leaves_padding_zero() {
        let config = Negotiated {
            width: 32,
            height: 18,
            hdr: false,
            ..Negotiated::default()
        };
        let shape = Shape::new(&config).unwrap();
        assert_eq!(
            (shape.row_bytes, shape.pitch, shape.uv_offset),
            (32, 32, 32 * 32)
        );
        let info = super::super::config::frame_info(&config);
        let mut slot = SurfaceSlot::new(info, shape, true, true).unwrap();
        let mut pixels = vec![0xA5u8; 32 * 27];
        for (row, line) in pixels.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            line.fill((row + 1) as u8);
        }
        let mapping = D3D11_MAPPED_SUBRESOURCE {
            pData: pixels.as_mut_ptr().cast(),
            RowPitch: 32,
            DepthPitch: 0,
        };
        // SAFETY: pixels holds all 27 contiguous 32-byte rows, separate from the slot.
        unsafe { copy_mapped_rows(&mapping, &mut slot, shape) }.unwrap();
        // SAFETY: the entire aligned block is initialized and still owned by slot.
        let result = unsafe { std::slice::from_raw_parts(slot._data.as_mut_ptr(), shape.total) };
        for (row, line) in result.as_chunks::<32>().0.iter().enumerate() {
            let expected = match row {
                0..=17 => row + 1,
                32..=40 => row - 32 + 19,
                _ => 0,
            };
            assert!(
                line.iter().all(|&b| b == expected as u8),
                "unexpected bytes in row {row}"
            );
        }
    }
}
