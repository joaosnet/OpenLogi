//! The Windows side of the camera feed: the live camera it reads, the image
//! files it shows, and the named pipe that carries frames to the virtual camera.
#![expect(
    unsafe_code,
    reason = "the named pipe, its security descriptor and the camera handles are Win32 calls"
)]

use std::ffi::c_void;
use std::io;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};

use openlogi_agent_core::virtual_camera::picture::Bgra;
use openlogi_agent_core::virtual_camera::{FrameSink, FrameSource, ImageFiles, LiveCamera};
use openlogi_camera::CameraStream;
use openlogi_camera_feed::{FRAME_BYTES, HEADER_BYTES, Header, Nv12Frame, PIPE_NAME};
use openlogi_hook::{CameraConnection, system_cameras};
use tracing::warn;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};

/// Who may open the pipe: the owner (the agent's user), the local service
/// account and the local system. Creating a further instance of an existing pipe
/// checks the owner's ACE for FILE_CREATE_PIPE_INSTANCE (`0x4`) together with the
/// access the server asks for on its handle (for `PIPE_ACCESS_OUTBOUND`, write
/// and SYNCHRONIZE). With only `0x4` the second `CreateNamedPipeW` failed with
/// ERROR_ACCESS_DENIED for the owner. `FW` (FILE_GENERIC_WRITE) carries both
/// rights and no read-data right, so the owner cannot read the camera; `GA`
/// would let any program running as the same user read it.
const PIPE_SDDL: &str = "D:P(A;;FW;;;OW)(A;;GR;;;LS)(A;;GR;;;SY)";
/// Pipe instances, one thread each; a fifth viewer waits until one leaves.
const MAX_VIEWERS: u32 = 4;
/// Largest single `WriteFile` call, so a frame goes out in a few pieces.
const WRITE_CHUNK: usize = 1 << 20;
/// Pause before listening again after `ConnectNamedPipe` fails.
const RECONNECT_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);
/// Image files larger than this are refused rather than read into memory.
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

/// The first camera in the system that is connected, found from the hook's
/// device list. The live camera it opens is the one the switch knows by id.
pub(crate) struct SystemFrameSource;

impl FrameSource for SystemFrameSource {
    fn first_camera(&self) -> Option<String> {
        system_cameras()
            .into_iter()
            .find(|camera| matches!(camera.connection, CameraConnection::Connected { .. }))
            .map(|camera| camera.id)
    }

    fn open(&self, id: &str) -> Result<Box<dyn LiveCamera>, String> {
        let capture_id = super::capture_id_for_instance(id);
        let stream = openlogi_camera::start_stream(&capture_id, None)
            .map_err(|error| format!("{error:?}"))?;
        Ok(Box::new(SystemLiveCamera { stream, seen: 0 }))
    }
}

/// A camera stream turned into the newest-frame reader the feed asks for.
struct SystemLiveCamera {
    stream: CameraStream,
    /// The frame generation last returned, so an unchanged frame is not sent again.
    seen: u64,
}

impl LiveCamera for SystemLiveCamera {
    fn newest(&mut self) -> Option<Bgra> {
        let generation = self.stream.frame_generation();
        if generation == self.seen {
            return None;
        }
        let frame = self.stream.latest_frame()?;
        self.seen = generation;
        Bgra::new(frame.width, frame.height, frame.bgra.clone())
    }
}

/// Reads the image files the virtual camera shows, refusing oversized ones.
pub(crate) struct FileImages;

impl ImageFiles for FileImages {
    fn read(&self, path: &Path) -> Option<Vec<u8>> {
        let size = std::fs::metadata(path).ok()?.len();
        if size > MAX_IMAGE_BYTES {
            warn!(
                size,
                "the virtual camera picture is too large and is not used"
            );
            return None;
        }
        std::fs::read(path).ok()
    }
}

/// A pipe handle that one thread owns and closes.
struct Pipe(HANDLE);

// SAFETY: a pipe instance is only used by the one thread it is moved to; the
// handle is not shared, and the kernel accepts calls on it from any thread.
unsafe impl Send for Pipe {}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateNamedPipeW and is closed exactly once,
        // here; nothing else keeps a copy of it.
        unsafe { CloseHandle(self.0) };
    }
}

/// The security descriptor the pipe is created with, freed when dropped.
struct Descriptor(*mut c_void);

impl Descriptor {
    fn from_sddl(sddl: &[u16]) -> io::Result<Self> {
        let mut pointer: *mut c_void = null_mut();
        // SAFETY: `sddl` is NUL-terminated UTF-16 and outlives the call; `pointer` is
        // a valid out pointer; the size out pointer may be null.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &raw mut pointer,
                null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(pointer))
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the pointer was allocated by ConvertStringSecurityDescriptor...W
        // with LocalAlloc and is freed once, here.
        unsafe { LocalFree(self.0) };
    }
}

/// One frame ready for one viewer: the packet is a header followed by the frame.
#[derive(Default)]
struct Slot {
    next: Mutex<Option<Arc<Vec<u8>>>>,
    ready: Condvar,
}

impl Slot {
    /// Replace whatever the viewer has not taken yet: only the newest frame counts.
    fn put(&self, packet: Arc<Vec<u8>>) {
        *self.next.lock().unwrap_or_else(PoisonError::into_inner) = Some(packet);
        self.ready.notify_one();
    }

    /// Wait for the next packet and take it.
    fn wait(&self) -> Arc<Vec<u8>> {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(packet) = next.take() {
                return packet;
            }
            next = self
                .ready
                .wait(next)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

#[derive(Default)]
struct State {
    /// Viewers currently connected.
    slots: Vec<Arc<Slot>>,
    /// The packet sent last, given straight to a viewer who connects later.
    last: Option<Arc<Vec<u8>>>,
    /// The sequence number the next frame carries.
    sequence: u64,
}

/// The viewers and the frames sent to them, shared by the sink and the pipe threads.
#[derive(Default)]
struct Registry {
    state: Mutex<State>,
}

impl Registry {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn viewers(&self) -> usize {
        self.lock().slots.len()
    }

    fn register(&self, slot: &Arc<Slot>) {
        let mut state = self.lock();
        if let Some(last) = &state.last {
            slot.put(Arc::clone(last));
        }
        state.slots.push(Arc::clone(slot));
    }

    fn unregister(&self, slot: &Arc<Slot>) {
        let mut state = self.lock();
        state.slots.retain(|other| !Arc::ptr_eq(other, slot));
        if state.slots.is_empty() {
            state.last = None;
        }
    }

    /// Build the packet for `frame` and give it to every viewer.
    fn publish(&self, frame: &Nv12Frame) {
        let mut state = self.lock();
        let header = Header {
            sequence: state.sequence,
        }
        .encode();
        state.sequence = state.sequence.wrapping_add(1);
        let mut packet = Vec::with_capacity(HEADER_BYTES + FRAME_BYTES);
        packet.extend_from_slice(&header);
        packet.extend_from_slice(frame.as_bytes());
        let packet = Arc::new(packet);
        for slot in &state.slots {
            slot.put(Arc::clone(&packet));
        }
        state.last = Some(packet);
    }
}

/// The virtual camera's pipe server: it sends every frame to each viewer.
///
/// Nothing is created until the first call to `viewers`, so building the sink
/// has no effect on the system.
pub(crate) struct PipeSink {
    registry: Arc<Registry>,
    started: Once,
}

impl PipeSink {
    /// A sink whose pipe is created on first use.
    pub(crate) fn new() -> Self {
        Self {
            registry: Arc::new(Registry::default()),
            started: Once::new(),
        }
    }
}

/// Create the pipe instances and a thread for each one. When the pipe cannot be
/// created (the name is taken, for instance), this logs one warning and the sink
/// keeps no viewers.
fn start_pipes(registry: &Arc<Registry>) {
    match create_instances(PIPE_NAME) {
        Ok(pipes) => {
            for pipe in pipes {
                let registry = Arc::clone(registry);
                let spawned = std::thread::Builder::new()
                    .name("openlogi-camera-pipe".to_owned())
                    .spawn(move || serve(&registry, &pipe));
                if let Err(error) = spawned {
                    warn!(%error, "could not start a virtual camera pipe thread");
                }
            }
        }
        Err(error) => {
            warn!(%error, "the virtual camera pipe could not be created; no camera will show");
        }
    }
}

impl FrameSink for PipeSink {
    fn viewers(&self) -> usize {
        self.started.call_once(|| start_pipes(&self.registry));
        self.registry.viewers()
    }

    fn send(&self, frame: &Nv12Frame) {
        self.registry.publish(frame);
    }
}

/// Create the first pipe instance (which must be the first one of this name),
/// then the rest. A failure on the first is an error; on a later one, the
/// instances made so far are kept.
fn create_instances(pipe_name: &str) -> io::Result<Vec<Pipe>> {
    let name: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    let sddl: Vec<u16> = PIPE_SDDL.encode_utf16().chain(std::iter::once(0)).collect();
    let descriptor = Descriptor::from_sddl(&sddl)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let mut pipes = vec![create_instance(&name, &attributes, true)?];
    for _ in 1..MAX_VIEWERS {
        match create_instance(&name, &attributes, false) {
            Ok(pipe) => pipes.push(pipe),
            Err(error) => {
                warn!(%error, "only some virtual camera pipe instances could be created");
                break;
            }
        }
    }
    Ok(pipes)
}

fn create_instance(
    name: &[u16],
    attributes: &SECURITY_ATTRIBUTES,
    first: bool,
) -> io::Result<Pipe> {
    let mut mode = PIPE_ACCESS_OUTBOUND;
    if first {
        mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let out_buffer = u32::try_from(2 * FRAME_BYTES).unwrap_or(u32::MAX);
    // SAFETY: `name` is NUL-terminated UTF-16 and lives for the call; `attributes`
    // and the descriptor it points at are alive for the call; the buffer sizes
    // are plain numbers.
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            mode,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_VIEWERS,
            out_buffer,
            0,
            0,
            attributes,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(Pipe(handle))
    }
}

/// Serve one pipe instance forever: wait for a viewer, send it frames until a
/// write fails, then disconnect and wait for the next one.
fn serve(registry: &Registry, pipe: &Pipe) {
    loop {
        // SAFETY: `pipe.0` is a pipe instance this thread owns; a null OVERLAPPED
        // makes the call wait synchronously.
        let connected = unsafe { ConnectNamedPipe(pipe.0, null_mut()) };
        let already =
            io::Error::last_os_error().raw_os_error() == i32::try_from(ERROR_PIPE_CONNECTED).ok();
        if connected == 0 && !already {
            // SAFETY: as above; disconnecting a handle that failed to connect is harmless.
            unsafe { DisconnectNamedPipe(pipe.0) };
            std::thread::sleep(RECONNECT_PAUSE);
            continue;
        }
        let slot = Arc::new(Slot::default());
        registry.register(&slot);
        loop {
            let packet = slot.wait();
            if !write_all(pipe.0, &packet) {
                break;
            }
        }
        registry.unregister(&slot);
        // SAFETY: as above; this viewer has left, so the instance is disconnected
        // and made ready for the next one.
        unsafe { DisconnectNamedPipe(pipe.0) };
    }
}

/// Write all of `bytes` to the pipe; false once a write fails or writes nothing.
fn write_all(pipe: HANDLE, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        let chunk = &bytes[..bytes.len().min(WRITE_CHUNK)];
        let Ok(length) = u32::try_from(chunk.len()) else {
            return false;
        };
        let mut written: u32 = 0;
        // SAFETY: `chunk` is valid for `length` bytes for the duration of the call,
        // `written` is a valid out pointer, and no OVERLAPPED is given, so the write is
        // synchronous on a pipe this thread owns.
        let ok = unsafe { WriteFile(pipe, chunk.as_ptr(), length, &raw mut written, null_mut()) };
        if ok == 0 || written == 0 {
            return false;
        }
        bytes = &bytes[written as usize..];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GENERIC_READ};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};

    /// A pipe name no other process uses, so the real pipe name is never touched.
    fn test_pipe_name(suffix: &str) -> String {
        format!(
            r"\\.\pipe\openlogi-camera-feed-test-{}-{suffix}",
            std::process::id()
        )
    }

    #[test]
    fn all_viewer_instances_are_created_with_the_real_sddl() {
        let pipes = create_instances(&test_pipe_name("instances")).expect("the first instance");
        assert_eq!(pipes.len(), MAX_VIEWERS as usize);
    }

    #[test]
    fn a_same_user_client_cannot_open_the_pipe_for_reading() {
        let name = test_pipe_name("privacy");
        let _pipes = create_instances(&name).expect("the first instance");
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated UTF-16 and lives for the call; no security
        // attributes or template handle are given.
        let client = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                0,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if client != INVALID_HANDLE_VALUE {
            // SAFETY: `client` was just returned by CreateFileW and is closed once, here.
            unsafe { CloseHandle(client) };
            panic!("a same-user client opened the pipe for reading");
        }
        let denied = i32::try_from(ERROR_ACCESS_DENIED).ok();
        assert_eq!(io::Error::last_os_error().raw_os_error(), denied);
    }

    fn packet_sequence(packet: &[u8]) -> u64 {
        let header: [u8; HEADER_BYTES] = packet[..HEADER_BYTES].try_into().expect("a whole header");
        Header::decode(&header).expect("a valid header").sequence
    }

    #[test]
    fn a_viewer_gets_the_newest_frame_and_the_sequence_counts_up() {
        let registry = Registry::default();
        let slot = Arc::new(Slot::default());
        registry.register(&slot);
        registry.publish(&Nv12Frame::black());
        registry.publish(&Nv12Frame::black());
        assert_eq!(packet_sequence(&slot.wait()), 1);
    }

    #[test]
    fn a_viewer_who_connects_late_gets_the_last_frame_first() {
        let registry = Registry::default();
        registry.publish(&Nv12Frame::black());
        let slot = Arc::new(Slot::default());
        registry.register(&slot);
        assert_eq!(registry.viewers(), 1);
        assert_eq!(packet_sequence(&slot.wait()), 0);
    }

    #[test]
    fn a_viewer_who_leaves_is_no_longer_counted() {
        let registry = Registry::default();
        let slot = Arc::new(Slot::default());
        registry.register(&slot);
        registry.unregister(&slot);
        assert_eq!(registry.viewers(), 0);
    }

    #[test]
    fn a_viewer_who_connects_after_the_last_one_left_gets_no_old_frame() {
        let registry = Registry::default();
        let first = Arc::new(Slot::default());
        registry.register(&first);
        registry.publish(&Nv12Frame::black());
        registry.unregister(&first);

        let second = Arc::new(Slot::default());
        registry.register(&second);
        assert!(second.next.lock().expect("not poisoned").is_none());
    }

    #[test]
    fn a_packet_is_a_header_then_the_frame() {
        let registry = Registry::default();
        let slot = Arc::new(Slot::default());
        registry.register(&slot);
        registry.publish(&Nv12Frame::black());
        assert_eq!(slot.wait().len(), HEADER_BYTES + FRAME_BYTES);
    }
}
