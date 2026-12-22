//! Shared `IMFAttributes` store. Three objects expose `IMFAttributes`; each owns a
//! store from [`new_store`] and forwards every method to it with `forward_attributes!`.

use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Media::MediaFoundation::{IMFAttributes, MFCreateAttributes};
use windows::core::{Error, Result};

/// Creates an empty attribute store.
///
/// # Errors
///
/// Returns the Media Foundation error when the store cannot be created.
pub(crate) fn new_store() -> Result<IMFAttributes> {
    let mut store: Option<IMFAttributes> = None;
    // SAFETY: `store` is a live local that outlives the call and is the out pointer MF expects.
    unsafe { MFCreateAttributes(std::ptr::from_mut(&mut store), 0)? };
    store.ok_or_else(|| Error::from(E_POINTER))
}

/// Maps a possibly null out pointer to the `Option` form the `windows` wrappers take.
pub(crate) fn opt_mut<T>(pointer: *mut T) -> Option<*mut T> {
    (!pointer.is_null()).then_some(pointer)
}

/// Builds a mutable slice over a caller buffer, or an empty slice for a null pointer.
///
/// # Safety
///
/// When `pointer` is non-null it must be valid for `len` writes for the returned lifetime.
pub(crate) unsafe fn raw_slice_mut<'a, T>(pointer: *mut T, len: u32) -> &'a mut [T] {
    if pointer.is_null() {
        &mut []
    } else {
        // SAFETY: the caller guarantees `pointer` is valid for `len` elements.
        unsafe { std::slice::from_raw_parts_mut(pointer, len as usize) }
    }
}

/// Builds a shared slice over a caller buffer, or an empty slice for a null pointer.
///
/// # Safety
///
/// When `pointer` is non-null it must be valid for `len` reads for the returned lifetime.
pub(crate) unsafe fn raw_slice<'a, T>(pointer: *const T, len: u32) -> &'a [T] {
    if pointer.is_null() {
        &[]
    } else {
        // SAFETY: the caller guarantees `pointer` is valid for `len` elements.
        unsafe { std::slice::from_raw_parts(pointer, len as usize) }
    }
}

/// Generates the 30 `IMFAttributes_Impl` methods over `self.store`. Expand it inside an
/// `impl IMFAttributes_Impl for X_Impl` block for an object with a `store: IMFAttributes` field.
macro_rules! forward_attributes {
    () => {
        fn GetItem(&self, guidkey: *const GUID, pvalue: *mut PROPVARIANT) -> Result<()> {
            // SAFETY: pointers are passed through unchanged from the COM caller.
            unsafe {
                self.store
                    .GetItem(guidkey, crate::attributes::opt_mut(pvalue))
            }
        }
        fn GetItemType(&self, guidkey: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.GetItemType(guidkey) }
        }
        fn CompareItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> Result<BOOL> {
            // SAFETY: pointers are passed through unchanged from the COM caller.
            unsafe { self.store.CompareItem(guidkey, value) }
        }
        fn Compare(
            &self,
            ptheirs: Ref<'_, IMFAttributes>,
            matchtype: MF_ATTRIBUTES_MATCH_TYPE,
        ) -> Result<BOOL> {
            // SAFETY: the reference is forwarded as-is to the store.
            unsafe { self.store.Compare(ptheirs.ok()?, matchtype) }
        }
        fn GetUINT32(&self, guidkey: *const GUID) -> Result<u32> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.GetUINT32(guidkey) }
        }
        fn GetUINT64(&self, guidkey: *const GUID) -> Result<u64> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.GetUINT64(guidkey) }
        }
        fn GetDouble(&self, guidkey: *const GUID) -> Result<f64> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.GetDouble(guidkey) }
        }
        fn GetGUID(&self, guidkey: *const GUID) -> Result<GUID> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.GetGUID(guidkey) }
        }
        fn GetStringLength(&self, guidkey: *const GUID) -> Result<u32> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.GetStringLength(guidkey) }
        }
        fn GetString(
            &self,
            guidkey: *const GUID,
            pwszvalue: PWSTR,
            cchbufsize: u32,
            pcchlength: *mut u32,
        ) -> Result<()> {
            // SAFETY: the COM caller guarantees `pwszvalue` holds `cchbufsize` UTF-16 units.
            let buffer = unsafe { crate::attributes::raw_slice_mut(pwszvalue.0, cchbufsize) };
            // SAFETY: `buffer` and `pcchlength` come from the COM caller.
            unsafe {
                self.store
                    .GetString(guidkey, buffer, crate::attributes::opt_mut(pcchlength))
            }
        }
        fn GetAllocatedString(
            &self,
            guidkey: *const GUID,
            ppwszvalue: *mut PWSTR,
            pcchlength: *mut u32,
        ) -> Result<()> {
            // SAFETY: pointers are passed through unchanged from the COM caller.
            unsafe {
                self.store
                    .GetAllocatedString(guidkey, ppwszvalue, pcchlength)
            }
        }
        fn GetBlobSize(&self, guidkey: *const GUID) -> Result<u32> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.GetBlobSize(guidkey) }
        }
        fn GetBlob(
            &self,
            guidkey: *const GUID,
            pbuf: *mut u8,
            cbbufsize: u32,
            pcbblobsize: *mut u32,
        ) -> Result<()> {
            // SAFETY: the COM caller guarantees `pbuf` holds `cbbufsize` bytes.
            let buffer = unsafe { crate::attributes::raw_slice_mut(pbuf, cbbufsize) };
            // SAFETY: `buffer` and `pcbblobsize` come from the COM caller.
            unsafe {
                self.store
                    .GetBlob(guidkey, buffer, crate::attributes::opt_mut(pcbblobsize))
            }
        }
        fn GetAllocatedBlob(
            &self,
            guidkey: *const GUID,
            ppbuf: *mut *mut u8,
            pcbsize: *mut u32,
        ) -> Result<()> {
            // SAFETY: pointers are passed through unchanged from the COM caller.
            unsafe { self.store.GetAllocatedBlob(guidkey, ppbuf, pcbsize) }
        }
        fn GetUnknown(
            &self,
            guidkey: *const GUID,
            riid: *const GUID,
            ppv: *mut *mut core::ffi::c_void,
        ) -> Result<()> {
            // SAFETY: `guidkey` is passed through unchanged from the COM caller.
            let unknown: IUnknown = unsafe { self.store.GetUnknown(guidkey)? };
            // SAFETY: `riid` and `ppv` are passed through unchanged from the COM caller.
            unsafe { unknown.query(riid, ppv) }.ok()
        }
        fn SetItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> Result<()> {
            // SAFETY: pointers are passed through unchanged from the COM caller.
            unsafe { self.store.SetItem(guidkey, value) }
        }
        fn DeleteItem(&self, guidkey: *const GUID) -> Result<()> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.DeleteItem(guidkey) }
        }
        fn DeleteAllItems(&self) -> Result<()> {
            // SAFETY: the store is owned by this object.
            unsafe { self.store.DeleteAllItems() }
        }
        fn SetUINT32(&self, guidkey: *const GUID, unvalue: u32) -> Result<()> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.SetUINT32(guidkey, unvalue) }
        }
        fn SetUINT64(&self, guidkey: *const GUID, unvalue: u64) -> Result<()> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.SetUINT64(guidkey, unvalue) }
        }
        fn SetDouble(&self, guidkey: *const GUID, fvalue: f64) -> Result<()> {
            // SAFETY: pointer is passed through unchanged from the COM caller.
            unsafe { self.store.SetDouble(guidkey, fvalue) }
        }
        fn SetGUID(&self, guidkey: *const GUID, guidvalue: *const GUID) -> Result<()> {
            // SAFETY: pointers are passed through unchanged from the COM caller.
            unsafe { self.store.SetGUID(guidkey, guidvalue) }
        }
        fn SetString(&self, guidkey: *const GUID, wszvalue: &PCWSTR) -> Result<()> {
            // SAFETY: the string pointer is passed through unchanged from the COM caller.
            unsafe { self.store.SetString(guidkey, *wszvalue) }
        }
        fn SetBlob(&self, guidkey: *const GUID, pbuf: *const u8, cbbufsize: u32) -> Result<()> {
            // SAFETY: the COM caller guarantees `pbuf` holds `cbbufsize` bytes.
            let buffer = unsafe { crate::attributes::raw_slice(pbuf, cbbufsize) };
            // SAFETY: `guidkey` is passed through unchanged from the COM caller.
            unsafe { self.store.SetBlob(guidkey, buffer) }
        }
        fn SetUnknown(&self, guidkey: *const GUID, punknown: Ref<'_, IUnknown>) -> Result<()> {
            // SAFETY: the reference is forwarded as-is to the store.
            unsafe { self.store.SetUnknown(guidkey, punknown.as_ref()) }
        }
        fn LockStore(&self) -> Result<()> {
            // SAFETY: the store is owned by this object.
            unsafe { self.store.LockStore() }
        }
        fn UnlockStore(&self) -> Result<()> {
            // SAFETY: the store is owned by this object.
            unsafe { self.store.UnlockStore() }
        }
        fn GetCount(&self) -> Result<u32> {
            // SAFETY: the store is owned by this object.
            unsafe { self.store.GetCount() }
        }
        fn GetItemByIndex(
            &self,
            unindex: u32,
            pguidkey: *mut GUID,
            pvalue: *mut PROPVARIANT,
        ) -> Result<()> {
            // SAFETY: pointers are passed through unchanged from the COM caller.
            unsafe {
                self.store
                    .GetItemByIndex(unindex, pguidkey, crate::attributes::opt_mut(pvalue))
            }
        }
        fn CopyAllItems(&self, pdest: Ref<'_, IMFAttributes>) -> Result<()> {
            // SAFETY: the reference is forwarded as-is to the store.
            unsafe { self.store.CopyAllItems(pdest.ok()?) }
        }
    };
}
