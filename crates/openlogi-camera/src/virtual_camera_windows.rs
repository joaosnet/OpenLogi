//! The Windows virtual camera: a Media Foundation software camera, registered
//! from a worker thread that keeps it alive until the owner drops it.
//!
//! Media Foundation objects are COM and must be released on the apartment that
//! created them, so the whole camera lives on one thread. The owner only holds
//! the stop channel and the join handle.

#![expect(
    unsafe_code,
    reason = "Media Foundation virtual camera registration, which is Win32 COM"
)]

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use windows::Win32::Media::MediaFoundation::{
    IMFAsyncCallback, IMFVirtualCamera, MFCreateVirtualCamera, MFVirtualCameraAccess_CurrentUser,
    MFVirtualCameraLifetime_Session, MFVirtualCameraType_SoftwareCameraSource,
};
use windows::core::PCWSTR;

use crate::com_windows::ComApartment;
use crate::virtual_camera::{VirtualCameraError, classify_hresult};

/// Owns the thread that holds a registered virtual camera. Dropping it removes
/// the camera and waits for the thread to finish.
pub(crate) struct Worker {
    /// Closing this channel tells the thread to remove the camera.
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Dropping the sender wakes the thread; it then removes the camera.
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            // A panicked camera thread has nothing left to clean up.
            drop(thread.join());
        }
    }
}

/// Registers the camera on a new thread and returns once Windows has started it.
pub(crate) fn start(friendly_name: &str, clsid: &str) -> Result<Worker, VirtualCameraError> {
    let name = wide(friendly_name);
    let clsid = wide(clsid);
    let (stop_tx, stop_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("openlogi-virtual-camera".to_owned())
        .spawn(move || run(&name, &clsid, &ready_tx, &stop_rx))
        .map_err(|error| VirtualCameraError::Os(error.to_string()))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Worker {
            stop: Some(stop_tx),
            thread: Some(thread),
        }),
        Ok(Err(error)) => {
            drop(thread.join());
            Err(error)
        }
        Err(_) => {
            drop(thread.join());
            Err(VirtualCameraError::Os(
                "the virtual camera thread stopped before it started".to_owned(),
            ))
        }
    }
}

/// The body of the camera thread: create, report, wait, then remove.
fn run(
    name: &[u16],
    clsid: &[u16],
    ready: &Sender<Result<(), VirtualCameraError>>,
    stop: &Receiver<()>,
) {
    // Declared in this order so they drop in reverse: camera, platform, apartment.
    let apartment = ComApartment::enter();
    let platform = match apartment.start_media_foundation() {
        Ok(platform) => platform,
        Err(error) => {
            drop(ready.send(Err(VirtualCameraError::Os(error.to_string()))));
            return;
        }
    };
    let camera = match create_and_start(name, clsid) {
        Ok(camera) => camera,
        Err(error) => {
            drop(ready.send(Err(error)));
            return;
        }
    };
    drop(ready.send(Ok(())));
    // Returns when the owner drops the worker, which closes the channel.
    let _ = stop.recv();
    remove(&camera);
    drop(camera);
    drop(platform);
}

/// Creates a session-lifetime software camera for the current user and starts it.
fn create_and_start(name: &[u16], clsid: &[u16]) -> Result<IMFVirtualCamera, VirtualCameraError> {
    // SAFETY: both buffers are NUL-terminated and outlive the call; the category
    // list is `None`, so no category GUID array is read. Called on the thread that
    // entered the apartment and started Media Foundation.
    let camera = unsafe {
        MFCreateVirtualCamera(
            MFVirtualCameraType_SoftwareCameraSource,
            MFVirtualCameraLifetime_Session,
            MFVirtualCameraAccess_CurrentUser,
            PCWSTR(name.as_ptr()),
            PCWSTR(clsid.as_ptr()),
            None,
        )
    }
    .map_err(|error| classify_hresult(error.code().0))?;
    // SAFETY: `camera` was just created on this thread and is started exactly once here;
    // no callback is supplied, so Windows reports completion through the camera's state.
    if let Err(error) = unsafe { camera.Start(None::<&IMFAsyncCallback>) } {
        remove(&camera);
        return Err(classify_hresult(error.code().0));
    }
    Ok(camera)
}

/// Removes the camera and shuts it down. Both calls are attempted; a failure here
/// has nothing useful to report, since the camera is going away either way.
fn remove(camera: &IMFVirtualCamera) {
    // SAFETY: `camera` is a live interface created on this thread; the calls are
    // the documented teardown order, and their results are ignored on purpose.
    unsafe {
        drop(camera.Remove());
        drop(camera.Shutdown());
    }
}

/// A string as the NUL-terminated UTF-16 the Media Foundation calls take.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
