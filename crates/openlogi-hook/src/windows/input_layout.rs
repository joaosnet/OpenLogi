//! Win32 side of Windows input-layout switching: enumeration, names, and the
//! switch worker. The decisions live in `input_layout_model`.
#![expect(
    unsafe_code,
    reason = "reading the installed layouts and posting the layout-change request are Win32 calls"
)]

use std::mem::size_of;
use std::ptr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use openlogi_core::config::InputLayoutId;
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HWND, LPARAM};
use windows_sys::Win32::Globalization::{
    GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SLOCALIZEDDISPLAYNAME,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegLoadMUIStringW, RegOpenKeyExW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, GetKeyboardLayoutList, HKL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SPI_GETDEFAULTINPUTLANG, SystemParametersInfoW,
    WM_INPUTLANGCHANGEREQUEST,
};

use super::input_layout_model::{
    KlidSource, POLL_INTERVAL, PollStep, SwitchProgress, SwitchStart, compose_label, find_klid,
    klid_source, parse_layout_id, start_decision,
};
use crate::InputLayout;

/// Registry key whose subkeys name each installed layout by its KLID.
const LAYOUT_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts";

/// Work item for the switch thread.
pub(crate) struct SwitchRequest {
    pub(crate) target: InputLayoutId,
    pub(crate) delay: Duration,
    pub(crate) on_switched: Box<dyn FnOnce() + Send>,
}

/// Starts the switch thread. `None` when the OS refuses to create it.
pub(crate) fn spawn_worker() -> Option<Sender<SwitchRequest>> {
    let (sender, receiver) = mpsc::channel();
    match thread::Builder::new()
        .name("openlogi-input-layout".to_owned())
        .spawn(move || run_worker(&receiver))
    {
        Ok(_handle) => Some(sender),
        Err(error) => {
            tracing::warn!(%error, "could not start the input layout worker");
            None
        }
    }
}

/// Every installed layout, in the order Windows reports them.
pub(crate) fn installed_input_layouts() -> Vec<InputLayout> {
    installed_handles()
        .into_iter()
        .map(|hkl| {
            let raw = handle_bits(hkl);
            InputLayout {
                id: InputLayoutId::from_raw(raw),
                label: label_for_raw(raw),
            }
        })
        .collect()
}

/// The user's Windows default layout, read at this moment.
pub(crate) fn default_input_layout() -> Option<InputLayoutId> {
    let mut hkl: HKL = ptr::null_mut();
    // SAFETY: SPI_GETDEFAULTINPUTLANG writes one HKL through the pointer, which
    // refers to a live local of that type.
    let ok = unsafe { SystemParametersInfoW(SPI_GETDEFAULTINPUTLANG, 0, (&raw mut hkl).cast(), 0) };
    (ok != 0 && !hkl.is_null()).then(|| InputLayoutId::from_raw(handle_bits(hkl)))
}

/// The layout of the window that has keyboard focus.
pub(crate) fn current_input_layout() -> Option<InputLayoutId> {
    focused_window()
        .and_then(layout_of_window)
        .map(InputLayoutId::from_raw)
}

/// The display label of a layout, installed or not.
pub(crate) fn input_layout_label(id: InputLayoutId) -> String {
    label_for_raw(id.raw())
}

fn label_for_raw(raw: u32) -> String {
    let id = InputLayoutId::from_raw(raw);
    let language = language_name(id.language_id());
    let layout = layout_name(raw);
    compose_label(language.as_deref(), layout.as_deref(), id)
}

/// The low 32 bits of an `HKL`, the value the layout id is built from.
fn handle_bits(hkl: HKL) -> u32 {
    u32::try_from((hkl as usize) & 0xFFFF_FFFF).unwrap_or_default()
}

fn installed_handles() -> Vec<HKL> {
    // SAFETY: a zero-length buffer with a null pointer asks only for the count.
    let count = unsafe { GetKeyboardLayoutList(0, ptr::null_mut()) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    if count == 0 {
        return Vec::new();
    }
    let mut buffer: Vec<HKL> = vec![ptr::null_mut(); count];
    let Ok(capacity) = i32::try_from(count) else {
        return Vec::new();
    };
    // SAFETY: `buffer` has room for `capacity` handles.
    let written = unsafe { GetKeyboardLayoutList(capacity, buffer.as_mut_ptr()) };
    let written = usize::try_from(written).unwrap_or_default().min(count);
    buffer.truncate(written);
    buffer
}

/// The handle Windows itself uses for `target`, needed as the message's lParam.
fn installed_hkl(target: InputLayoutId) -> Option<HKL> {
    installed_handles()
        .into_iter()
        .find(|hkl| handle_bits(*hkl) == target.raw())
}

fn focused_window() -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: u32::try_from(size_of::<GUITHREADINFO>()).unwrap_or_default(),
        ..GUITHREADINFO::default()
    };
    // SAFETY: `info` is a correctly sized, writable GUITHREADINFO.
    let ok = unsafe { GetGUIThreadInfo(0, &raw mut info) };
    let window = if ok != 0 {
        [info.hwndFocus, info.hwndActive]
            .into_iter()
            .find(|hwnd| !hwnd.is_null())
    } else {
        None
    };
    // SAFETY: GetForegroundWindow has no preconditions.
    window
        .or_else(|| Some(unsafe { GetForegroundWindow() }))
        .filter(|hwnd| !hwnd.is_null())
}

fn layout_of_window(hwnd: HWND) -> Option<u32> {
    // SAFETY: the window handle is only compared and passed to Win32; the
    // process id out-parameter is optional.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) };
    if thread == 0 {
        return None;
    }
    // SAFETY: GetKeyboardLayout takes a thread id and has no other preconditions.
    let hkl = unsafe { GetKeyboardLayout(thread) };
    (!hkl.is_null()).then(|| handle_bits(hkl))
}

/// The language's display name, e.g. "English (United States)".
fn language_name(language_id: u16) -> Option<String> {
    let mut locale = [0u16; 85];
    // SAFETY: `locale` holds `capacity(&locale)` wide characters.
    let written = unsafe {
        LCIDToLocaleName(
            u32::from(language_id),
            locale.as_mut_ptr(),
            capacity(&locale),
            0,
        )
    };
    if written <= 0 {
        return None;
    }
    let mut display = [0u16; 260];
    // SAFETY: `locale` is NUL terminated by LCIDToLocaleName, and `display`
    // holds `capacity(&display)` wide characters.
    let written = unsafe {
        GetLocaleInfoEx(
            locale.as_ptr(),
            LOCALE_SLOCALIZEDDISPLAYNAME,
            display.as_mut_ptr(),
            capacity(&display),
        )
    };
    (written > 0).then(|| wide_to_string(&display))
}

/// The layout's display name from the registry, e.g. "ABNT2".
fn layout_name(raw: u32) -> Option<String> {
    let klid = match klid_source(raw) {
        KlidSource::Direct(name) => name,
        KlidSource::ByLayoutId(layout_id) => find_klid(layout_id, &klid_subkeys())?,
    };
    let key = open_key(&format!("{LAYOUT_KEY}\\{klid}"))?;
    display_name(key.0).or_else(|| text_value(key.0, "Layout Text"))
}

/// Every KLID subkey with its `Layout Id`, read-only.
fn klid_subkeys() -> Vec<(String, Option<u16>)> {
    let Some(root) = open_key(LAYOUT_KEY) else {
        return Vec::new();
    };
    let mut subkeys = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = capacity_u32(&name);
        // SAFETY: `name` holds `len` wide characters; the optional out-parameters
        // are null.
        let status = unsafe {
            RegEnumKeyExW(
                root.0,
                index,
                name.as_mut_ptr(),
                &raw mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status == ERROR_NO_MORE_ITEMS || status != ERROR_SUCCESS {
            break;
        }
        let klid =
            wide_to_string(&name[..usize::try_from(len).unwrap_or_default().min(name.len())]);
        let layout_id = open_key(&format!("{LAYOUT_KEY}\\{klid}"))
            .and_then(|key| text_value(key.0, "Layout Id"))
            .and_then(|text| parse_layout_id(&text));
        subkeys.push((klid, layout_id));
    }
    subkeys
}

/// An open registry key, closed on drop.
struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful RegOpenKeyExW and is closed once.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn open_key(path: &str) -> Option<RegKey> {
    let path = to_wide(path);
    let mut key: HKEY = ptr::null_mut();
    // SAFETY: `path` is NUL terminated and `key` receives the handle on success.
    let status =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &raw mut key) };
    (status == ERROR_SUCCESS && !key.is_null()).then_some(RegKey(key))
}

/// The `Layout Display Name` value, resolved through the MUI table.
fn display_name(key: HKEY) -> Option<String> {
    let value = to_wide("Layout Display Name");
    let mut buffer = [0u16; 260];
    // SAFETY: `buffer` is `size_of_val(&buffer)` bytes; the optional data-size
    // out-parameter and the optional directory are null.
    let status = unsafe {
        RegLoadMUIStringW(
            key,
            value.as_ptr(),
            buffer.as_mut_ptr(),
            u32::try_from(size_of_val(&buffer)).unwrap_or_default(),
            ptr::null_mut(),
            0,
            ptr::null(),
        )
    };
    (status == ERROR_SUCCESS)
        .then(|| wide_to_string(&buffer))
        .filter(|text| !text.is_empty())
}

/// A plain string value of `key`.
fn text_value(key: HKEY, name: &str) -> Option<String> {
    let name = to_wide(name);
    let mut buffer = [0u16; 260];
    let mut bytes = u32::try_from(size_of_val(&buffer)).unwrap_or_default();
    // SAFETY: `buffer` is `bytes` bytes long and `bytes` is its size; the value
    // type out-parameter is optional.
    let status = unsafe {
        RegGetValueW(
            key,
            ptr::null(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    (status == ERROR_SUCCESS)
        .then(|| wide_to_string(&buffer))
        .filter(|text| !text.is_empty())
}

/// Posts the layout-change request to every visible top-level window.
extern "system" fn post_to_visible_window(hwnd: HWND, lparam: LPARAM) -> windows_sys::core::BOOL {
    // SAFETY: `hwnd` is a window handle supplied by EnumWindows; the message
    // carries the HKL as its lParam, which is a value and not a pointer.
    unsafe {
        if IsWindowVisible(hwnd) != 0 {
            PostMessageW(hwnd, WM_INPUTLANGCHANGEREQUEST, 0, lparam);
        }
    }
    1
}

fn post_to_all_visible_windows(hkl: HKL) {
    // SAFETY: the callback only reads its arguments and posts messages.
    unsafe {
        EnumWindows(Some(post_to_visible_window), hkl as LPARAM);
    }
}

fn post_to_window(hwnd: HWND, hkl: HKL) {
    // SAFETY: PostMessageW accepts any window handle and reports failure as zero.
    unsafe {
        PostMessageW(hwnd, WM_INPUTLANGCHANGEREQUEST, 0, hkl as LPARAM);
    }
}

fn run_worker(receiver: &Receiver<SwitchRequest>) {
    let mut pending: Option<SwitchRequest> = None;
    loop {
        let mut request = match pending.take() {
            Some(request) => request,
            None => match receiver.recv() {
                Ok(request) => request,
                Err(_) => return,
            },
        };
        // The wait for the request's delay: a newer request replaces it and
        // brings its own delay.
        loop {
            match receiver.recv_timeout(request.delay) {
                Ok(newer) => request = newer,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        pending = switch_to(request, receiver);
    }
}

/// Runs one switch. Returns a newer request that arrived meanwhile, if any.
fn switch_to(request: SwitchRequest, receiver: &Receiver<SwitchRequest>) -> Option<SwitchRequest> {
    let SwitchRequest {
        target,
        on_switched,
        ..
    } = request;
    let installed: Vec<InputLayoutId> = installed_handles()
        .into_iter()
        .map(|hkl| InputLayoutId::from_raw(handle_bits(hkl)))
        .collect();
    match start_decision(target, current_input_layout(), &installed) {
        SwitchStart::AlreadyCurrent => return None,
        SwitchStart::NotInstalled => {
            tracing::warn!(layout = %target, "input layout is not installed; not switching");
            return None;
        }
        SwitchStart::Switch => {}
    }
    let Some(hkl) = installed_hkl(target) else {
        tracing::warn!(layout = %target, "input layout handle not found; not switching");
        return None;
    };
    post_to_all_visible_windows(hkl);
    let mut progress = SwitchProgress::new(target);
    loop {
        match receiver.recv_timeout(POLL_INTERVAL) {
            Ok(newer) => return Some(newer),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return None,
        }
        let focus = focused_window();
        match progress.poll(current_input_layout(), focus.map(|hwnd| hwnd as usize)) {
            PollStep::Confirmed => {
                on_switched();
                return None;
            }
            PollStep::PostToFocus => {
                if let Some(hwnd) = focus {
                    post_to_window(hwnd, hkl);
                }
            }
            PollStep::Wait => {}
            PollStep::GiveUp => {
                tracing::debug!(layout = %target, "input layout switch was not confirmed in time");
                return None;
            }
        }
    }
}

fn capacity(buffer: &[u16]) -> i32 {
    i32::try_from(buffer.len()).unwrap_or_default()
}

fn capacity_u32(buffer: &[u16]) -> u32 {
    u32::try_from(buffer.len()).unwrap_or_default()
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The text before the first NUL.
fn wide_to_string(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}
