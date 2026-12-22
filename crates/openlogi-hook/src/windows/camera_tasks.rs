//! The scheduled tasks that switch one camera off or on: their names, their XML,
//! and starting them with `schtasks.exe`. Registering, listing and deleting them is
//! `task_registration`, through the Task Scheduler COM API, so the XML never touches
//! disk and a failed read is never taken for an empty folder.
//!
//! Every task runs as SYSTEM and runs only `pnputil.exe` with fixed arguments;
//! the agent later only starts one by name. Nothing here runs a task.
#![expect(
    unsafe_code,
    reason = "GetSystemDirectoryW is a Win32 call with no safe wrapper in windows-sys"
)]

use std::collections::BTreeSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::camera_devices::is_physical;
use super::{account, task_registration};
use crate::system_camera::{
    CameraError, CameraPermission, CameraPower, SystemCamera, camera_key, system_cameras,
};

/// The task folder every switch task lives in, with its trailing separator.
pub(crate) const TASK_FOLDER: &str = "\\OpenLogi\\Camera\\";

/// `CREATE_NO_WINDOW`: child processes get no console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The longest instance id accepted, in bytes.
const MAX_INSTANCE_ID_LEN: usize = 200;

/// The name of the task that switches `instance_id` to `power`.
#[must_use]
pub(crate) fn task_name(instance_id: &str, power: CameraPower) -> String {
    format!(
        "{TASK_FOLDER}{}-{}",
        power_word(power),
        camera_key(instance_id)
    )
}

/// The task name without its folder (`off-<key>` or `on-<key>`), or `None` when
/// `name` is not inside the camera folder. Registration uses this leaf, so the
/// name it registers is always the one `task_name` returns.
#[must_use]
pub(crate) fn task_leaf(name: &str) -> Option<&str> {
    name.strip_prefix(TASK_FOLDER)
}

/// The `pnputil.exe` arguments that switch `instance_id` to `power`.
#[must_use]
pub(crate) fn arguments(instance_id: &str, power: CameraPower) -> String {
    let verb = match power {
        CameraPower::Off => "/disable-device",
        CameraPower::On => "/enable-device",
    };
    format!("{verb} \"{instance_id}\"")
}

/// Whether `id` may be written into a task: 1 to 200 printable ASCII characters,
/// none of the characters that would break the command or the XML.
#[must_use]
pub(crate) fn valid_instance_id(id: &str) -> bool {
    (1..=MAX_INSTANCE_ID_LEN).contains(&id.len())
        && id
            .chars()
            .all(|c| matches!(c, ' '..='~') && !matches!(c, '"' | '<' | '>' | '|' | '%' | '^'))
}

/// The XML of a task that runs `pnputil` (at `pnputil`) with `arguments` as SYSTEM.
#[must_use]
pub(crate) fn task_xml(pnputil: &Path, arguments: &str) -> String {
    let command = xml_escape(&pnputil.to_string_lossy());
    let arguments = xml_escape(arguments);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>OpenLogi: switches cameras off or on</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>S-1-5-18</UserId>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT1M</ExecutionTimeLimit>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
  </Settings>
  <Triggers />
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// Replaces the characters that are special in XML text.
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The permission given by the task names `leaves`. A camera counts only when both
/// of its tasks are listed; every other name is ignored.
#[must_use]
fn permission_from_leaves(leaves: &[String]) -> CameraPermission {
    let keys = |prefix: &str| -> BTreeSet<String> {
        leaves
            .iter()
            .filter_map(|leaf| leaf.strip_prefix(prefix))
            .filter(|key| is_key(key))
            .map(str::to_owned)
            .collect()
    };
    CameraPermission {
        cameras: keys("off-").intersection(&keys("on-")).cloned().collect(),
    }
}

/// Whether `text` is exactly 16 lowercase hex digits.
fn is_key(text: &str) -> bool {
    text.len() == 16
        && text
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

fn power_word(power: CameraPower) -> &'static str {
    match power {
        CameraPower::Off => "off",
        CameraPower::On => "on",
    }
}

/// The full path of a System32 tool, from `GetSystemDirectoryW`.
fn system_tool(name: &str) -> Option<PathBuf> {
    let mut buffer = vec![0_u16; 260];
    let capacity = u32::try_from(buffer.len()).unwrap_or(0);
    // SAFETY: `buffer` has `capacity` UTF-16 units, the length passed with it.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), capacity) };
    if len == 0 || len as usize >= buffer.len() {
        return None;
    }
    let directory = String::from_utf16_lossy(&buffer[..len as usize]);
    Some(Path::new(&directory).join(name))
}

/// Runs `program` with `arguments`, no window, no stdin, output captured.
fn run(program: &Path, arguments: &[&str]) -> Option<Output> {
    Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()
}

/// The cameras this user may switch now. Tasks that anyone else may start, or that
/// belong to another user, do not count, so the app asks for the permission again.
pub(crate) fn permission() -> Result<CameraPermission, CameraError> {
    let account = account::current_account_sid()
        .ok_or_else(|| CameraError::Os("the current Windows user is unknown".to_owned()))?;
    task_registration::tasks_startable_by(account).map(|leaves| permission_from_leaves(&leaves))
}

/// Starts the switch task of one physical camera.
pub(crate) fn request(instance_id: &str, power: CameraPower) -> Result<(), CameraError> {
    if !valid_instance_id(instance_id) || !is_physical(instance_id) {
        return Err(CameraError::InvalidCamera);
    }
    if !permission()?.covers(instance_id) {
        return Err(CameraError::NotAllowed);
    }
    let schtasks = system_tool("schtasks.exe")
        .ok_or_else(|| CameraError::Os("schtasks.exe was not found".to_owned()))?;
    let name = task_name(instance_id, power);
    let output = run(&schtasks, &["/run", "/tn", name.as_str()])
        .ok_or_else(|| CameraError::Os("schtasks.exe could not start".to_owned()))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(CameraError::NotAllowed)
    }
}

/// Registers the off and on tasks of every listed camera that is connected now, for
/// the user `account` only. An `account` other than the administrator running this is
/// named on screen first, because it came from the program that asked.
pub(crate) fn allow(cameras: &[String], account: &str) -> Result<(), CameraError> {
    let account = account::user_account(account).ok_or(CameraError::InvalidAccount)?;
    let present = system_cameras();
    let pnputil = system_tool("pnputil.exe")
        .ok_or_else(|| CameraError::Os("pnputil.exe was not found".to_owned()))?;
    let mut tasks = Vec::new();
    for wanted in cameras {
        let Some(camera) = present.iter().find(|camera| same_id(camera, wanted)) else {
            continue;
        };
        if !valid_instance_id(&camera.id) || !is_physical(&camera.id) {
            continue;
        }
        for power in [CameraPower::Off, CameraPower::On] {
            let xml = task_xml(&pnputil, &arguments(&camera.id, power));
            tasks.push((task_name(&camera.id, power), xml));
        }
    }
    if tasks.is_empty() {
        return Err(CameraError::InvalidCamera);
    }
    if account::current_account_sid().as_ref() != Some(&account.sid) && !account::confirm(&account)
    {
        return Err(CameraError::AccountNotConfirmed);
    }
    task_registration::register_tasks(tasks, account.sid)
}

/// Whether `camera` is the device named by `wanted`, ignoring ASCII case.
fn same_id(camera: &SystemCamera, wanted: &str) -> bool {
    camera.id.eq_ignore_ascii_case(wanted)
}

/// Deletes every task under the folder, then the empty folder itself. A missing
/// folder is success. A folder that cannot be deleted is logged and left alone.
pub(crate) fn remove() -> Result<(), CameraError> {
    task_registration::delete_tasks()?;
    if let Err(error) = task_registration::remove_camera_folder() {
        tracing::debug!(%error, "the empty camera task folder was not deleted");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "USB\\VID_0BDA&PID_5522&MI_00\\6&19F9F46E&0&0000";

    #[test]
    fn task_name_of_the_empty_id_uses_the_offset_basis() {
        assert_eq!(
            task_name("", CameraPower::Off),
            "\\OpenLogi\\Camera\\off-cbf29ce484222325"
        );
    }

    #[test]
    fn task_names_have_the_two_shapes() {
        let off = task_name(ID, CameraPower::Off);
        let on = task_name(ID, CameraPower::On);
        assert!(off.starts_with("\\OpenLogi\\Camera\\off-"));
        assert!(on.starts_with("\\OpenLogi\\Camera\\on-"));
        assert_eq!(off.len(), "\\OpenLogi\\Camera\\off-".len() + 16);
        assert_eq!(
            task_name(&ID.to_lowercase(), CameraPower::On),
            on,
            "the key ignores letter case"
        );
    }

    #[test]
    fn arguments_quote_the_id() {
        assert_eq!(
            arguments(ID, CameraPower::Off),
            format!("/disable-device \"{ID}\"")
        );
        assert_eq!(
            arguments(ID, CameraPower::On),
            format!("/enable-device \"{ID}\"")
        );
    }

    #[test]
    fn real_ids_are_valid_and_bad_characters_are_not() {
        assert!(valid_instance_id(ID));
        assert!(valid_instance_id("A"));
        assert!(!valid_instance_id(""));
        assert!(!valid_instance_id(&"A".repeat(201)));
        assert!(valid_instance_id(&"A".repeat(200)));
        for bad in ["a\"b", "<x", "x>", "a|b", "100%", "a^b", "tab\there", "é"] {
            assert!(!valid_instance_id(bad), "{bad:?} must be refused");
        }
    }

    #[test]
    fn task_xml_escapes_the_command_and_the_arguments() {
        let xml = task_xml(
            Path::new("C:\\Windows\\System32\\pnputil.exe"),
            &arguments(ID, CameraPower::Off),
        );
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-16\"?>"));
        assert!(xml.contains("<UserId>S-1-5-18</UserId>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains(
            "<Arguments>/disable-device &quot;USB\\VID_0BDA&amp;PID_5522&amp;MI_00\\6&amp;19F9F46E&amp;0&amp;0000&quot;</Arguments>"
        ));
        assert!(xml.contains("<Command>C:\\Windows\\System32\\pnputil.exe</Command>"));
    }

    #[test]
    fn task_leaf_is_the_name_without_its_folder() {
        let name = task_name(ID, CameraPower::On);
        let leaf = task_leaf(&name).expect("names start with the folder");
        assert!(leaf.starts_with("on-"));
        assert_eq!(task_leaf("\\Other\\on-x"), None);
    }

    fn leaves(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_camera_with_both_tasks_is_permitted() {
        let key = camera_key(ID);
        let permission = permission_from_leaves(&[format!("off-{key}"), format!("on-{key}")]);
        assert!(permission.covers(ID));
        assert_eq!(permission.cameras.len(), 1);
    }

    #[test]
    fn a_half_pair_is_not_a_permission() {
        let half = [format!("off-{}", camera_key(ID))];
        assert!(!permission_from_leaves(&half).is_given());
    }

    #[test]
    fn names_that_are_no_switch_task_give_no_permission() {
        for names in [
            &[][..],
            &["readme", "off", "on-"],
            // Keys are 16 lowercase digits.
            &["off-0123456789ABCDEF", "on-0123456789ABCDEF"],
            &["off-0123", "on-0123"],
        ] {
            assert!(
                !permission_from_leaves(&leaves(names)).is_given(),
                "{names:?}"
            );
        }
    }

    /// The XML a real switch task is registered with, for one instance id.
    fn real_xml(instance_id: &str, power: CameraPower) -> String {
        task_xml(
            Path::new("C:\\Windows\\System32\\pnputil.exe"),
            &arguments(instance_id, power),
        )
    }

    #[test]
    fn task_xml_is_accepted_by_task_scheduler_for_the_reported_camera() {
        for power in [CameraPower::Off, CameraPower::On] {
            let xml = real_xml(ID, power);
            task_registration::check_task_xml(&xml)
                .unwrap_or_else(|error| panic!("Task Scheduler refused the XML: {error}"));
        }
    }

    #[test]
    fn task_xml_is_accepted_for_ids_with_special_characters() {
        for id in [
            "USB\\VID_0BDA&PID_5522&MI_00\\6&19F9F46E&0&0000",
            "ROOT\\IMAGE\\{0000-1#2}",
            "USB\\#VID_046D&PID_0825\\A&B",
            "HID\\VID_046D&PID_C52B\\7&1A2B3C4D&0&0000",
        ] {
            assert!(valid_instance_id(id), "{id} is a valid id");
            let xml = real_xml(id, CameraPower::Off);
            task_registration::check_task_xml(&xml)
                .unwrap_or_else(|error| panic!("{id}: Task Scheduler refused the XML: {error}"));
        }
    }

    #[test]
    fn an_unescaped_ampersand_in_the_arguments_is_refused() {
        let broken = real_xml(ID, CameraPower::Off).replace("&amp;", "&");
        assert!(
            task_registration::check_task_xml(&broken).is_err(),
            "a bare & is not well-formed XML"
        );
    }
}
