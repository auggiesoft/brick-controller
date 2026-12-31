// Copyright 2026 the Brick Controller contributors
// SPDX-License-Identifier: GPL-3.0-only

//! Minimal Linux DRM/KMS dumb-buffer scanout for panels that do not drive
//! `/dev/fb0` (such as the TrimUI Smart Pro S `sunxi-drm` display).
//!
//! Uses direct DRM mode-setting ioctls with zero external dependencies so the
//! binary remains static `aarch64-musl`. Allocates two 32 bpp XRGB8888 dumb
//! buffers (matching `Canvas`'s BGRA byte order) and flips between them with
//! `DRM_IOCTL_MODE_SETCRTC`.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::io::AsRawFd;

const DRM_IOCTL_MODE_GETRESOURCES: libc::c_ulong = 0xc040_64a0;
const DRM_IOCTL_MODE_GETCONNECTOR: libc::c_ulong = 0xc050_64a7;
const DRM_IOCTL_MODE_GETENCODER: libc::c_ulong = 0xc014_64a6;
const DRM_IOCTL_MODE_SETCRTC: libc::c_ulong = 0xc068_64a2;
const DRM_IOCTL_MODE_ADDFB: libc::c_ulong = 0xc01c_64ae;
const DRM_IOCTL_MODE_RMFB: libc::c_ulong = 0xc004_64af;
const DRM_IOCTL_MODE_CREATE_DUMB: libc::c_ulong = 0xc020_64b2;
const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = 0xc010_64b3;
const DRM_IOCTL_MODE_DESTROY_DUMB: libc::c_ulong = 0xc004_64b4;

const DRM_MODE_CONNECTED: u32 = 1;
const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCrtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: DrmModeModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeGetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeFbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeCreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeMapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Default)]
struct DrmModeDestroyDumb {
    handle: u32,
}

fn drm_ioctl<T>(fd: libc::c_int, request: libc::c_ulong, arg: &mut T) -> io::Result<()> {
    let rc = unsafe { libc::ioctl(fd, request as _, arg as *mut T) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(crate) struct DrmBuffer {
    handle: u32,
    fb_id: u32,
    ptr: *mut u8,
    size: usize,
    pitch: usize,
}

impl DrmBuffer {
    fn create(fd: libc::c_int, width: u32, height: u32) -> io::Result<Self> {
        let mut create = DrmModeCreateDumb {
            width,
            height,
            bpp: 32,
            ..Default::default()
        };
        drm_ioctl(fd, DRM_IOCTL_MODE_CREATE_DUMB, &mut create)?;

        let mut fb = DrmModeFbCmd {
            width,
            height,
            pitch: create.pitch,
            bpp: 32,
            depth: 24,
            handle: create.handle,
            ..Default::default()
        };
        if let Err(e) = drm_ioctl(fd, DRM_IOCTL_MODE_ADDFB, &mut fb) {
            let mut destroy = DrmModeDestroyDumb {
                handle: create.handle,
            };
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut destroy);
            return Err(e);
        }

        let mut map = DrmModeMapDumb {
            handle: create.handle,
            ..Default::default()
        };
        if let Err(e) = drm_ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &mut map) {
            let mut fb_id = fb.fb_id;
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_RMFB, &mut fb_id);
            let mut destroy = DrmModeDestroyDumb {
                handle: create.handle,
            };
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut destroy);
            return Err(e);
        }

        let size = create.size as usize;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                map.offset as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            let err = io::Error::last_os_error();
            let mut fb_id = fb.fb_id;
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_RMFB, &mut fb_id);
            let mut destroy = DrmModeDestroyDumb {
                handle: create.handle,
            };
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut destroy);
            return Err(err);
        }
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0, size) };

        Ok(Self {
            handle: create.handle,
            fb_id: fb.fb_id,
            ptr: ptr as *mut u8,
            size,
            pitch: create.pitch as usize,
        })
    }

    fn destroy(&mut self, fd: libc::c_int) {
        if !self.ptr.is_null() {
            unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.size) };
            self.ptr = std::ptr::null_mut();
        }
        if self.fb_id != 0 {
            let mut fb_id = self.fb_id;
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_RMFB, &mut fb_id);
            self.fb_id = 0;
        }
        if self.handle != 0 {
            let mut destroy = DrmModeDestroyDumb {
                handle: self.handle,
            };
            let _ = drm_ioctl(fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut destroy);
            self.handle = 0;
        }
    }
}

pub(crate) struct DrmOutput {
    file: File,
    crtc_id: u32,
    connector_id: u32,
    mode: DrmModeModeInfo,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) stride: usize,
    buffers: [DrmBuffer; 2],
}

impl DrmOutput {
    pub(crate) fn open(path: &str) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();

        let mut res = DrmModeCardRes::default();
        drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res)?;

        let mut fbs = vec![0u32; res.count_fbs as usize];
        let mut crtcs = vec![0u32; res.count_crtcs as usize];
        let mut connectors = vec![0u32; res.count_connectors as usize];
        let mut encoders = vec![0u32; res.count_encoders as usize];
        res.fb_id_ptr = fbs.as_mut_ptr() as u64;
        res.crtc_id_ptr = crtcs.as_mut_ptr() as u64;
        res.connector_id_ptr = connectors.as_mut_ptr() as u64;
        res.encoder_id_ptr = encoders.as_mut_ptr() as u64;
        drm_ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res)?;

        let mut chosen = None;
        for &conn_id in &connectors {
            let mut conn = DrmModeGetConnector {
                connector_id: conn_id,
                ..Default::default()
            };
            if drm_ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut conn).is_err() {
                continue;
            }
            if conn.connection != DRM_MODE_CONNECTED || conn.count_modes == 0 {
                continue;
            }
            let mut modes = vec![DrmModeModeInfo::default(); conn.count_modes as usize];
            let mut conn_encoders = vec![0u32; conn.count_encoders as usize];
            let mut props = vec![0u32; conn.count_props as usize];
            let mut prop_values = vec![0u64; conn.count_props as usize];
            conn.modes_ptr = modes.as_mut_ptr() as u64;
            conn.encoders_ptr = conn_encoders.as_mut_ptr() as u64;
            conn.props_ptr = props.as_mut_ptr() as u64;
            conn.prop_values_ptr = prop_values.as_mut_ptr() as u64;
            drm_ioctl(fd, DRM_IOCTL_MODE_GETCONNECTOR, &mut conn)?;

            let mode = modes
                .iter()
                .copied()
                .find(|m| m.type_ & DRM_MODE_TYPE_PREFERRED != 0)
                .unwrap_or(modes[0]);
            let crtc_id = resolve_crtc(fd, conn.encoder_id, &conn_encoders, &crtcs)
                .ok_or_else(|| io::Error::other("no CRTC available for connected DRM display"))?;
            chosen = Some((conn_id, crtc_id, mode));
            break;
        }

        let (connector_id, crtc_id, mode) =
            chosen.ok_or_else(|| io::Error::other("no connected DRM display found"))?;

        let width = mode.hdisplay as u32;
        let height = mode.vdisplay as u32;
        let buf0 = DrmBuffer::create(fd, width, height)?;
        let buf1 = match DrmBuffer::create(fd, width, height) {
            Ok(b) => b,
            Err(e) => {
                let mut b0 = buf0;
                b0.destroy(fd);
                return Err(e);
            }
        };
        let stride = buf0.pitch;
        eprintln!(
            "drm: {path} {width}x{height} stride={stride} crtc={crtc_id} conn={connector_id}"
        );

        Ok(Self {
            file,
            crtc_id,
            connector_id,
            mode,
            width: width as usize,
            height: height as usize,
            stride,
            buffers: [buf0, buf1],
        })
    }

    pub(crate) fn buffer(&self, index: usize) -> &[u8] {
        let buf = &self.buffers[index];
        unsafe { std::slice::from_raw_parts(buf.ptr, buf.size) }
    }

    pub(crate) fn buffer_mut(&mut self, index: usize) -> &mut [u8] {
        let buf = &self.buffers[index];
        unsafe { std::slice::from_raw_parts_mut(buf.ptr, buf.size) }
    }

    pub(crate) fn present(&self, index: usize) -> io::Result<()> {
        let conn = self.connector_id;
        let mut crtc = DrmModeCrtc {
            set_connectors_ptr: &conn as *const u32 as u64,
            count_connectors: 1,
            crtc_id: self.crtc_id,
            fb_id: self.buffers[index].fb_id,
            x: 0,
            y: 0,
            gamma_size: 0,
            mode_valid: 1,
            mode: self.mode,
        };
        drm_ioctl(self.file.as_raw_fd(), DRM_IOCTL_MODE_SETCRTC, &mut crtc)
    }
}

impl Drop for DrmOutput {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        for buf in &mut self.buffers {
            buf.destroy(fd);
        }
    }
}

fn resolve_crtc(
    fd: libc::c_int,
    current_encoder: u32,
    conn_encoders: &[u32],
    crtcs: &[u32],
) -> Option<u32> {
    if current_encoder != 0 {
        let mut enc = DrmModeGetEncoder {
            encoder_id: current_encoder,
            ..Default::default()
        };
        if drm_ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &mut enc).is_ok() {
            if enc.crtc_id != 0 {
                return Some(enc.crtc_id);
            }
            if let Some(&id) = crtcs
                .iter()
                .enumerate()
                .find(|(i, _)| (enc.possible_crtcs & (1 << i)) != 0)
                .map(|(_, id)| id)
            {
                return Some(id);
            }
        }
    }
    for &enc_id in conn_encoders {
        let mut enc = DrmModeGetEncoder {
            encoder_id: enc_id,
            ..Default::default()
        };
        if drm_ioctl(fd, DRM_IOCTL_MODE_GETENCODER, &mut enc).is_ok() {
            if let Some(&id) = crtcs
                .iter()
                .enumerate()
                .find(|(i, _)| (enc.possible_crtcs & (1 << i)) != 0)
                .map(|(_, id)| id)
            {
                return Some(id);
            }
        }
    }
    crtcs.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn drm_structs_match_linux_uapi_sizes() {
        assert_eq!(size_of::<DrmModeCardRes>(), 64);
        assert_eq!(size_of::<DrmModeGetConnector>(), 80);
        assert_eq!(size_of::<DrmModeGetEncoder>(), 20);
        assert_eq!(size_of::<DrmModeModeInfo>(), 68);
        assert_eq!(size_of::<DrmModeCrtc>(), 104);
        assert_eq!(size_of::<DrmModeFbCmd>(), 28);
        assert_eq!(size_of::<DrmModeCreateDumb>(), 32);
        assert_eq!(size_of::<DrmModeMapDumb>(), 16);
        assert_eq!(size_of::<DrmModeDestroyDumb>(), 4);
    }
}
