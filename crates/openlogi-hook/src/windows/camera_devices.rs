//! The physical cameras Windows lists, read through the device configuration
//! manager (CfgMgr32). Read only: nothing here changes a device.
#![expect(
    unsafe_code,
    reason = "the device configuration manager is a Win32 C API with no safe wrapper in windows-sys"
)]

use std::ptr;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_PropertyW,
    CM_Get_DevNode_Status, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW,
    CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CM_PROB_DISABLED, CR_BUFFER_SMALL, CR_SUCCESS,
    DN_HAS_PROBLEM,
};
use windows_sys::Win32::Devices::Properties::{DEVPKEY_NAME, DEVPROP_TYPE_STRING, DEVPROPTYPE};

use crate::system_camera::{CameraConnection, CameraPower, SystemCamera};

/// The setup class "Camera".
const CAMERA_CLASS: &str = "{ca3e7ab9-b4c3-4ae6-8251-579ef933890f}";

/// Every physical camera connected now.
pub(crate) fn cameras() -> Vec<SystemCamera> {
    let filter = wide(CAMERA_CLASS);
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    let Some(ids) = instance_ids(&filter, flags) else {
        return Vec::new();
    };
    ids.into_iter()
        .filter(|id| is_physical(id))
        .filter_map(camera_of)
        .collect()
}

/// The instance ids the configuration manager lists for `filter`.
fn instance_ids(filter: &[u16], flags: u32) -> Option<Vec<String>> {
    // The list can grow between the size query and the fetch: retry once.
    for _ in 0..2 {
        let len = id_list_len(filter, flags)?;
        let mut buffer = vec![0_u16; len as usize];
        // SAFETY: `filter` is NUL-terminated and lives across the call; `buffer`
        // holds exactly `len` UTF-16 units, the length passed alongside it.
        let status =
            unsafe { CM_Get_Device_ID_ListW(filter.as_ptr(), buffer.as_mut_ptr(), len, flags) };
        if status == CR_SUCCESS {
            return Some(split_ids(&buffer));
        }
        if status != CR_BUFFER_SMALL {
            return None;
        }
    }
    None
}

/// The buffer length, in UTF-16 units, that the list for `filter` needs.
fn id_list_len(filter: &[u16], flags: u32) -> Option<u32> {
    let mut len = 0_u32;
    // SAFETY: `filter` is NUL-terminated and lives across the call; `len` is a
    // valid out-pointer.
    let status = unsafe { CM_Get_Device_ID_List_SizeW(&raw mut len, filter.as_ptr(), flags) };
    (status == CR_SUCCESS).then_some(len)
}

/// The camera at instance id `id`, or `None` when the device cannot be read.
fn camera_of(id: String) -> Option<SystemCamera> {
    let wide_id = wide(&id);
    let mut devinst = 0_u32;
    // SAFETY: `wide_id` is NUL-terminated and lives across the call; `devinst`
    // is a valid out-pointer.
    let status =
        unsafe { CM_Locate_DevNodeW(&raw mut devinst, wide_id.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    if status != CR_SUCCESS {
        return None;
    }
    let mut node_status = 0_u32;
    let mut problem = 0_u32;
    // SAFETY: both out-pointers are valid; `devinst` came from a successful
    // `CM_Locate_DevNodeW` just above.
    let status =
        unsafe { CM_Get_DevNode_Status(&raw mut node_status, &raw mut problem, devinst, 0) };
    if status != CR_SUCCESS {
        return None;
    }
    let power = power_from_status(node_status, problem);
    let name = device_name(devinst, &id);
    Some(SystemCamera {
        id,
        name,
        connection: CameraConnection::Connected { power },
    })
}

/// The friendly name of a device, or `id` when Windows gives none.
fn device_name(devinst: u32, id: &str) -> String {
    let mut kind: DEVPROPTYPE = 0;
    let mut size = 0_u32;
    // SAFETY: a null buffer with size 0 asks only for the size; `kind` and
    // `size` are valid out-pointers; `DEVPKEY_NAME` is a constant that outlives
    // the call.
    let status = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            &DEVPKEY_NAME,
            &raw mut kind,
            ptr::null_mut(),
            &raw mut size,
            0,
        )
    };
    if status != CR_BUFFER_SMALL || size == 0 || kind != DEVPROP_TYPE_STRING {
        return id.to_owned();
    }
    let mut bytes = vec![0_u8; size as usize];
    // SAFETY: `bytes` has `size` bytes and `size` is passed as its length; the
    // other pointers are valid as above.
    let status = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            &DEVPKEY_NAME,
            &raw mut kind,
            bytes.as_mut_ptr(),
            &raw mut size,
            0,
        )
    };
    if status != CR_SUCCESS {
        return id.to_owned();
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let name = String::from_utf16_lossy(&units);
    let name = name.trim_end_matches('\0').trim();
    if name.is_empty() {
        id.to_owned()
    } else {
        name.to_owned()
    }
}

/// `text` as NUL-terminated UTF-16.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Splits a buffer of NUL-separated UTF-16 strings that ends with an empty
/// string. A missing final NUL still yields its last string.
#[must_use]
pub(crate) fn split_ids(buffer: &[u16]) -> Vec<String> {
    buffer
        .split(|unit| *unit == 0)
        .take_while(|part| !part.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// Whether `instance_id` is a physical device: software-enumerated devices
/// (`SWD\...`, any letter case) are not.
#[must_use]
pub(crate) fn is_physical(instance_id: &str) -> bool {
    !instance_id
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("SWD\\"))
}

/// The power state from a device status and problem number: a camera is off
/// when Windows reports it disabled.
#[must_use]
pub(crate) fn power_from_status(status: u32, problem: u32) -> CameraPower {
    if status & DN_HAS_PROBLEM != 0 && problem == CM_PROB_DISABLED {
        CameraPower::Off
    } else {
        CameraPower::On
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_of_an_empty_buffer_is_empty() {
        assert!(split_ids(&[]).is_empty());
        assert!(split_ids(&[0, 0]).is_empty());
    }

    #[test]
    fn split_reads_one_id() {
        assert_eq!(split_ids(&wide_list(&["USB\\A"])), vec!["USB\\A"]);
    }

    #[test]
    fn split_reads_several_ids() {
        assert_eq!(
            split_ids(&wide_list(&["USB\\A", "PCI\\B"])),
            vec!["USB\\A", "PCI\\B"]
        );
    }

    #[test]
    fn split_accepts_a_missing_final_nul() {
        let buffer: Vec<u16> = "USB\\A\0PCI\\B".encode_utf16().collect();
        assert_eq!(split_ids(&buffer), vec!["USB\\A", "PCI\\B"]);
    }

    #[test]
    fn split_stops_at_the_empty_string_that_ends_the_list() {
        let buffer: Vec<u16> = "USB\\A\0\0PCI\\B\0\0".encode_utf16().collect();
        assert_eq!(split_ids(&buffer), vec!["USB\\A"]);
    }

    #[test]
    fn software_devices_are_not_physical() {
        assert!(!is_physical("SWD\\VCAMDEVAPI\\X"));
        assert!(!is_physical("swd\\x"));
        assert!(!is_physical("Swd\\"));
        assert!(is_physical(
            "USB\\VID_0BDA&PID_5522&MI_00\\6&19F9F46E&0&0000"
        ));
        assert!(is_physical("SW"));
        assert!(is_physical(""));
    }

    #[test]
    fn a_disabled_device_reports_off() {
        assert_eq!(
            power_from_status(DN_HAS_PROBLEM, CM_PROB_DISABLED),
            CameraPower::Off
        );
    }

    #[test]
    fn other_statuses_report_on() {
        assert_eq!(power_from_status(0, 0), CameraPower::On);
        assert_eq!(power_from_status(0, CM_PROB_DISABLED), CameraPower::On);
        assert_eq!(power_from_status(DN_HAS_PROBLEM, 1), CameraPower::On);
    }

    /// A double-NUL terminated list of `ids`, as the configuration manager returns it.
    fn wide_list(ids: &[&str]) -> Vec<u16> {
        let mut out: Vec<u16> = ids.iter().flat_map(|id| wide(id)).collect();
        out.push(0);
        out
    }
}
