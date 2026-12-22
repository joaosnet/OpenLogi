//! Windows side of the camera source: reading whether it is installed, and
//! installing and removing it.
#![expect(
    unsafe_code,
    reason = "the build number, the DLL registration and the Program Files lookup are Win32 calls"
)]

use std::io;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegDeleteKeyW, RegDeleteTreeW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};

use super::session::{close_key, create_key};
use crate::camera_source::CameraSourceState;
use crate::system_camera::CameraError;

/// Where the build number lives.
const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// The first Windows build that accepts the camera source.
const FIRST_SUPPORTED_BUILD: u32 = 22000;

/// The OpenLogi folder under Program Files.
const OPENLOGI_DIR: &str = "OpenLogi";

/// The folder under the OpenLogi folder that holds the DLL.
const CAMERA_DIR: &str = "camera";

/// The DLL file name.
const DLL_NAME: &str = "openlogi_camera_source.dll";

/// Where the previous DLL goes when a copy cannot overwrite it.
const RETIRED_NAME: &str = "openlogi_camera_source.old";

/// The value that tells COM the server can run in any apartment.
const THREADING_MODEL: &str = "ThreadingModel";

/// The `ThreadingModel` value OpenLogi uses.
const THREADING_BOTH: &str = "Both";

/// Room for a registry string, in UTF-16 units.
const STRING_UNITS: usize = 1024;

/// Reads whether the camera source with class id `clsid` is installed. Reads the
/// registry and checks that the DLL the registration points at exists. A malformed
/// class id is never looked up, so it reads as not installed.
pub(crate) fn state(clsid: &str) -> CameraSourceState {
    if !build_supported() {
        CameraSourceState::Unsupported
    } else if valid_clsid(clsid) && installed_dll_exists(clsid) {
        CameraSourceState::Installed
    } else {
        CameraSourceState::NotInstalled
    }
}

/// Copies `dll` into the OpenLogi camera folder and registers it as a camera under
/// `clsid`.
pub(crate) fn install(clsid: &str, dll: &Path) -> Result<(), CameraError> {
    if !build_supported() {
        return Err(CameraError::Unsupported);
    }
    check_clsid(clsid)?;
    if !dll.is_file() {
        return Err(CameraError::Os(format!(
            "{} is not an existing file",
            dll.display()
        )));
    }
    let program_files = program_files()?;
    fs_result(std::fs::create_dir_all(camera_dir(&program_files)))?;
    place_dll(
        dll,
        &target_dll(&program_files),
        &retired_dll(&program_files),
    )?;
    register(clsid, &target_dll(&program_files))
}

/// Unregisters the camera source with class id `clsid`, then removes its DLL and the
/// OpenLogi folders that are left empty. Missing items count as removed. The camera
/// report lives in the OpenLogi folder, so it is removed before that folder is.
pub(crate) fn remove(clsid: &str) -> Result<(), CameraError> {
    check_clsid(clsid)?;
    let mut first = None;
    keep_first(&mut first, delete_class_key(clsid));
    match program_files() {
        Ok(program_files) => {
            let steps = [
                std::fs::remove_file(target_dll(&program_files)),
                std::fs::remove_file(retired_dll(&program_files)),
                std::fs::remove_dir(camera_dir(&program_files)),
                crate::elevate::write_camera_report(&[]),
                std::fs::remove_dir(openlogi_dir(&program_files)),
            ];
            for step in steps {
                keep_first(&mut first, fs_result(ignore_missing(step)));
            }
        }
        Err(error) => keep_first(&mut first, Err(error)),
    }
    first.map_or(Ok(()), Err)
}

/// Keeps the first error seen and drops the rest, so later steps still run.
fn keep_first(first: &mut Option<CameraError>, result: Result<(), CameraError>) {
    if let Err(error) = result {
        first.get_or_insert(error);
    }
}

/// Whether the Windows build number is one that accepts the camera source.
fn build_supported() -> bool {
    Key::open(HKEY_LOCAL_MACHINE, CURRENT_VERSION)
        .and_then(|key| key.read_string("CurrentBuildNumber"))
        .is_some_and(|text| supported(&text))
}

/// Whether the build number text is at least [`FIRST_SUPPORTED_BUILD`].
/// Anything that is not a plain number counts as unsupported.
#[must_use]
fn supported(build_text: &str) -> bool {
    build_text
        .trim()
        .parse::<u32>()
        .is_ok_and(|build| build >= FIRST_SUPPORTED_BUILD)
}

/// Whether the DLL named by the class's `InprocServer32` default value exists.
fn installed_dll_exists(clsid: &str) -> bool {
    Key::open(HKEY_LOCAL_MACHINE, &inproc_key_path(clsid))
        .and_then(|key| key.read_string(""))
        .is_some_and(|path| Path::new(&path).is_file())
}

/// Copies `source` over `target`. When that fails, as it does while the DLL is
/// loaded, moves the old file aside to `retired` and copies once more.
fn place_dll(source: &Path, target: &Path, retired: &Path) -> Result<(), CameraError> {
    if std::fs::copy(source, target).is_ok() {
        return Ok(());
    }
    fs_result(ignore_missing(std::fs::rename(target, retired)))?;
    match std::fs::copy(source, target) {
        Ok(_) => Ok(()),
        Err(error) => {
            // Best effort: put the old file back so the install is not left without one.
            let _ = std::fs::rename(retired, target);
            Err(CameraError::Os(error.to_string()))
        }
    }
}

/// Writes the COM registration of `clsid` that points at `dll`.
fn register(clsid: &str, dll: &Path) -> Result<(), CameraError> {
    let key = Key::create(HKEY_LOCAL_MACHINE, &inproc_key_path(clsid))?;
    let dll_text = dll
        .to_str()
        .ok_or_else(|| CameraError::Os(format!("{} is not valid text", dll.display())))?;
    key.set_string("", dll_text)?;
    key.set_string(THREADING_MODEL, THREADING_BOTH)
}

/// Deletes the class registration: its whole tree, then the key itself.
/// A missing key counts as removed.
fn delete_class_key(clsid: &str) -> Result<(), CameraError> {
    let class = wide(&class_key_path(clsid));
    // SAFETY: `class` is NUL-terminated and lives across both calls; the root is a
    // predefined handle that must not be closed.
    let tree = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, class.as_ptr()) };
    registry_result(tree)?;
    // SAFETY: as above; deleting the key after its tree is gone.
    let key = unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, class.as_ptr()) };
    registry_result(key)
}

/// The Program Files folder, from the Shell and never from an environment variable.
/// Shared with the camera report, which lives in the OpenLogi folder beneath it.
pub(crate) fn program_files() -> Result<PathBuf, CameraError> {
    let mut folder: *mut u16 = ptr::null_mut();
    // SAFETY: `FOLDERID_ProgramFiles` is a static GUID; no user token is passed;
    // `folder` is a valid out pointer that the system fills on success.
    let status = unsafe {
        SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, ptr::null_mut(), &raw mut folder)
    };
    // The caller frees the pointer whether or not the call succeeded.
    let owned = CoTaskMem(folder);
    if status != 0 {
        return Err(CameraError::Os(format!(
            "could not find Program Files (HRESULT {status:#x})"
        )));
    }
    if folder.is_null() {
        return Err(CameraError::Os(
            "Program Files lookup returned no path".to_owned(),
        ));
    }
    let mut length = 0;
    // SAFETY: on success `folder` is a NUL-terminated wide string that stays valid
    // until `owned` is dropped at the end of this function; each read before the
    // terminator is in bounds.
    while unsafe { *folder.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: `folder` points to `length` initialized units, measured above.
    let units = unsafe { std::slice::from_raw_parts(folder, length) };
    let path = PathBuf::from(String::from_utf16_lossy(units));
    drop(owned);
    Ok(path)
}

/// Frees a string the Shell allocated, when dropped.
struct CoTaskMem(*mut u16);

impl Drop for CoTaskMem {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `SHGetKnownFolderPath` and is freed exactly once.
        unsafe { CoTaskMemFree(self.0.cast()) };
    }
}

/// A registry key this process has open, closed when dropped.
struct Key(HKEY);

impl Key {
    /// Opens `subkey` under `root` for reading. `None` when it does not exist.
    fn open(root: HKEY, subkey: &str) -> Option<Self> {
        let subkey = wide(subkey);
        let mut key: HKEY = ptr::null_mut();
        // SAFETY: `subkey` is NUL-terminated and lives across the call; `key` is a
        // valid out pointer; the options argument is documented as zero.
        let status = unsafe { RegOpenKeyExW(root, subkey.as_ptr(), 0, KEY_READ, &raw mut key) };
        (status == ERROR_SUCCESS).then_some(Self(key))
    }

    /// Creates `subkey` under `root` (and any missing parents) for writing.
    fn create(root: HKEY, subkey: &str) -> Result<Self, CameraError> {
        create_key(root, subkey, false)
            .map(|(key, _)| Self(key))
            .ok_or_else(|| CameraError::Os(format!("could not create registry key {subkey}")))
    }

    /// Reads the string value `name` (empty for the default value). `None` when the
    /// value is missing, is not a string, or is longer than the buffer.
    fn read_string(&self, name: &str) -> Option<String> {
        let name = wide(name);
        let mut buffer = vec![0u16; STRING_UNITS];
        let mut bytes = u32::try_from(STRING_UNITS * 2).ok()?;
        let mut kind = 0;
        // SAFETY: `name` is NUL-terminated; `buffer` is valid for `bytes` bytes and
        // `bytes` gives that size; `kind` and `bytes` are valid out pointers.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                ptr::null(),
                &raw mut kind,
                buffer.as_mut_ptr().cast::<u8>(),
                &raw mut bytes,
            )
        };
        if status != ERROR_SUCCESS || kind != REG_SZ {
            return None;
        }
        let units = (usize::try_from(bytes).ok()? / 2).min(buffer.len());
        Some(
            String::from_utf16_lossy(&buffer[..units])
                .trim_end_matches('\0')
                .to_owned(),
        )
    }

    /// Writes the string value `name` (empty for the default value).
    fn set_string(&self, name: &str, value: &str) -> Result<(), CameraError> {
        let name = wide(name);
        let data = wide(value);
        let bytes = u32::try_from(data.len() * 2)
            .map_err(|_| CameraError::Os("registry value is too long".to_owned()))?;
        // SAFETY: `name` and `data` are NUL-terminated and live across the call; `data`
        // holds `bytes` bytes including the terminator, as REG_SZ requires.
        let status = unsafe {
            RegSetValueExW(
                self.0,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast::<u8>(),
                bytes,
            )
        };
        registry_result(status)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        close_key(self.0);
    }
}

/// Maps a Win32 status to a result. Missing keys count as success, as removal wants.
fn registry_result(status: u32) -> Result<(), CameraError> {
    match status {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(()),
        code => Err(CameraError::Os(format!(
            "registry call failed with code {code}"
        ))),
    }
}

/// Maps an I/O result to success when the item is already gone or the folder is not
/// empty, which leaves it in place.
fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Turns an I/O result into a [`CameraError`].
fn fs_result<T>(result: io::Result<T>) -> Result<T, CameraError> {
    result.map_err(|error| CameraError::Os(error.to_string()))
}

/// A string as the NUL-terminated UTF-16 the Windows calls take.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether `clsid` is exactly the registry form `{8-4-4-4-12}`: 38 bytes, braces at both
/// ends, hyphens at offsets 9, 14, 19 and 24, and ASCII hex digits everywhere else. Registry
/// paths are built from it and `remove` deletes them, so anything else is refused before the
/// registry is touched; a backslash, space or wildcard never passes.
#[must_use]
fn valid_clsid(clsid: &str) -> bool {
    clsid.len() == 38
        && clsid
            .as_bytes()
            .iter()
            .enumerate()
            .all(|(offset, &byte)| match offset {
                0 => byte == b'{',
                37 => byte == b'}',
                9 | 14 | 19 | 24 => byte == b'-',
                _ => byte.is_ascii_hexdigit(),
            })
}

/// Refuses a malformed class id with an error that names it.
fn check_clsid(clsid: &str) -> Result<(), CameraError> {
    if valid_clsid(clsid) {
        Ok(())
    } else {
        Err(CameraError::Os(format!("malformed class id {clsid}")))
    }
}

/// The registry path of a class: `Software\Classes\CLSID\{clsid}`.
#[must_use]
fn class_key_path(clsid: &str) -> String {
    format!(r"Software\Classes\CLSID\{clsid}")
}

/// The registry path of a class's in-process server: `...\{clsid}\InprocServer32`.
#[must_use]
fn inproc_key_path(clsid: &str) -> String {
    format!(r"{}\InprocServer32", class_key_path(clsid))
}

/// The OpenLogi folder under `program_files`.
#[must_use]
fn openlogi_dir(program_files: &Path) -> PathBuf {
    program_files.join(OPENLOGI_DIR)
}

/// The camera folder under the OpenLogi folder.
#[must_use]
fn camera_dir(program_files: &Path) -> PathBuf {
    openlogi_dir(program_files).join(CAMERA_DIR)
}

/// The installed DLL: `<Program Files>\OpenLogi\camera\openlogi_camera_source.dll`.
#[must_use]
fn target_dll(program_files: &Path) -> PathBuf {
    camera_dir(program_files).join(DLL_NAME)
}

/// The previous DLL, moved aside when it cannot be overwritten.
#[must_use]
fn retired_dll(program_files: &Path) -> PathBuf {
    camera_dir(program_files).join(RETIRED_NAME)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        check_clsid, class_key_path, inproc_key_path, retired_dll, supported, target_dll,
        valid_clsid,
    };
    use crate::system_camera::CameraError;

    const CLSID: &str = "{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E64}";

    #[test]
    fn a_class_id_in_braces_and_38_characters_is_valid() {
        assert!(valid_clsid(CLSID));
        assert!(matches!(check_clsid(CLSID), Ok(())));
    }

    #[test]
    fn a_class_id_in_lowercase_hex_is_valid() {
        assert!(valid_clsid("{7b1e3c52-9a4f-4d6b-8e21-5c0a9f3d7e64}"));
    }

    #[test]
    fn a_malformed_class_id_is_refused() {
        assert!(!valid_clsid(""));
        assert!(!valid_clsid("7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E64"));
        assert!(!valid_clsid("{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E64"));
        assert!(!valid_clsid("{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E6}"));
        assert!(!valid_clsid("{7B1E3C52\\9A4F-4D6B-8E21-5C0A9F3D7E64}"));
        assert!(!valid_clsid("{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E6Z}"));
        assert!(!valid_clsid("{7B1E3C52-9A4F-4D6B-8E21-5C0A9F3D7E6*}"));
        assert!(!valid_clsid("{7B1E3C520-9A4F-4D6B-8E21-5C0A9F3D7E6}"));
        assert!(!valid_clsid("{7B1E3C52-9A4F4-D6B-8E21-5C0A9F3D7E64}"));
        assert!(matches!(check_clsid("{7B1E3C52}"), Err(CameraError::Os(_))));
    }

    #[test]
    fn builds_from_22000_are_supported() {
        assert!(supported("22000"));
        assert!(supported("26100\n"));
    }

    #[test]
    fn builds_below_22000_are_not_supported() {
        assert!(!supported("21999"));
        assert!(!supported("19045"));
    }

    #[test]
    fn empty_or_garbage_build_text_is_not_supported() {
        assert!(!supported(""));
        assert!(!supported("abc"));
        assert!(!supported("22000.1"));
    }

    #[test]
    fn class_key_is_under_clsid() {
        let key = class_key_path(CLSID);
        assert!(Path::new(&key).ends_with(Path::new(&format!(r"Software\Classes\CLSID\{CLSID}"))));
    }

    #[test]
    fn inproc_key_is_the_class_key_plus_the_server_name() {
        let key = inproc_key_path(CLSID);
        assert!(Path::new(&key).ends_with(Path::new(&format!(
            r"Software\Classes\CLSID\{CLSID}\InprocServer32"
        ))));
    }

    #[test]
    fn dll_is_in_the_camera_folder_under_openlogi() {
        let program_files = Path::new(r"C:\Program Files");
        assert!(
            target_dll(program_files)
                .ends_with(Path::new(r"OpenLogi\camera\openlogi_camera_source.dll"))
        );
        assert!(
            retired_dll(program_files)
                .ends_with(Path::new(r"OpenLogi\camera\openlogi_camera_source.old"))
        );
    }
}
