//! Media Foundation custom camera source for the OpenLogi virtual camera.
//!
//! The DLL serves the NV12 frames that `openlogi-agent` writes to the named pipe
//! `\\.\pipe\openlogi-camera-feed`. Everything read from the pipe is untrusted.

#![cfg(target_os = "windows")]
#![expect(
    unsafe_code,
    reason = "the two COM exports are unsafe extern functions by the COM DLL contract"
)]

#[macro_use]
mod attributes;
mod activator;
mod copy;
mod factory;
mod media_type;
mod reader;
mod source;
mod stream;

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};

use openlogi_camera_feed::SOURCE_CLSID_VALUE;
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, E_POINTER, E_UNEXPECTED, S_FALSE, S_OK,
};
use windows::Win32::System::Com::IClassFactory;
use windows::core::{GUID, HRESULT, Interface};

/// Number of COM objects that are alive. While it is non-zero the DLL must stay loaded.
static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);

/// RAII token held by every COM object so that [`DllCanUnloadNow`] can see it.
#[derive(Debug)]
pub(crate) struct LiveObject;

impl LiveObject {
    /// Registers one more live object.
    pub(crate) fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for LiveObject {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Returns the class factory for [`SOURCE_CLSID_VALUE`] and `riid` in `out`.
///
/// # Safety
///
/// `clsid` and `out` must be null or valid pointers as the COM runtime passes them.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller passes pointers that are valid or null, as the COM contract requires.
        unsafe { class_object(clsid, riid, out) }
    }))
    .unwrap_or(E_UNEXPECTED)
}

/// Reports whether the DLL may be unloaded: `S_FALSE` while any object lives.
///
/// # Safety
///
/// Takes no pointers; it is unsafe only because it is an FFI export.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    catch_unwind(|| {
        if LIVE_OBJECTS.load(Ordering::SeqCst) == 0 {
            S_OK
        } else {
            S_FALSE
        }
    })
    .unwrap_or(E_UNEXPECTED)
}

/// Body of [`DllGetClassObject`]; every failure becomes an `HRESULT`.
///
/// # Safety
///
/// `clsid` and `out` must be null or valid pointers.
unsafe fn class_object(clsid: *const GUID, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() || clsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    // SAFETY: `out` was checked non-null and the COM caller owns it.
    unsafe { *out = null_mut() };
    // SAFETY: `clsid` was checked non-null.
    if unsafe { *clsid } != GUID::from_u128(SOURCE_CLSID_VALUE) {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = factory::Factory::create();
    // SAFETY: `riid` and `out` were checked non-null above.
    unsafe { factory.query(riid, out) }
}
