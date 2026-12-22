//! Windows side of the microphones: Core Audio capture endpoints, read and muted
//! through `IMMDeviceEnumerator` and `IAudioEndpointVolume`.
//!
//! Every call runs on its own short-lived thread that enters and leaves its own
//! COM apartment, so the public functions are safe from any thread and no COM
//! object outlives the call that made it.
#![expect(unsafe_code, reason = "Core Audio is a COM API")]

use std::ffi::c_void;
use std::ptr;
use std::thread;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_UNPLUGGED, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, eCapture, eCommunications, eConsole,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{Error as WindowsError, PWSTR};

use crate::microphone::{Microphone, MicrophoneConnection, MicrophoneError, MuteState};

/// The endpoint states worth listing: plugged in, or present but unplugged.
const LISTED_STATES: DEVICE_STATE = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_UNPLUGGED.0);

/// One listed capture endpoint, with the COM handle needed to change it.
struct Capture {
    device: IMMDevice,
    microphone: Microphone,
}

fn os_error(error: &WindowsError) -> MicrophoneError {
    MicrophoneError::Os(error.to_string())
}

/// Runs `work` on a fresh thread that owns its COM apartment. A panic or a
/// thread that cannot start becomes an error, never a panic in the caller.
fn on_audio_thread<T, F>(work: F) -> Result<T, MicrophoneError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, MicrophoneError> + Send + 'static,
{
    let handle = thread::Builder::new()
        .name("openlogi-microphones".into())
        .spawn(move || {
            // SAFETY: the apartment is entered on this new thread and left below,
            // exactly once, only when entering succeeded.
            let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let result = work();
            if entered {
                // SAFETY: pairs with the successful `CoInitializeEx` above; every COM
                // object `work` created has been dropped by now.
                unsafe { CoUninitialize() };
            }
            result
        })
        .map_err(|error| MicrophoneError::Os(error.to_string()))?;
    handle
        .join()
        .unwrap_or_else(|_| Err(MicrophoneError::Os("the audio thread panicked".into())))
}

/// Copies a string Windows allocated with `CoTaskMemAlloc` and frees it.
fn take_wide(raw: PWSTR) -> Result<String, MicrophoneError> {
    // SAFETY: `raw` is a NUL-terminated string produced by Windows and not yet freed.
    let text = unsafe { raw.to_string() };
    // SAFETY: `raw` was allocated by Windows with the COM task allocator and is freed once.
    unsafe { CoTaskMemFree(Some(raw.as_ptr().cast::<c_void>().cast_const())) };
    text.map_err(|error| MicrophoneError::Os(error.to_string()))
}

fn create_enumerator() -> Result<IMMDeviceEnumerator, MicrophoneError> {
    // SAFETY: the class id is a valid CLSID and no outer aggregate is used.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|error| os_error(&error))
}

fn device_id(device: &IMMDevice) -> Result<String, MicrophoneError> {
    // SAFETY: plain query on a live device; the result is freed by `take_wide`.
    let raw = unsafe { device.GetId() }.map_err(|error| os_error(&error))?;
    take_wide(raw)
}

fn friendly_name(device: &IMMDevice) -> Result<String, MicrophoneError> {
    // SAFETY: opened read-only; released when `store` drops at the end of this function.
    let store: IPropertyStore =
        unsafe { device.OpenPropertyStore(STGM_READ) }.map_err(|error| os_error(&error))?;
    // SAFETY: the key is a static constant; the returned PROPVARIANT clears itself on drop.
    let value =
        unsafe { store.GetValue(&PKEY_Device_FriendlyName) }.map_err(|error| os_error(&error))?;
    // SAFETY: `value` is a valid PROPVARIANT for the duration of the call.
    let raw =
        unsafe { PropVariantToStringAlloc(&raw const value) }.map_err(|error| os_error(&error))?;
    take_wide(raw)
}

fn volume(device: &IMMDevice) -> Result<IAudioEndpointVolume, MicrophoneError> {
    // SAFETY: no activation parameters are passed; the interface is released on drop.
    unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(|error| os_error(&error))
}

/// The listed capture endpoints. An endpoint that fails to read is logged and left out.
fn capture_devices(enumerator: &IMMDeviceEnumerator) -> Result<Vec<Capture>, MicrophoneError> {
    // SAFETY: plain query on a live enumerator.
    let collection = unsafe { enumerator.EnumAudioEndpoints(eCapture, LISTED_STATES) }
        .map_err(|error| os_error(&error))?;
    // SAFETY: plain query on a live collection.
    let count = unsafe { collection.GetCount() }.map_err(|error| os_error(&error))?;
    let mut captures = Vec::new();
    for index in 0..count {
        // SAFETY: `index` is below the count the collection just reported.
        let Ok(device) = (unsafe { collection.Item(index) }) else {
            continue;
        };
        match read_capture(device) {
            Ok(capture) => captures.push(capture),
            Err(error) => tracing::warn!(%error, "skipping a microphone that could not be read"),
        }
    }
    Ok(captures)
}

fn read_capture(device: IMMDevice) -> Result<Capture, MicrophoneError> {
    let id = device_id(&device)?;
    // SAFETY: plain query on a live device.
    let state = unsafe { device.GetState() }.map_err(|error| os_error(&error))?;
    let connection = if state == DEVICE_STATE_ACTIVE {
        // SAFETY: plain query on the endpoint volume interface.
        let muted = unsafe { volume(&device)?.GetMute() }.map_err(|error| os_error(&error))?;
        MicrophoneConnection::Connected {
            mute: if muted.as_bool() {
                MuteState::Muted
            } else {
                MuteState::Live
            },
        }
    } else {
        MicrophoneConnection::Disconnected
    };
    let name = friendly_name(&device).unwrap_or_else(|_| id.clone());
    Ok(Capture {
        device,
        microphone: Microphone {
            id,
            name,
            connection,
            system_default: false,
        },
    })
}

/// The ids of the default capture devices for the console and communications roles.
/// Either may be missing when there is no microphone; that is not an error.
fn default_ids(enumerator: &IMMDeviceEnumerator) -> Vec<String> {
    [eConsole, eCommunications]
        .into_iter()
        .filter_map(|role| {
            // SAFETY: plain query on a live enumerator.
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, role) }.ok()?;
            device_id(&device).ok()
        })
        .collect()
}

fn list_on_thread() -> Result<Vec<Microphone>, MicrophoneError> {
    let enumerator = create_enumerator()?;
    let defaults = default_ids(&enumerator);
    let mut microphones: Vec<Microphone> = capture_devices(&enumerator)?
        .into_iter()
        .map(|capture| {
            let mut microphone = capture.microphone;
            microphone.system_default = defaults.contains(&microphone.id);
            microphone
        })
        .collect();
    microphones.sort_by_key(|microphone| {
        matches!(microphone.connection, MicrophoneConnection::Disconnected)
    });
    Ok(microphones)
}

fn set_mute_on_thread(id: &str, state: MuteState) -> Result<(), MicrophoneError> {
    let enumerator = create_enumerator()?;
    let capture = capture_devices(&enumerator)?
        .into_iter()
        .find(|capture| {
            capture.microphone.id == id
                && matches!(
                    capture.microphone.connection,
                    MicrophoneConnection::Connected { .. }
                )
        })
        .ok_or_else(|| MicrophoneError::UnknownMicrophone(id.to_owned()))?;
    let endpoint = volume(&capture.device)?;
    // SAFETY: a null event context is documented as allowed.
    unsafe { endpoint.SetMute(state == MuteState::Muted, ptr::null()) }
        .map_err(|error| os_error(&error))
}

/// Every capture endpoint, connected ones first. Empty on failure.
pub(crate) fn microphones() -> Vec<Microphone> {
    on_audio_thread(list_on_thread).unwrap_or_else(|error| {
        tracing::warn!(%error, "listing microphones failed");
        Vec::new()
    })
}

/// Set one connected endpoint's system mute.
pub(crate) fn set_microphone_mute(id: &str, state: MuteState) -> Result<(), MicrophoneError> {
    let id = id.to_owned();
    on_audio_thread(move || set_mute_on_thread(&id, state))
}
