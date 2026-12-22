//! Windows side of the logon-session mark: a volatile key under
//! `HKCU\Software\OpenLogi`, created on first run after a logon.
#![expect(
    unsafe_code,
    reason = "the session mark is a registry key created and closed with Win32 calls"
)]

use std::ptr;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_CREATED_NEW_KEY, REG_OPTION_NON_VOLATILE,
    REG_OPTION_VOLATILE, RegCloseKey, RegCreateKeyExW,
};

use crate::session::SessionStart;

/// Creates (or opens) `subkey` under `parent`. Returns the key and whether it was new.
pub(crate) fn create_key(parent: HKEY, subkey: &str, volatile: bool) -> Option<(HKEY, bool)> {
    let subkey: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let options = if volatile {
        REG_OPTION_VOLATILE
    } else {
        REG_OPTION_NON_VOLATILE
    };
    let mut key: HKEY = ptr::null_mut();
    let mut disposition = 0;
    // SAFETY: `subkey` is NUL-terminated and lives across the call; `key` and
    // `disposition` are valid out-pointers; the null class and security
    // attributes are both documented as optional.
    let status = unsafe {
        RegCreateKeyExW(
            parent,
            subkey.as_ptr(),
            0,
            ptr::null(),
            options,
            KEY_WRITE,
            ptr::null(),
            &raw mut key,
            &raw mut disposition,
        )
    };
    (status == ERROR_SUCCESS).then_some((key, disposition == REG_CREATED_NEW_KEY))
}

/// Closes a key handle returned by [`create_key`].
pub(crate) fn close_key(key: HKEY) {
    // SAFETY: `key` came from a successful `RegCreateKeyExW` and is closed once.
    unsafe {
        RegCloseKey(key);
    }
}

/// Marks the logon session. `None` when the registry refuses either key.
pub(crate) fn mark_logon_session() -> Option<SessionStart> {
    let (app_key, _) = create_key(HKEY_CURRENT_USER, r"Software\OpenLogi", false)?;
    let session = create_key(app_key, "Session", true);
    close_key(app_key);
    let (session_key, created) = session?;
    close_key(session_key);
    Some(if created {
        SessionStart::New
    } else {
        SessionStart::Continued
    })
}
