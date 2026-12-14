// SPDX-License-Identifier: GPL-3.0-only
// Jay 1.15.0 virtual-output experiment for the Odin 3 render node only.
// No scanout, implicit modifier, driver fallback or multi-plane allocation.
use super::{AllocatorError, DmaBuf, DmaBufIds, DmaBufPlane, Format, Modifier, PlaneVec};
use std::cell::OnceCell;
use std::ffi::{c_int, c_void};
use std::fs::{self, File, OpenOptions};
use std::mem::DropGuard;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::rc::Rc;

type Ptr = *mut c_void;
type Failure = AllocatorError;
const NODE: &str = "/dev/dri/renderD128";
const RENDERING: u32 = 1 << 2;
const LINEAR: Modifier = crate::video::LINEAR_MODIFIER;

#[link(name = "gbm")]
unsafe extern "C" {
    fn gbm_create_device(fd: c_int) -> Ptr;
    fn gbm_device_destroy(device: Ptr);
    fn gbm_bo_create_with_modifiers2(
        device: Ptr,
        width: u32,
        height: u32,
        format: u32,
        modifiers: *const u64,
        count: u32,
        flags: u32,
    ) -> Ptr;
    fn gbm_bo_destroy(bo: Ptr);
    fn gbm_bo_get_fd(bo: Ptr) -> c_int;
    fn gbm_bo_get_plane_count(bo: Ptr) -> c_int;
    fn gbm_bo_get_stride(bo: Ptr) -> u32;
    fn gbm_bo_get_offset(bo: Ptr, plane: c_int) -> u32;
    fn gbm_bo_get_modifier(bo: Ptr) -> u64;
}

pub(super) fn requested(fd: i32) -> Result<bool, Failure> {
    if std::env::var_os("JAY_ODIN_VIRTUAL_GBM").as_deref() != Some("1".as_ref()) {
        return Ok(false);
    }
    let fail = || Failure::LabGbm("requires only the isolated render node");
    let node = fs::symlink_metadata(NODE).map_err(|_| fail())?;
    let caller = fs::metadata(format!("/proc/self/fd/{fd}")).map_err(|_| fail())?;
    if std::env::var_os("AURORA_ISOLATED_PROBE").as_deref() != Some("1".as_ref())
        || !node.file_type().is_char_device()
        || !caller.file_type().is_char_device()
        || node.rdev() != caller.rdev()
        || Path::new("/dev/input").exists()
        || fs::read_dir("/dev/dri").map_err(|_| fail())?.count() != 1
    {
        return Err(fail());
    }
    Ok(true)
}

struct Device {
    raw: Ptr,
    _node: File,
}
impl Device {
    fn open() -> Result<Self, Failure> {
        let node = OpenOptions::new()
            .read(true)
            .write(true)
            .open(NODE)
            .map_err(|_| Failure::LabGbm("open render node"))?;
        // SAFETY: The file is owned by Device until after gbm_device_destroy.
        let raw = unsafe { gbm_create_device(node.as_raw_fd()) };
        if raw.is_null() {
            return Err(Failure::LabGbm("create device"));
        }
        log::info!("Odin virtual GBM enabled on renderD128");
        Ok(Self { raw, _node: node })
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: This thread owns the non-null device and all BOs have been exported.
        unsafe { gbm_device_destroy(self.raw) }
    }
}

thread_local! {
    static DEVICE: OnceCell<Device> = const { OnceCell::new() };
}

pub(super) fn allocate(
    ids: &DmaBufIds,
    width: i32,
    height: i32,
    format: &'static Format,
    modifiers: &[Modifier],
) -> Result<Rc<DmaBuf>, Failure> {
    if !(1..=4096).contains(&width)
        || !(1..=4096).contains(&height)
        || !modifiers.contains(&LINEAR)
        || !matches!(
            &format.drm.to_le_bytes(),
            b"XR24" | b"AR24" | b"XB24" | b"AB24" | b"XR30" | b"AR30" | b"XB30" | b"AB30"
        )
    {
        log::error!(
            "Odin virtual GBM rejected {}x{} {} {:?}",
            width,
            height,
            format.name,
            modifiers
        );
        return Err(Failure::LabGbm("unsupported virtual format"));
    }
    DEVICE.with(|slot| {
        if slot.get().is_none() {
            slot.set(Device::open()?)
                .map_err(|_| Failure::LabGbm("reentrant open"))?;
        }
        let device = slot.get().ok_or(Failure::LabGbm("missing device"))?;
        // SAFETY: device stays alive for this closure. The one-element modifier
        // list is borrowed only during the synchronous allocation call.
        let raw = unsafe {
            gbm_bo_create_with_modifiers2(
                device.raw,
                width as u32,
                height as u32,
                format.drm,
                &LINEAR,
                1,
                RENDERING,
            )
        };
        if raw.is_null() {
            return Err(Failure::LabGbm("allocate BO"));
        }
        // SAFETY: raw is now owned by the guard. No pointer escapes the closure.
        let _bo = DropGuard::new(raw, |bo| unsafe { gbm_bo_destroy(bo) });
        let (stride, offset) = unsafe {
            if gbm_bo_get_plane_count(raw) != 1 || gbm_bo_get_modifier(raw) != LINEAR {
                return Err(Failure::LabGbm("nonlinear or multi-plane BO"));
            }
            (gbm_bo_get_stride(raw), gbm_bo_get_offset(raw, 0))
        };
        if stride < (width as u32) * 4 || stride > (1 << 20) || offset != 0 {
            return Err(Failure::LabGbm("invalid plane layout"));
        }
        // SAFETY: gbm_bo_get_fd exports a new dma-buf fd. Jay owns it even
        // after the transient gbm_bo is released at the end of this scope.
        let fd = unsafe { gbm_bo_get_fd(raw) };
        if fd < 0 {
            return Err(Failure::LabGbm("export BO"));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut planes = PlaneVec::new();
        planes.push(DmaBufPlane {
            offset,
            stride,
            fd: Rc::new(uapi::OwnedFd::from(fd)),
        });
        Ok(DmaBuf::new_with_interop(
            ids, width, height, format, LINEAR, planes, None,
        ))
    })
}
