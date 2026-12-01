//! Frames from CEF to surfaces GPUI draws. CEF lends each frame as an
//! IOSurface for the length of a callback; it is copied, on the GPU, into a
//! pixel buffer of ours. Two per page, used in turn, so the one GPUI is
//! drawing is never the one being written.

use std::{cell::RefCell, ffi::c_void, ptr::NonNull};

use core_foundation::{base::TCFType, boolean::CFBoolean, dictionary::CFDictionary, string::CFString};
use core_video::pixel_buffer::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferLockBaseAddress,
    CVPixelBufferRef, CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelFormatType_32BGRA,
};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice,
    MTLDevice, MTLPixelFormat, MTLTextureDescriptor, MTLTextureUsage,
};

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferGetIOSurface(buffer: CVPixelBufferRef) -> *mut c_void;
}

struct Gpu {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
}

thread_local! {
    static GPU: RefCell<Option<Gpu>> = const { RefCell::new(None) };
}

fn with_gpu<R>(f: impl FnOnce(&Gpu) -> Option<R>) -> Option<R> {
    GPU.with_borrow_mut(|gpu| {
        if gpu.is_none() {
            let device = MTLCreateSystemDefaultDevice()?;
            let queue = device.newCommandQueue()?;
            *gpu = Some(Gpu { device, queue });
        }
        f(gpu.as_ref()?)
    })
}

/// A page's (or popup's) picture: what GPUI draws, and the spare.
#[derive(Default)]
pub struct Frames {
    shown: Option<CVPixelBuffer>,
    spare: Option<CVPixelBuffer>,
}

impl Frames {
    pub fn shown(&self) -> Option<CVPixelBuffer> {
        self.shown.clone()
    }

    pub fn clear(&mut self) {
        self.shown = None;
        self.spare = None;
    }

    /// The buffer to write next, `width`x`height` device px.
    fn next(&mut self, width: usize, height: usize) -> Option<CVPixelBuffer> {
        let fits = |b: &CVPixelBuffer| b.get_width() == width && b.get_height() == height;
        let buffer = match self.spare.take() {
            Some(b) if fits(&b) => b,
            _ => new_buffer(width, height)?,
        };
        Some(buffer)
    }

    fn present(&mut self, buffer: CVPixelBuffer) {
        self.spare = self.shown.replace(buffer);
    }

    /// Copies CEF's IOSurface (valid only during the paint callback).
    pub fn copy_surface(&mut self, surface: *mut c_void) -> bool {
        let Some(surface) = NonNull::new(surface.cast::<IOSurfaceRef>()) else { return false };
        // SAFETY: CEF keeps the surface alive for the callback we're in.
        let surface = unsafe { surface.as_ref() };
        let (width, height) = (surface.width(), surface.height());
        if width == 0 || height == 0 {
            return false;
        }
        let Some(buffer) = self.next(width, height) else { return false };
        // SAFETY: an IOSurface-backed buffer (we asked for one) owns its surface.
        let Some(target) = NonNull::new(unsafe { CVPixelBufferGetIOSurface(buffer.as_concrete_TypeRef()) }.cast::<IOSurfaceRef>())
        else {
            return false;
        };
        let target = unsafe { target.as_ref() };
        let copied = with_gpu(|gpu| {
            let texture = |s: &IOSurfaceRef| {
                let desc = unsafe {
                    MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                        MTLPixelFormat::BGRA8Unorm,
                        width,
                        height,
                        false,
                    )
                };
                desc.setUsage(MTLTextureUsage::ShaderRead);
                gpu.device.newTextureWithDescriptor_iosurface_plane(&desc, s, 0)
            };
            let (from, to) = (texture(surface)?, texture(target)?);
            let commands = gpu.queue.commandBuffer()?;
            let blit = commands.blitCommandEncoder()?;
            unsafe { blit.copyFromTexture_toTexture(&from, &to) };
            blit.endEncoding();
            commands.commit();
            commands.waitUntilCompleted();
            Some(())
        })
        .is_some();
        if copied {
            self.present(buffer);
        }
        copied
    }

    /// Copies a software frame: `width`x`height` BGRA rows.
    pub fn copy_pixels(&mut self, pixels: &[u8], width: usize, height: usize) -> bool {
        if width == 0 || height == 0 || pixels.len() < width * height * 4 {
            return false;
        }
        let Some(buffer) = self.next(width, height) else { return false };
        let raw = buffer.as_concrete_TypeRef();
        // SAFETY: locked for the copy; rows stay within both buffers.
        unsafe {
            if CVPixelBufferLockBaseAddress(raw, 0) != 0 {
                return false;
            }
            let base = CVPixelBufferGetBaseAddress(raw).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRow(raw);
            for row in 0..height {
                std::ptr::copy_nonoverlapping(pixels.as_ptr().add(row * width * 4), base.add(row * stride), width * 4);
            }
            CVPixelBufferUnlockBaseAddress(raw, 0);
        }
        self.present(buffer);
        true
    }
}

fn new_buffer(width: usize, height: usize) -> Option<CVPixelBuffer> {
    let none: CFDictionary<CFString, core_foundation::base::CFType> = CFDictionary::from_CFType_pairs(&[]);
    let options = unsafe {
        CFDictionary::from_CFType_pairs(&[
            (CFString::wrap_under_get_rule(kCVPixelBufferIOSurfacePropertiesKey), none.as_CFType()),
            (CFString::wrap_under_get_rule(kCVPixelBufferMetalCompatibilityKey), CFBoolean::true_value().as_CFType()),
        ])
    };
    CVPixelBuffer::new(kCVPixelFormatType_32BGRA, width, height, Some(&options)).ok()
}
