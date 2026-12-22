//! The scheduled tasks that switch one camera off or on: their names, their XML,
//! reading the folder, and running or deleting them with `schtasks.exe`.
//! Registering them is `task_registration`, through the Task Scheduler COM API,
//! so the XML never touches disk.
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
use super::task_registration;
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

/// The permission described by the output of `schtasks /query /fo csv /nh`.
///
/// A camera counts only when both of its tasks are listed. Lines that are not
/// task rows of the folder are ignored; the other columns are never read.
#[must_use]
pub(crate) fn permission_from_listing(csv: &str) -> CameraPermission {
    let mut off = BTreeSet::new();
    let mut on = BTreeSet::new();
    for path in task_paths(csv) {
        let Some(name) = path.strip_prefix(TASK_FOLDER) else {
            continue;
        };
        if let Some(key) = name.strip_prefix("off-").filter(|key| is_key(key)) {
            off.insert(key.to_owned());
        } else if let Some(key) = name.strip_prefix("on-").filter(|key| is_key(key)) {
            on.insert(key.to_owned());
        }
    }
    CameraPermission {
        cameras: off.intersection(&on).cloned().collect(),
    }
}

/// The task paths, as quoted in the first column of each listed row.
fn task_paths(csv: &str) -> Vec<&str> {
    csv.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix('"')?;
            let end = rest.find('"')?;
            Some(&rest[..end])
        })
        .filter(|path| path.starts_with(TASK_FOLDER))
        .collect()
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

/// The switch tasks registered now. Nothing when the folder is missing.
pub(crate) fn permission() -> CameraPermission {
    let Some(schtasks) = system_tool("schtasks.exe") else {
        return CameraPermission::default();
    };
    match query_folder(&schtasks) {
        Some(output) if output.status.success() => {
            permission_from_listing(&String::from_utf8_lossy(&output.stdout))
        }
        _ => CameraPermission::default(),
    }
}

/// Lists the folder's tasks as CSV.
fn query_folder(schtasks: &Path) -> Option<Output> {
    run(
        schtasks,
        &["/query", "/fo", "csv", "/nh", "/tn", TASK_FOLDER],
    )
}

/// Starts the switch task of one physical camera.
pub(crate) fn request(instance_id: &str, power: CameraPower) -> Result<(), CameraError> {
    if !valid_instance_id(instance_id) || !is_physical(instance_id) {
        return Err(CameraError::InvalidCamera);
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

/// Registers the off and on tasks of every listed camera that is connected now.
pub(crate) fn allow(cameras: &[String]) -> Result<(), CameraError> {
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
    task_registration::register_tasks(tasks)
}

/// Whether `camera` is the device named by `wanted`, ignoring ASCII case.
fn same_id(camera: &SystemCamera, wanted: &str) -> bool {
    camera.id.eq_ignore_ascii_case(wanted)
}

/// Deletes every task under the folder, then the empty folder itself. A missing
/// folder is success. A folder that cannot be deleted is logged and left alone.
pub(crate) fn remove() -> Result<(), CameraError> {
    delete_tasks(|_| true)?;
    if let Err(error) = task_registration::remove_camera_folder() {
        tracing::debug!(%error, "the empty camera task folder was not deleted");
    }
    Ok(())
}

/// Deletes only the off and on tasks of `cameras` (matched by ASCII case-insensitive
/// name), leaving the other tasks and the folder alone. Used to undo a failed allow.
pub(crate) fn forget(cameras: &[String]) -> Result<(), CameraError> {
    delete_tasks(|path| owned_by_any(path, cameras))
}

/// Whether `path` is the off or on task of one of `cameras`.
fn owned_by_any(path: &str, cameras: &[String]) -> bool {
    cameras.iter().any(|camera| {
        [CameraPower::Off, CameraPower::On]
            .into_iter()
            .any(|power| task_name(camera, power).eq_ignore_ascii_case(path))
    })
}

/// Deletes every listed task that `keep` accepts. Every task is attempted; the first
/// failure is returned after the rest were tried. A missing folder is success.
fn delete_tasks(keep: impl Fn(&str) -> bool) -> Result<(), CameraError> {
    let schtasks = system_tool("schtasks.exe")
        .ok_or_else(|| CameraError::Os("schtasks.exe was not found".to_owned()))?;
    let Some(listing) = query_folder(&schtasks) else {
        return Err(CameraError::Os("schtasks.exe could not start".to_owned()));
    };
    if !listing.status.success() {
        return Ok(());
    }
    let mut first_error = None;
    for path in task_paths(&String::from_utf8_lossy(&listing.stdout)) {
        if !keep(path) {
            continue;
        }
        let failure = match run(&schtasks, &["/delete", "/f", "/tn", path]) {
            Some(output) if output.status.success() => continue,
            Some(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            None => "schtasks.exe could not start".to_owned(),
        };
        first_error.get_or_insert(CameraError::Os(failure));
    }
    first_error.map_or(Ok(()), Err)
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

    #[test]
    fn listing_with_the_portuguese_sample_finds_the_pair() {
        let key = camera_key(ID);
        let csv = format!(
            "\"\\OpenLogi\\Camera\\off-{key}\",\"N/A\",\"Pronto\"\n\
             \"\\OpenLogi\\Camera\\on-{key}\",\"N/A\",\"Pronto\"\n"
        );
        let permission = permission_from_listing(&csv);
        assert!(permission.covers(ID));
        assert_eq!(permission.cameras.len(), 1);
    }

    #[test]
    fn a_half_pair_is_not_a_permission() {
        let key = camera_key(ID);
        let csv = format!("\"\\OpenLogi\\Camera\\off-{key}\",\"N/A\",\"Pronto\"\n");
        assert!(!permission_from_listing(&csv).is_given());
    }

    #[test]
    fn garbage_and_empty_listings_give_no_permission() {
        assert!(!permission_from_listing("").is_given());
        assert!(
            !permission_from_listing("garbage\n\"x\"\n\"\\Other\\off-0123456789abcdef\"")
                .is_given()
        );
        let upper = format!(
            "\"\\OpenLogi\\Camera\\off-{}\"\n\"\\OpenLogi\\Camera\\on-{}\"",
            camera_key(ID).to_uppercase(),
            camera_key(ID).to_uppercase()
        );
        assert!(
            !permission_from_listing(&upper).is_given(),
            "keys are lowercase"
        );
        let short = "\"\\OpenLogi\\Camera\\off-0123\"\n\"\\OpenLogi\\Camera\\on-0123\"";
        assert!(
            !permission_from_listing(short).is_given(),
            "keys are 16 digits"
        );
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

    #[test]
    fn task_paths_keep_only_the_folder_rows() {
        let csv = "\"\\OpenLogi\\Camera\\on-0123456789abcdef\",\"N/A\"\n\"\\Other\\x\",\"N/A\"\nnot a row\n";
        assert_eq!(
            task_paths(csv),
            vec!["\\OpenLogi\\Camera\\on-0123456789abcdef"]
        );
    }

    #[test]
    fn forget_selects_only_the_tasks_of_the_listed_cameras() {
        let listed = [ID.to_owned()];
        let off = task_name(ID, CameraPower::Off);
        let on = task_name(ID, CameraPower::On);
        assert!(owned_by_any(&off, &listed));
        assert!(owned_by_any(&on, &listed));
        assert!(owned_by_any(&on.to_ascii_uppercase(), &listed));
        let other = task_name("USB\\VID_046D&PID_0825\\A", CameraPower::Off);
        assert!(!owned_by_any(&other, &listed));
        assert!(!owned_by_any("\\OpenLogi\\Camera\\readme", &listed));
        assert!(!owned_by_any(&off, &[]));
    }
}
