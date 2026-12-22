//! PyroWave's Metal decoder writes the textures SDL samples on the same command queue.
//! A picture's lease keeps them out of the decoder until the presenter replaces it.

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, OnceLock};

use sdl3_sys::everything::*;

use super::GpuConfig;

type TextureForWrite = unsafe extern "C" fn(*mut SDL_GPUDevice, *mut SDL_GPUTexture) -> *mut c_void;

unsafe extern "C" {
    fn nj_pyrowave_create(
        queue: *mut c_void,
        width: i32,
        height: i32,
        full: bool,
        result: *mut *mut c_void,
    ) -> i32;
    fn nj_pyrowave_destroy(handle: *mut c_void);
    fn nj_pyrowave_clear(handle: *mut c_void);
    fn nj_pyrowave_push(handle: *mut c_void, data: *const u8, size: usize) -> i32;
    fn nj_pyrowave_ready(handle: *mut c_void, partial: bool) -> bool;
    fn nj_pyrowave_decode(
        handle: *mut c_void,
        device: *mut SDL_GPUDevice,
        gpu_textures: *const *mut SDL_GPUTexture,
        for_write: TextureForWrite,
    ) -> i32;
}

struct Decoder(*mut c_void);

// SAFETY: Only the decoder thread calls the SDK, including after a reconnect.
unsafe impl Send for Decoder {}

impl Decoder {
    fn new(queue: *mut c_void, width: u32, height: u32, full: bool) -> Result<Self, String> {
        let mut handle = ptr::null_mut();
        // SAFETY: The queue is SDL's live queue or null for the probe. The bridge retains it.
        let error =
            unsafe { nj_pyrowave_create(queue, width as i32, height as i32, full, &mut handle) };
        if error != 0 {
            return Err(format!(
                "the PyroWave Metal decoder did not start (error {error})"
            ));
        }
        Ok(Self(handle))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: The bridge gave us one retained reference on success.
        unsafe { nj_pyrowave_destroy(self.0) };
    }
}

pub fn probe() -> Result<(), String> {
    static RESULT: OnceLock<Result<(), String>> = OnceLock::new();
    RESULT
        .get_or_init(|| Decoder::new(ptr::null_mut(), 128, 128, false).map(drop))
        .clone()
}

pub struct Textures {
    device: *mut SDL_GPUDevice,
    sets: Vec<[*mut SDL_GPUTexture; 3]>,
}

// SAFETY: SDL texture creation and release are thread safe. The decoder writes a set only
// under an exclusive lease, which it hands to the presenter after committing the decode.
unsafe impl Send for Textures {}
// SAFETY: The sets never move or change after creation. The lease orders access as above.
unsafe impl Sync for Textures {}

impl Textures {
    pub fn set(&self, index: usize) -> [*mut SDL_GPUTexture; 3] {
        self.sets[index]
    }
}

impl Drop for Textures {
    fn drop(&mut self) {
        // SAFETY: The renderer outlives the stream and its cached decoder. SDL defers release
        // until the last draw completes. Metal command buffers retain their own references.
        unsafe {
            for &texture in self.sets.iter().flatten().filter(|t| !t.is_null()) {
                SDL_ReleaseGPUTexture(self.device, texture);
            }
        }
    }
}

pub struct GpuDecoder {
    decoder: Decoder,
    config: GpuConfig,
    pub textures: Arc<Textures>,
    for_write: TextureForWrite,
    stalled: bool,
}

impl GpuDecoder {
    pub fn for_renderer(device: *mut c_void, config: GpuConfig) -> Result<Self, String> {
        let device = device.cast::<SDL_GPUDevice>();
        if device.is_null() {
            return Err("PyroWave needs the Metal GPU renderer".into());
        }
        // SAFETY: The stream borrows its renderer's device. Both properties are supplied by
        // metal-gpu-textures.patch and the function pointer has the signature above.
        unsafe {
            let props = SDL_GetGPUDeviceProperties(device);
            let queue = SDL_GetPointerProperty(
                props,
                c"SDL.gpu.device.metal.command_queue".as_ptr(),
                ptr::null_mut(),
            );
            let write = SDL_GetPointerProperty(
                props,
                c"SDL.gpu.device.metal.texture_for_write".as_ptr(),
                ptr::null_mut(),
            );
            if queue.is_null() || write.is_null() {
                return Err("SDL cannot share its Metal queue and textures".into());
            }
            let decoder = Decoder::new(queue, config.width, config.height, config.chroma444)?;
            let mut textures = Textures {
                device,
                sets: vec![[ptr::null_mut(); 3]; config.slots],
            };
            for set in &mut textures.sets {
                for (plane, texture) in set.iter_mut().enumerate() {
                    let (width, height) = config.plane_size(plane);
                    *texture = SDL_CreateGPUTexture(
                        device,
                        &SDL_GPUTextureCreateInfo {
                            r#type: SDL_GPU_TEXTURETYPE_2D,
                            format: if config.ten_bit {
                                SDL_GPU_TEXTUREFORMAT_R16_UNORM
                            } else {
                                SDL_GPU_TEXTUREFORMAT_R8_UNORM
                            },
                            usage: SDL_GPU_TEXTUREUSAGE_SAMPLER
                                | SDL_GPU_TEXTUREUSAGE_COMPUTE_STORAGE_WRITE,
                            width,
                            height,
                            layer_count_or_depth: 1,
                            num_levels: 1,
                            sample_count: SDL_GPU_SAMPLECOUNT_1,
                            ..Default::default()
                        },
                    );
                    if texture.is_null() {
                        return Err(format!(
                            "cannot create a PyroWave Metal plane: {}",
                            crate::sdl::error()
                        ));
                    }
                }
            }
            let for_write = std::mem::transmute::<*mut c_void, TextureForWrite>(write);
            Ok(Self {
                decoder,
                config,
                textures: Arc::new(textures),
                for_write,
                stalled: false,
            })
        }
    }

    pub fn config(&self) -> GpuConfig {
        self.config
    }

    pub fn stalled(&self) -> bool {
        self.stalled
    }

    pub fn clear(&mut self) {
        // SAFETY: The decoder is live and this thread owns it.
        unsafe { nj_pyrowave_clear(self.decoder.0) };
    }

    pub fn push_packet(&mut self, data: &[u8]) -> Result<(), i32> {
        // SAFETY: The SDK copies the packet before returning.
        let result = unsafe { nj_pyrowave_push(self.decoder.0, data.as_ptr(), data.len()) };
        if result == 0 { Ok(()) } else { Err(result) }
    }

    pub fn is_ready(&self, partial: bool) -> bool {
        // SAFETY: The decoder is live and this thread owns it.
        unsafe { nj_pyrowave_ready(self.decoder.0, partial) }
    }

    pub fn decode(&mut self, set: usize) -> Result<(), String> {
        // SAFETY: The caller holds the lease. The bridge waits for an available decode slot
        // before calling `for_write` so SDL never cycles a texture ahead of the semaphore
        // wait. The command buffer retains all three Metal textures on submission.
        let result = unsafe {
            let gpu_textures = self.textures.set(set);
            nj_pyrowave_decode(
                self.decoder.0,
                self.textures.device,
                gpu_textures.as_ptr(),
                self.for_write,
            )
        };
        if result != 0 {
            self.stalled = true;
            if result == libc::ETIMEDOUT {
                return Err("PyroWave Metal decode did not finish in two seconds".into());
            }
            return Err(format!("PyroWave Metal decode failed (error {result})"));
        }
        Ok(())
    }
}
