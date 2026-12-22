//! DXGI desktop duplication.
//!
//! One duplicator per game monitor, owned by the capture thread. We keep a
//! GPU-side copy of the latest desktop image and read back only the small
//! regions we need, so the cost per game frame is a few hundred KB, not 14 MB.
//! `AcquireNextFrame` blocks until the game presents a frame, which makes the
//! tracker frame-synchronous, and `LastPresentTime` gives the exact frame time
//! (QPC, the same clock as `util::now_s`), so speed estimates are not blurred by
//! scheduling jitter. Windows excluded from capture (our overlay) never appear.

use anyhow::{Result, bail};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::util::qpc_to_s;

pub enum Acquired {
    /// A new desktop frame was presented at this time (seconds, QPC clock).
    New(f64),
    /// Nothing changed within the timeout.
    Timeout,
}

/// A pixel rectangle (output-local coordinates) as tightly packed BGRA.
pub struct Region {
    pub data: Vec<u8>,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub struct Duplicator {
    ctx: ID3D11DeviceContext,
    device: ID3D11Device,
    dup: IDXGIOutputDuplication,
    last: Option<ID3D11Texture2D>, // GPU copy of the newest frame; created from the first frame's real format
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    format: DXGI_FORMAT,
    pub desktop: RECT, // this output's rectangle in virtual-screen coordinates
    pub width: u32,
    pub height: u32,
    pub frames: u64,
}

impl Duplicator {
    /// Duplicate the output that contains the screen point `(px, py)`.
    pub fn new(px: i32, py: i32) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut ai = 0;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut oi = 0;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let desc = output.GetDesc()?;
                    let r = desc.DesktopCoordinates;
                    if px < r.left || px >= r.right || py < r.top || py >= r.bottom {
                        continue;
                    }
                    let mut device: Option<ID3D11Device> = None;
                    let mut ctx: Option<ID3D11DeviceContext> = None;
                    let base: IDXGIAdapter = adapter.cast()?;
                    D3D11CreateDevice(&base, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                                      None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx))?;
                    let (device, ctx) = (device.unwrap(), ctx.unwrap());
                    // Ask for an SDR (B8G8R8A8) desktop: on an HDR monitor Windows tone-maps it for us.
                    // Older Windows / drivers fall back to the plain call (then HDR is converted on the CPU).
                    let dup = match output.cast::<IDXGIOutput5>().and_then(|o5| o5.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])) {
                        Ok(d) => d,
                        Err(e) => {
                            log::info!("DuplicateOutput1 unavailable ({e}); using DuplicateOutput");
                            output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?
                        }
                    };
                    let od = dup.GetDesc();
                    let (width, height) = (od.ModeDesc.Width, od.ModeDesc.Height);
                    let format = DXGI_FORMAT_B8G8R8A8_UNORM; // replaced by the real frame format on the first frame
                    return Ok(Self { ctx, device, dup, last: None, staging: None, format, desktop: r, width, height, frames: 0 });
                }
            }
        }
        bail!("no DXGI output contains the point ({px}, {py})")
    }

    /// Wait up to `timeout_ms` for the next presented frame and remember it.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Acquired> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) {
                Ok(()) => {
                    let mut new = false;
                    if info.LastPresentTime != 0 {
                        if let Some(r) = res {
                            let tex: ID3D11Texture2D = r.cast()?;
                            let mut fd = D3D11_TEXTURE2D_DESC::default();
                            tex.GetDesc(&mut fd);
                            if self.last.is_none() || self.format != fd.Format || (self.width, self.height) != (fd.Width, fd.Height) {
                                if fd.Format != DXGI_FORMAT_B8G8R8A8_UNORM && fd.Format != DXGI_FORMAT_R16G16B16A16_FLOAT {
                                    self.dup.ReleaseFrame()?;
                                    bail!("desktop frame format {:?} not supported", fd.Format);
                                }
                                if fd.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                                    log::info!("HDR frames: converting half-float to sRGB on the CPU");
                                }
                                let td = D3D11_TEXTURE2D_DESC {
                                    Width: fd.Width, Height: fd.Height, MipLevels: 1, ArraySize: 1, Format: fd.Format,
                                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT,
                                    BindFlags: 0, CPUAccessFlags: 0, MiscFlags: 0,
                                };
                                let mut t: Option<ID3D11Texture2D> = None;
                                self.device.CreateTexture2D(&td, None, Some(&mut t))?;
                                self.last = t;
                                self.staging = None;
                                (self.format, self.width, self.height) = (fd.Format, fd.Width, fd.Height);
                            }
                            self.ctx.CopyResource(self.last.as_ref().unwrap(), &tex);
                            new = true;
                        }
                    }
                    self.dup.ReleaseFrame()?;
                    if new {
                        self.frames += 1;
                        Ok(Acquired::New(qpc_to_s(info.LastPresentTime)))
                    } else {
                        Ok(Acquired::Timeout) // pointer-only update
                    }
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(Acquired::Timeout),
                Err(e) => Err(e.into()), // ACCESS_LOST etc.: caller recreates the duplicator
            }
        }
    }

    /// Read a rectangle (output-local pixels) of the latest frame as tightly packed BGRA.
    pub fn read(&mut self, x: i32, y: i32, w: i32, h: i32) -> Option<Region> {
        let last = self.last.as_ref()?;
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(self.width as i32), (y + h).min(self.height as i32));
        if x1 - x0 < 2 || y1 - y0 < 2 {
            return None;
        }
        let (rw, rh) = ((x1 - x0) as u32, (y1 - y0) as u32);
        unsafe {
            let need_new = !matches!(&self.staging, Some((sw, sh, _)) if *sw >= rw && *sh >= rh);
            if need_new {
                let (sw, sh) = ((rw + 63) & !63, (rh + 63) & !63); // round up so small size changes reuse it
                let td = D3D11_TEXTURE2D_DESC {
                    Width: sw, Height: sh, MipLevels: 1, ArraySize: 1, Format: self.format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0,
                };
                let mut t: Option<ID3D11Texture2D> = None;
                self.device.CreateTexture2D(&td, None, Some(&mut t)).ok()?;
                self.staging = Some((sw, sh, t?));
            }
            let staging = &self.staging.as_ref()?.2;
            let bx = D3D11_BOX { left: x0 as u32, top: y0 as u32, front: 0, right: x1 as u32, bottom: y1 as u32, back: 1 };
            self.ctx.CopySubresourceRegion(staging, 0, 0, 0, 0, last, 0, Some(&bx));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).ok()?;
            let mut out = vec![0u8; (rw * rh * 4) as usize];
            if self.format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                for row in 0..rh as usize {
                    let src = std::slice::from_raw_parts((m.pData as *const u8).add(row * m.RowPitch as usize) as *const u16, rw as usize * 4);
                    for (px, dst) in src.chunks_exact(4).zip(out[row * rw as usize * 4..(row + 1) * rw as usize * 4].chunks_exact_mut(4)) {
                        // scRGB (linear, 1.0 = SDR white) -> sRGB BGRA
                        dst[0] = srgb8(f16_to_f32(px[2]));
                        dst[1] = srgb8(f16_to_f32(px[1]));
                        dst[2] = srgb8(f16_to_f32(px[0]));
                        dst[3] = 255;
                    }
                }
            } else {
                for row in 0..rh as usize {
                    let src = std::slice::from_raw_parts((m.pData as *const u8).add(row * m.RowPitch as usize), rw as usize * 4);
                    out[row * rw as usize * 4..(row + 1) * rw as usize * 4].copy_from_slice(src);
                }
            }
            self.ctx.Unmap(staging, 0);
            Some(Region { data: out, x: x0, y: y0, w: rw as i32, h: rh as i32 })
        }
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let (s, e, m) = (((h >> 15) & 1) as u32, ((h >> 10) & 0x1f) as u32, (h & 0x3ff) as u32);
    let bits = if e == 0 {
        if m == 0 {
            s << 31
        } else {
            let (mut e2, mut mm) = (127 - 15 + 1, m);
            while mm & 0x400 == 0 {
                mm <<= 1;
                e2 -= 1;
            }
            (s << 31) | ((e2 as u32) << 23) | ((mm & 0x3ff) << 13)
        }
    } else if e == 31 {
        (s << 31) | 0x7f80_0000 | (m << 13)
    } else {
        (s << 31) | ((e + 112) << 23) | (m << 13)
    };
    f32::from_bits(bits)
}

fn srgb8(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let e = if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (e * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0xC000), -2.0);
        assert!((f16_to_f32(0x3555) - 0.333).abs() < 0.001);
        assert!(f16_to_f32(0x0001) > 0.0 && f16_to_f32(0x0001) < 1e-6); // subnormal
        assert_eq!((srgb8(0.0), srgb8(1.0), srgb8(2.0)), (0, 255, 255));
        assert!((srgb8(0.214) as i32 - 128).abs() <= 2); // linear 0.214 ~ sRGB mid grey
    }
}
