//! The virtual camera feed: while an app is viewing the OpenLogi Camera, the
//! real camera's pictures (or a placeholder while the real camera is off) are
//! handed to a sink.
//!
//! The service is platform-free. The real camera, the pipe, and the image files
//! sit behind traits; the Windows implementations live in the agent crate.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use openlogi_camera_feed::Nv12Frame;
use openlogi_core::config::{ChosenCamera, ImageFit, VirtualCameraSettings};

use crate::cameras::CameraUser;

pub mod picture;

use picture::{Bgra, decode_image, placeholder, to_nv12};

/// How long a failed open waits before the next attempt.
const RETRY_AFTER: Duration = Duration::from_secs(2);
/// The longest a placeholder goes without being sent again.
const PLACEHOLDER_EVERY: Duration = Duration::from_millis(500);
/// How long an open camera may go without a picture before it is dropped. A
/// camera that stops cannot say so itself.
const STALE_AFTER: Duration = Duration::from_secs(3);

/// Opens the real camera.
pub trait FrameSource: Send + Sync {
    /// Instance id of the first physical camera, if any.
    fn first_camera(&self) -> Option<String>;
    /// Opens the camera with this instance id.
    ///
    /// # Errors
    ///
    /// A message when the camera cannot be opened.
    fn open(&self, instance_id: &str) -> Result<Box<dyn LiveCamera>, String>;
}

/// An open camera. Dropping it releases the device before `drop` returns.
pub trait LiveCamera: Send {
    /// A frame newer than the last one handed out, if one arrived.
    fn newest(&mut self) -> Option<Bgra>;
}

/// Where frames go.
pub trait FrameSink: Send + Sync {
    /// How many apps are currently viewing the camera.
    fn viewers(&self) -> usize;
    /// Hands one frame to every viewer.
    fn send(&self, frame: &Nv12Frame);
}

/// Reads the chosen placeholder image.
pub trait ImageFiles: Send + Sync {
    /// The file's bytes, or `None` when it cannot be read.
    fn read(&self, path: &Path) -> Option<Vec<u8>>;
}

/// Opens nothing. The idle default.
#[derive(Debug, Default)]
pub struct NoFrameSource;

impl FrameSource for NoFrameSource {
    fn first_camera(&self) -> Option<String> {
        None
    }

    fn open(&self, _instance_id: &str) -> Result<Box<dyn LiveCamera>, String> {
        Err("no camera source is installed".to_owned())
    }
}

/// Has no viewers and sends nothing. The idle default.
#[derive(Debug, Default)]
pub struct NoFrameSink;

impl FrameSink for NoFrameSink {
    fn viewers(&self) -> usize {
        0
    }

    fn send(&self, _frame: &Nv12Frame) {}
}

/// Reads no files. The idle default.
#[derive(Debug, Default)]
pub struct NoImageFiles;

impl ImageFiles for NoImageFiles {
    fn read(&self, _path: &Path) -> Option<Vec<u8>> {
        None
    }
}

/// How soon the feed wants its next tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Nothing is viewing: the caller waits about 250 ms.
    Idle,
    /// Frames are flowing: the caller waits about 33 ms.
    Live,
}

/// A frame that was sent, and when.
struct Sent {
    frame: Nv12Frame,
    at: Instant,
}

/// Everything the feed remembers between ticks.
#[derive(Default)]
struct State {
    settings: VirtualCameraSettings,
    camera: Option<Box<dyn LiveCamera>>,
    held: bool,
    /// `None` means an open may happen right away.
    retry_at: Option<Instant>,
    /// The last picture the real camera gave. Forgotten when nobody views.
    last: Option<Nv12Frame>,
    /// When the open camera last gave a picture, or when it opened.
    last_picture: Option<Instant>,
    sent: Option<Sent>,
    /// The chosen image, decoded and converted once.
    image: Option<Nv12Frame>,
    image_retry_at: Option<Instant>,
}

/// The virtual camera's feed service.
pub struct VirtualCameraFeed {
    source: Arc<dyn FrameSource>,
    sink: Arc<dyn FrameSink>,
    files: Arc<dyn ImageFiles>,
    /// Settings handed over by `configure`, applied by the next `tick`. Kept apart
    /// from `state` so `configure` never waits for a tick that is opening a camera.
    pending: Mutex<Option<VirtualCameraSettings>>,
    state: Mutex<State>,
}

impl VirtualCameraFeed {
    /// A feed that is off until configured and until someone views it.
    #[must_use]
    pub fn new(
        source: Arc<dyn FrameSource>,
        sink: Arc<dyn FrameSink>,
        files: Arc<dyn ImageFiles>,
    ) -> Self {
        Self {
            source,
            sink,
            files,
            pending: Mutex::new(None),
            state: Mutex::new(State::default()),
        }
    }

    /// Replaces the settings. Only stores them: the next `tick` applies them, so a
    /// new camera or image takes effect then. If several calls come before a
    /// tick, only the last one counts.
    pub fn configure(&self, settings: VirtualCameraSettings) {
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(settings);
    }

    /// Whether the settings last handed over turn the virtual camera on. A setting
    /// still waiting for a tick counts, so this matches the last `configure`.
    #[must_use]
    pub fn enabled(&self) -> bool {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|settings| settings.enabled);
        pending.unwrap_or_else(|| self.lock().settings.enabled)
    }

    /// Advances the feed at `now` and says how soon the next tick is wanted.
    pub fn tick(&self, now: Instant) -> Pace {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut state = self.lock();
        if let Some(settings) = pending {
            apply_settings(&mut state, settings);
        }
        if !state.settings.enabled || self.sink.viewers() == 0 {
            state.camera = None;
            state.last = None;
            state.sent = None;
            return Pace::Idle;
        }
        if !state.held && state.camera.is_none() && retry_due(state.retry_at, now) {
            self.open_camera(&mut state, now);
        }
        if state.camera.is_some() && self.relay_picture(&mut state, now) {
            return Pace::Live;
        }
        self.load_image(&mut state, now);
        let frame = placeholder(&state.settings, state.last.as_ref(), state.image.as_ref());
        let due = state.sent.as_ref().is_none_or(|sent| {
            sent.frame != frame || now.duration_since(sent.at) >= PLACEHOLDER_EVERY
        });
        if due {
            self.send(&mut state, frame, now);
        }
        Pace::Live
    }

    /// Opens the configured camera, or the first one when none is chosen. A
    /// failure, or no camera at all, waits before the next attempt.
    fn open_camera(&self, state: &mut State, now: Instant) {
        let id = match &state.settings.source {
            Some(ChosenCamera { id, .. }) => Some(id.clone()),
            None => self.source.first_camera(),
        };
        let opened = id.and_then(|id| self.source.open(&id).ok());
        match opened {
            Some(camera) => {
                state.camera = Some(camera);
                state.last_picture = Some(now);
                state.retry_at = None;
            }
            None => state.retry_at = Some(now + RETRY_AFTER),
        }
    }

    /// Sends the newest picture of the open camera. Returns `false` when the
    /// camera has been quiet for `STALE_AFTER` and was dropped, so the caller
    /// goes on to the placeholder in the same tick.
    fn relay_picture(&self, state: &mut State, now: Instant) -> bool {
        let picture = state.camera.as_mut().and_then(|camera| camera.newest());
        if let Some(picture) = picture {
            state.last_picture = Some(now);
            let frame = to_nv12(&picture, ImageFit::Fill);
            state.last = Some(frame.clone());
            self.send(state, frame, now);
            return true;
        }
        let quiet_since = state.last_picture.unwrap_or(now);
        if now.saturating_duration_since(quiet_since) < STALE_AFTER {
            return true;
        }
        state.camera = None;
        state.last_picture = None;
        state.retry_at = Some(now + RETRY_AFTER);
        false
    }

    /// Decodes the chosen image once. A failed read or decode waits before the
    /// next attempt.
    fn load_image(&self, state: &mut State, now: Instant) {
        if state.image.is_some() || !retry_due(state.image_retry_at, now) {
            return;
        }
        let Some(path) = state.settings.image.clone() else {
            return;
        };
        let decoded = self
            .files
            .read(&path)
            .and_then(|bytes| decode_image(&bytes));
        match decoded {
            Some(picture) => {
                state.image = Some(to_nv12(&picture, state.settings.fit));
                state.image_retry_at = None;
            }
            None => state.image_retry_at = Some(now + RETRY_AFTER),
        }
    }

    fn send(&self, state: &mut State, frame: Nv12Frame, now: Instant) {
        self.sink.send(&frame);
        state.sent = Some(Sent { frame, at: now });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CameraUser for VirtualCameraFeed {
    /// May wait for a camera open that is in flight, since it runs on the
    /// blocking press path.
    fn hold(&self) {
        let mut state = self.lock();
        state.held = true;
        state.camera = None;
        // The placeholder goes out on the next tick, even if it matches what
        // was sent last.
        state.sent = None;
    }

    fn resume(&self) {
        let mut state = self.lock();
        state.held = false;
        state.retry_at = None;
    }
}

/// Applies new settings: a new camera drops the open one, and a new image or
/// fit forgets the decoded picture.
fn apply_settings(state: &mut State, settings: VirtualCameraSettings) {
    if state.settings.source != settings.source {
        state.camera = None;
        state.last_picture = None;
        state.retry_at = None;
    }
    if state.settings.image != settings.image || state.settings.fit != settings.fit {
        state.image = None;
        state.image_retry_at = None;
    }
    state.settings = settings;
}

/// Whether an attempt scheduled for `retry_at` may run at `now`.
fn retry_due(retry_at: Option<Instant>, now: Instant) -> bool {
    retry_at.is_none_or(|at| now >= at)
}

#[cfg(test)]
mod tests;
