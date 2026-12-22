//! Windows input hooks and foreground-application observation.
//!
//! Keep the cursor and worker models available to tests on every host;
//! native hooks and message pumps are only compiled on Windows.

mod cursor;
mod input_layout_model;
mod scroll_direction;
mod worker;

#[cfg(target_os = "windows")]
pub(crate) mod account;
#[cfg(target_os = "windows")]
pub(crate) mod camera_devices;
#[cfg(target_os = "windows")]
pub(crate) mod camera_source;
#[cfg(target_os = "windows")]
pub(crate) mod camera_tasks;
#[cfg(target_os = "windows")]
pub(crate) mod elevate;
#[cfg(target_os = "windows")]
pub(crate) mod foreground;
#[cfg(target_os = "windows")]
mod hook;
#[cfg(target_os = "windows")]
pub(crate) mod input_layout;
#[cfg(target_os = "windows")]
pub(crate) mod microphone;
#[cfg(target_os = "windows")]
pub(crate) mod session;
#[cfg(target_os = "windows")]
pub(crate) mod task_registration;
mod task_transaction;

#[cfg(target_os = "windows")]
pub(crate) mod pointer;
#[cfg(target_os = "windows")]
pub(crate) mod probe;

#[cfg(target_os = "windows")]
pub(crate) use hook::Backend;
