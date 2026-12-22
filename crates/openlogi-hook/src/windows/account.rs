//! The Windows account of this process, as a security identifier (SID), and the
//! checks that a SID passed between processes names a real user, and the one the
//! administrator means.
#![expect(
    unsafe_code,
    reason = "the token and SID calls have no safe wrapper in windows-sys"
)]

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, PSID, SID_NAME_USE, SidTypeUser, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
};

/// A SID allocated by Windows, freed on drop.
struct LocalSid(PSID);

impl LocalSid {
    /// Parses `S-R-I-S…` text or an SDDL alias such as `BA`.
    fn parse(text: &str) -> Option<Self> {
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let mut sid: PSID = null_mut();
        // SAFETY: `wide` is NUL-terminated and `sid` is a valid out-pointer.
        let parsed = unsafe { ConvertStringSidToSidW(wide.as_ptr(), &raw mut sid) };
        (parsed != 0 && !sid.is_null()).then_some(Self(sid))
    }
}

impl Drop for LocalSid {
    fn drop(&mut self) {
        // SAFETY: the pointer came from ConvertStringSidToSidW, which documents
        // LocalFree as its release, and is freed exactly once.
        unsafe { LocalFree(self.0) };
    }
}

/// The `S-R-I-S…` text of `sid`.
///
/// # Safety
///
/// `sid` must point to a valid SID for the whole call.
unsafe fn sid_text(sid: PSID) -> Option<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: the caller guarantees `sid`; `text` is a valid out-pointer.
    if unsafe { ConvertSidToStringSidW(sid, &raw mut text) } == 0 || text.is_null() {
        return None;
    }
    let mut len = 0;
    // SAFETY: Windows returned a NUL-terminated string, so every unit up to and
    // including the NUL is readable.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the NUL were just read.
    let owned = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    // SAFETY: the string is released once, with the function Windows documents.
    unsafe { LocalFree(text.cast::<c_void>()) };
    Some(owned)
}

/// The SID of the user this process runs as.
pub(crate) fn current_account_sid() -> Option<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: the pseudo-handle from GetCurrentProcess needs no closing, and
    // `token` is a valid out-pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
        return None;
    }
    let sid = token_user_sid(token);
    // SAFETY: `token` came from OpenProcessToken and is closed exactly once.
    unsafe { CloseHandle(token) };
    sid
}

fn token_user_sid(token: HANDLE) -> Option<String> {
    let mut needed = 0_u32;
    // SAFETY: a null buffer of length 0 only asks for the needed size.
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &raw mut needed) };
    if (needed as usize) < size_of::<TOKEN_USER>() {
        return None;
    }
    // Eight-byte units keep the buffer aligned for TOKEN_USER.
    let mut buffer = vec![0_u64; (needed as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `buffer` holds at least `needed` writable bytes.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast::<c_void>(),
            needed,
            &raw mut needed,
        )
    };
    if read == 0 {
        return None;
    }
    // SAFETY: Windows filled the aligned buffer with a TOKEN_USER whose SID
    // points into the same buffer, which outlives both reads.
    unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        sid_text(user.User.Sid)
    }
}

/// `text` (a SID or an SDDL alias) as a plain `S-R-I-S…` SID, or `None` when it
/// names no SID.
pub(crate) fn canonical_sid(text: &str) -> Option<String> {
    let sid = LocalSid::parse(text)?;
    // SAFETY: `sid` stays alive until the end of this function.
    unsafe { sid_text(sid.0) }
}

/// One user account of this PC or its domain.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UserAccount {
    /// The canonical SID.
    pub(crate) sid: String,
    /// `DOMAIN\name`, as Windows shows it.
    pub(crate) name: String,
}

/// The account in `text` when it names one user account of this PC or its
/// domain; `None` for groups, well-known identities and unknown accounts.
pub(crate) fn user_account(text: &str) -> Option<UserAccount> {
    let sid = LocalSid::parse(text)?;
    let mut name = [0_u16; 257];
    let mut domain = [0_u16; 257];
    let mut name_len = 257_u32;
    let mut domain_len = 257_u32;
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: `sid` is alive, both buffers have the lengths passed with them, and
    // a null system name means this computer.
    let found = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid.0,
            name.as_mut_ptr(),
            &raw mut name_len,
            domain.as_mut_ptr(),
            &raw mut domain_len,
            &raw mut kind,
        )
    };
    if found == 0 || kind != SidTypeUser {
        return None;
    }
    let text = |buffer: &[u16], len: u32| {
        String::from_utf16_lossy(&buffer[..buffer.len().min(len as usize)])
    };
    Some(UserAccount {
        // SAFETY: `sid` stays alive until the end of this function.
        sid: unsafe { sid_text(sid.0) }?,
        name: format!("{}\\{}", text(&domain, domain_len), text(&name, name_len)),
    })
}

/// Asks, on screen, whether `account` is the user who may switch the cameras. `false`
/// when the answer is not a yes, or when the question could not be shown.
pub(crate) fn confirm(account: &UserAccount) -> bool {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(Some(0)).collect() };
    let text = wide(&format!(
        "Let {} turn the cameras of this PC off and on without an administrator prompt?\n\n\
         Choose Yes only if this is the account that asked.",
        account.name
    ));
    let title = wide("OpenLogi");
    // SAFETY: both strings are NUL-terminated and alive for the call, and a null
    // owner window is allowed.
    let answer = unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
        )
    };
    answer == IDYES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_sids_share_one_canonical_form() {
        assert_eq!(canonical_sid("BA").as_deref(), Some("S-1-5-32-544"));
        assert_eq!(canonical_sid("S-1-5-18").as_deref(), Some("S-1-5-18"));
        assert_eq!(canonical_sid("SY"), canonical_sid("S-1-5-18"));
    }

    #[test]
    fn text_that_is_no_sid_is_refused() {
        for text in ["", "nobody", "S-1", "S-1-5-18)(A;;FA;;;WD", "S-1-5-18 "] {
            assert_eq!(canonical_sid(text), None, "{text}");
            assert_eq!(user_account(text), None, "{text}");
        }
    }

    #[test]
    fn this_process_runs_as_a_known_sid() {
        let sid = current_account_sid().expect("the test process has a user");
        assert_eq!(canonical_sid(&sid), Some(sid));
    }

    #[test]
    fn a_user_account_has_its_sid_and_its_name() {
        let sid = current_account_sid().expect("the test process has a user");
        // A service account that runs the tests is no user; there is nothing to check.
        if let Some(account) = user_account(&sid) {
            assert_eq!(account.sid, sid);
            let (_, name) = account.name.split_once('\\').expect("DOMAIN\\name");
            assert!(!name.is_empty() && !name.contains('\0'));
        }
    }

    #[test]
    fn groups_are_not_user_accounts() {
        // Interactive, Everyone, Authenticated Users, Administrators, Users.
        for group in ["IU", "WD", "AU", "BA", "BU", "S-1-5-4"] {
            assert_eq!(user_account(group), None, "{group}");
        }
    }
}
