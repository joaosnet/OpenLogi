//! Reads the frame pipe on its own thread and keeps the newest complete NV12 frame.
//!
//! Everything read from the pipe is untrusted. Any short read, bad header, or wrong size
//! makes the frame black and the connection is closed and retried.

#![expect(unsafe_code, reason = "reads the named pipe through Win32 file APIs")]

mod assembler;

use std::iter::once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use openlogi_camera_feed::{Nv12Frame, PIPE_NAME};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::IO::CancelIoEx;
use windows::core::PCWSTR;

use assembler::FrameAssembler;

/// Bytes requested from the pipe per `ReadFile` call.
const READ_CHUNK: usize = 64 * 1024;
/// Pause between failed connection attempts.
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// Slice used to sleep while still noticing a stop request.
const POLL_SLICE: Duration = Duration::from_millis(50);

/// A pipe handle that may move to the reader thread. The reader and the stopping thread
/// only touch it under the slot mutex, and the reader removes it before closing it.
struct SendHandle(HANDLE);

// SAFETY: a pipe HANDLE is an OS identifier; ReadFile, CancelIoEx and CloseHandle may be
// called on it from any thread, and the slot mutex serialises who closes it.
unsafe impl Send for SendHandle {}

/// Owns the pipe thread. Dropping it stops the thread and waits for it to finish.
pub(crate) struct PipeReader {
    /// Set to ask the thread to finish.
    stop: Arc<AtomicBool>,
    /// The currently open pipe handle, so `Drop` can cancel a blocked read.
    slot: Arc<Mutex<Option<SendHandle>>>,
    /// The thread, or `None` when it could not be spawned.
    thread: Option<JoinHandle<()>>,
}

impl PipeReader {
    /// Starts the pipe thread, which writes every complete frame it reads into `frame`.
    pub(crate) fn start(frame: Arc<Mutex<Nv12Frame>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(Mutex::new(None));
        let thread = std::thread::Builder::new()
            .name("openlogi-camera-pipe".to_owned())
            .spawn({
                let stop = Arc::clone(&stop);
                let slot = Arc::clone(&slot);
                move || run(&frame, &stop, &slot)
            })
            .ok();
        Self { stop, slot, thread }
    }
}

impl Drop for PipeReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let Some(thread) = self.thread.take() else {
            return;
        };
        // A read may start just after one cancel, so keep cancelling until the thread ends.
        while !thread.is_finished() {
            cancel_pending(&self.slot);
            std::thread::sleep(POLL_SLICE);
        }
        let _ = thread.join();
    }
}

/// Cancels the read in flight on the registered handle, if any.
fn cancel_pending(slot: &Mutex<Option<SendHandle>>) {
    let guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(handle) = guard.as_ref() {
        // SAFETY: the handle is registered, so the reader has not closed it: it removes the
        // handle from the slot, under this same lock, before closing it.
        let _ = unsafe { CancelIoEx(handle.0, None) };
    }
}

/// Thread body: connect, read until the pipe fails, reconnect, until stopped.
fn run(frame: &Mutex<Nv12Frame>, stop: &AtomicBool, slot: &Mutex<Option<SendHandle>>) {
    while !stop.load(Ordering::SeqCst) {
        let Some(handle) = open_pipe() else {
            wait_unless_stopped(stop, RETRY_DELAY);
            continue;
        };
        if !register(handle, stop, slot) {
            close(handle);
            return;
        }
        read_frames(handle, frame, stop);
        if let Some(registered) = take_registered(slot) {
            close(registered);
        }
    }
}

/// Opens the frame pipe for reading, or `None` when no server is there.
fn open_pipe() -> Option<HANDLE> {
    let name: Vec<u16> = PIPE_NAME.encode_utf16().chain(once(0)).collect();
    // SAFETY: `name` is a NUL-terminated UTF-16 buffer that lives for the call; the other
    // arguments are constants or null, as CreateFileW documents for opening a pipe client.
    unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0),
            None,
        )
    }
    .ok()
}

/// Puts `handle` in the slot so a stop can cancel it. Returns `false` when a stop was
/// requested first, in which case the caller must close the handle itself.
fn register(handle: HANDLE, stop: &AtomicBool, slot: &Mutex<Option<SendHandle>>) -> bool {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if stop.load(Ordering::SeqCst) {
        return false;
    }
    *guard = Some(SendHandle(handle));
    true
}

/// Removes the handle from the slot, so the caller alone may close it.
fn take_registered(slot: &Mutex<Option<SendHandle>>) -> Option<HANDLE> {
    let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
    guard.take().map(|handle| handle.0)
}

/// Feeds pipe bytes into the assembler and stores the newest complete frame. Any failure
/// or end of data makes the frame black and returns, so the caller reconnects.
fn read_frames(handle: HANDLE, frame: &Mutex<Nv12Frame>, stop: &AtomicBool) {
    let mut assembler = FrameAssembler::new();
    let mut buffer = vec![0_u8; READ_CHUNK];
    while !stop.load(Ordering::SeqCst) {
        let Some(count) = read_chunk(handle, &mut buffer) else {
            set_black(frame);
            return;
        };
        let Ok(frames) = assembler.push(&buffer[..count]) else {
            set_black(frame);
            return;
        };
        if let Some(newest) = frames.into_iter().last() {
            *frame.lock().unwrap_or_else(PoisonError::into_inner) = newest;
        }
    }
}

/// Reads at most one chunk. `None` means end of data, an error, or a cancelled read.
fn read_chunk(handle: HANDLE, buffer: &mut [u8]) -> Option<usize> {
    let mut read = 0_u32;
    // SAFETY: `buffer` is a writable slice valid for the call and `handle` is an open pipe
    // registered by this thread; `read` is a valid out pointer.
    unsafe {
        ReadFile(
            handle,
            Some(&mut *buffer),
            Some(std::ptr::from_mut(&mut read)),
            None,
        )
    }
    .ok()?;
    usize::try_from(read).ok().filter(|count| *count > 0)
}

/// Replaces the newest frame with black.
fn set_black(frame: &Mutex<Nv12Frame>) {
    *frame.lock().unwrap_or_else(PoisonError::into_inner) = Nv12Frame::black();
}

/// Closes a pipe handle this thread owns.
fn close(handle: HANDLE) {
    // SAFETY: the handle was returned by CreateFileW and is closed exactly once: it is
    // either registered (and then taken out of the slot) or never registered.
    let _ = unsafe { CloseHandle(handle) };
}

/// Sleeps for `total` in slices, returning early once a stop is requested.
fn wait_unless_stopped(stop: &AtomicBool, total: Duration) {
    let mut waited = Duration::ZERO;
    while waited < total && !stop.load(Ordering::SeqCst) {
        std::thread::sleep(POLL_SLICE);
        waited += POLL_SLICE;
    }
}
