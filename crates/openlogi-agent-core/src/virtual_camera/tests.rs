//! Feed tests with fakes: time is passed in by hand and nothing touches a real
//! camera, pipe or file.

use std::collections::VecDeque;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use openlogi_camera_feed::Nv12Frame;
use openlogi_core::config::{
    CameraPlaceholder, ChosenCamera, ImageFit, PlaceholderFallback, VirtualCameraSettings,
};

use super::picture::{Bgra, decode_image, to_nv12};
use super::{CameraUser, FrameSink, FrameSource, ImageFiles, LiveCamera, Pace, VirtualCameraFeed};

/// What the fake camera source saw and did.
#[derive(Default)]
struct SourceLog {
    first: Option<String>,
    opened: Vec<String>,
    fail: bool,
    frames: VecDeque<Bgra>,
    dropped: usize,
}

struct FakeSource(Arc<Mutex<SourceLog>>);

impl FrameSource for FakeSource {
    fn first_camera(&self) -> Option<String> {
        self.0.lock().unwrap().first.clone()
    }

    fn open(&self, instance_id: &str) -> Result<Box<dyn LiveCamera>, String> {
        let mut log = self.0.lock().unwrap();
        log.opened.push(instance_id.to_owned());
        if log.fail {
            return Err("busy".to_owned());
        }
        Ok(Box::new(FakeCamera(Arc::clone(&self.0))))
    }
}

/// Hands out the queued frames and records its own drop.
struct FakeCamera(Arc<Mutex<SourceLog>>);

impl LiveCamera for FakeCamera {
    fn newest(&mut self) -> Option<Bgra> {
        self.0.lock().unwrap().frames.pop_front()
    }
}

impl Drop for FakeCamera {
    fn drop(&mut self) {
        self.0.lock().unwrap().dropped += 1;
    }
}

/// What the fake sink saw.
#[derive(Default)]
struct SinkLog {
    viewers: usize,
    sent: Vec<Nv12Frame>,
}

struct FakeSink(Arc<Mutex<SinkLog>>);

impl FrameSink for FakeSink {
    fn viewers(&self) -> usize {
        self.0.lock().unwrap().viewers
    }

    fn send(&self, frame: &Nv12Frame) {
        self.0.lock().unwrap().sent.push(frame.clone());
    }
}

/// The bytes every path reads, or nothing when `None`.
struct FakeFiles(Arc<Mutex<Option<Vec<u8>>>>);

impl ImageFiles for FakeFiles {
    fn read(&self, _path: &Path) -> Option<Vec<u8>> {
        self.0.lock().unwrap().clone()
    }
}

struct Rig {
    source: Arc<Mutex<SourceLog>>,
    sink: Arc<Mutex<SinkLog>>,
    files: Arc<Mutex<Option<Vec<u8>>>>,
    feed: VirtualCameraFeed,
}

fn rig() -> Rig {
    let source = Arc::new(Mutex::new(SourceLog::default()));
    let sink = Arc::new(Mutex::new(SinkLog::default()));
    let files = Arc::new(Mutex::new(None));
    let feed = VirtualCameraFeed::new(
        Arc::new(FakeSource(Arc::clone(&source))),
        Arc::new(FakeSink(Arc::clone(&sink))),
        Arc::new(FakeFiles(Arc::clone(&files))),
    );
    Rig {
        source,
        sink,
        files,
        feed,
    }
}

fn solid(width: u32, height: u32, bgr: [u8; 3]) -> Bgra {
    let [b, g, r] = bgr;
    Bgra {
        width,
        height,
        pixels: [b, g, r, 255].repeat(width as usize * height as usize),
    }
}

fn red_picture() -> Bgra {
    solid(1280, 720, [0, 0, 255])
}

/// A 2x2 red PNG.
fn png_bytes() -> Vec<u8> {
    let picture =
        image::RgbaImage::from_raw(2, 2, [255, 0, 0, 255].repeat(4)).expect("a 2x2 RGBA buffer");
    let mut encoded = Cursor::new(Vec::new());
    picture
        .write_to(&mut encoded, image::ImageFormat::Png)
        .expect("encodes a PNG");
    encoded.into_inner()
}

fn enabled() -> VirtualCameraSettings {
    VirtualCameraSettings {
        enabled: true,
        ..VirtualCameraSettings::default()
    }
}

fn enabled_with_camera(id: &str) -> VirtualCameraSettings {
    VirtualCameraSettings {
        source: Some(ChosenCamera {
            id: id.to_owned(),
            name: "Camera".to_owned(),
        }),
        ..enabled()
    }
}

fn set_viewers(rig: &Rig, viewers: usize) {
    rig.sink.lock().unwrap().viewers = viewers;
}

fn opened(rig: &Rig) -> Vec<String> {
    rig.source.lock().unwrap().opened.clone()
}

fn dropped(rig: &Rig) -> usize {
    rig.source.lock().unwrap().dropped
}

fn sent_count(rig: &Rig) -> usize {
    rig.sink.lock().unwrap().sent.len()
}

fn last_sent(rig: &Rig) -> Nv12Frame {
    rig.sink
        .lock()
        .unwrap()
        .sent
        .last()
        .cloned()
        .expect("a frame was sent")
}

fn push_frame(rig: &Rig, picture: Bgra) {
    rig.source.lock().unwrap().frames.push_back(picture);
}

#[test]
fn disabled_feed_opens_nothing() {
    let rig = rig();
    rig.feed.configure(VirtualCameraSettings::default());
    rig.source.lock().unwrap().first = Some("cam-1".to_owned());
    set_viewers(&rig, 1);
    assert_eq!(rig.feed.tick(Instant::now()), Pace::Idle);
    assert!(opened(&rig).is_empty());
    assert_eq!(sent_count(&rig), 0);
}

#[test]
fn feed_without_viewers_opens_nothing() {
    let rig = rig();
    rig.feed.configure(enabled());
    rig.source.lock().unwrap().first = Some("cam-1".to_owned());
    assert_eq!(rig.feed.tick(Instant::now()), Pace::Idle);
    assert!(opened(&rig).is_empty());
    assert_eq!(sent_count(&rig), 0);
}

#[test]
fn a_viewer_opens_the_camera_and_gets_frames() {
    let rig = rig();
    rig.feed.configure(enabled());
    rig.source.lock().unwrap().first = Some("cam-1".to_owned());
    set_viewers(&rig, 1);
    push_frame(&rig, red_picture());
    assert_eq!(rig.feed.tick(Instant::now()), Pace::Live);
    assert_eq!(opened(&rig), vec!["cam-1".to_owned()]);
    assert_eq!(last_sent(&rig), to_nv12(&red_picture(), ImageFit::Fill));
}

#[test]
fn a_viewer_leaving_drops_the_camera_and_forgets_the_last_frame() {
    let rig = rig();
    rig.feed.configure(enabled());
    rig.source.lock().unwrap().first = Some("cam-1".to_owned());
    set_viewers(&rig, 1);
    let start = Instant::now();
    push_frame(&rig, red_picture());
    rig.feed.tick(start);

    set_viewers(&rig, 0);
    assert_eq!(rig.feed.tick(start), Pace::Idle);
    assert_eq!(dropped(&rig), 1);

    set_viewers(&rig, 1);
    rig.feed.hold();
    rig.feed.tick(start);
    assert_eq!(last_sent(&rig), Nv12Frame::black());
}

#[test]
fn hold_drops_the_camera_before_returning_and_the_next_tick_sends_the_last_frame() {
    let rig = rig();
    rig.feed.configure(enabled());
    rig.source.lock().unwrap().first = Some("cam-1".to_owned());
    set_viewers(&rig, 1);
    let start = Instant::now();
    push_frame(&rig, red_picture());
    rig.feed.tick(start);
    let before = sent_count(&rig);

    rig.feed.hold();
    assert_eq!(dropped(&rig), 1);

    rig.feed.tick(start);
    assert_eq!(sent_count(&rig), before + 1);
    assert_eq!(last_sent(&rig), to_nv12(&red_picture(), ImageFit::Fill));
}

#[test]
fn with_no_last_frame_the_black_fallback_applies() {
    let rig = rig();
    rig.feed.configure(enabled());
    set_viewers(&rig, 1);
    rig.feed.tick(Instant::now());
    assert_eq!(last_sent(&rig), Nv12Frame::black());
}

#[test]
fn image_fallback_shows_the_chosen_picture_when_there_is_no_last_frame() {
    let rig = rig();
    let mut settings = enabled();
    settings.fallback = PlaceholderFallback::Image;
    settings.image = Some(PathBuf::from("pause.png"));
    rig.feed.configure(settings);
    *rig.files.lock().unwrap() = Some(png_bytes());
    set_viewers(&rig, 1);
    rig.feed.tick(Instant::now());
    let picture = decode_image(&png_bytes()).expect("decodes");
    assert_eq!(last_sent(&rig), to_nv12(&picture, ImageFit::Fill));
}

#[test]
fn black_placeholder_ignores_the_last_frame() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    set_viewers(&rig, 1);
    let start = Instant::now();
    push_frame(&rig, red_picture());
    rig.feed.tick(start);

    let mut settings = enabled_with_camera("cam-1");
    settings.placeholder = CameraPlaceholder::Black;
    rig.feed.configure(settings);
    rig.feed.hold();
    rig.feed.tick(start);
    assert_eq!(last_sent(&rig), Nv12Frame::black());
}

#[test]
fn image_placeholder_shows_the_chosen_picture() {
    let rig = rig();
    let mut settings = enabled();
    settings.placeholder = CameraPlaceholder::Image;
    settings.image = Some(PathBuf::from("pause.png"));
    rig.feed.configure(settings);
    *rig.files.lock().unwrap() = Some(png_bytes());
    set_viewers(&rig, 1);
    rig.feed.tick(Instant::now());
    let picture = decode_image(&png_bytes()).expect("decodes");
    assert_eq!(last_sent(&rig), to_nv12(&picture, ImageFit::Fill));
}

#[test]
fn a_missing_image_is_black() {
    let rig = rig();
    let mut settings = enabled();
    settings.placeholder = CameraPlaceholder::Image;
    settings.image = Some(PathBuf::from("gone.png"));
    rig.feed.configure(settings);
    set_viewers(&rig, 1);
    rig.feed.tick(Instant::now());
    assert_eq!(last_sent(&rig), Nv12Frame::black());
}

#[test]
fn placeholder_is_resent_after_500_ms_but_not_at_100_ms() {
    let rig = rig();
    rig.feed.configure(enabled());
    set_viewers(&rig, 1);
    let start = Instant::now();
    rig.feed.tick(start);
    assert_eq!(sent_count(&rig), 1);

    rig.feed.tick(start + Duration::from_millis(100));
    assert_eq!(sent_count(&rig), 1);

    rig.feed.tick(start + Duration::from_millis(500));
    assert_eq!(sent_count(&rig), 2);
}

#[test]
fn a_failed_open_is_retried_only_after_two_seconds() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    rig.source.lock().unwrap().fail = true;
    set_viewers(&rig, 1);
    let start = Instant::now();
    rig.feed.tick(start);
    assert_eq!(opened(&rig).len(), 1);

    rig.feed.tick(start + Duration::from_secs(1));
    assert_eq!(opened(&rig).len(), 1);

    rig.feed.tick(start + Duration::from_secs(2));
    assert_eq!(opened(&rig).len(), 2);
}

#[test]
fn resume_reopens_the_camera_on_the_next_tick() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    set_viewers(&rig, 1);
    let start = Instant::now();
    rig.feed.hold();
    rig.feed.tick(start);
    assert!(opened(&rig).is_empty());

    rig.feed.resume();
    rig.feed.tick(start);
    assert_eq!(opened(&rig), vec!["cam-1".to_owned()]);
}

#[test]
fn changing_the_source_reopens_the_camera() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    set_viewers(&rig, 1);
    let start = Instant::now();
    rig.feed.tick(start);
    assert_eq!(opened(&rig), vec!["cam-1".to_owned()]);

    rig.feed.configure(enabled_with_camera("cam-2"));
    rig.feed.tick(start);
    assert_eq!(dropped(&rig), 1);
    assert_eq!(opened(&rig), vec!["cam-1".to_owned(), "cam-2".to_owned()]);
}

#[test]
fn configure_only_takes_effect_on_the_next_tick() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    set_viewers(&rig, 1);
    assert!(opened(&rig).is_empty());
    rig.feed.tick(Instant::now());
    assert_eq!(opened(&rig), vec!["cam-1".to_owned()]);
}

#[test]
fn two_configures_before_a_tick_apply_only_the_last() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    rig.feed.configure(enabled_with_camera("cam-2"));
    set_viewers(&rig, 1);
    rig.feed.tick(Instant::now());
    assert_eq!(opened(&rig), vec!["cam-2".to_owned()]);
}

#[test]
fn a_camera_quiet_for_under_three_seconds_stays_open() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    set_viewers(&rig, 1);
    let start = Instant::now();
    push_frame(&rig, red_picture());
    rig.feed.tick(start);
    rig.feed.tick(start + Duration::from_millis(2900));
    assert_eq!(dropped(&rig), 0);
    assert_eq!(opened(&rig).len(), 1);
}

#[test]
fn a_camera_quiet_for_three_seconds_is_dropped_and_the_placeholder_goes_out() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    set_viewers(&rig, 1);
    let start = Instant::now();
    push_frame(&rig, red_picture());
    rig.feed.tick(start);
    let before = sent_count(&rig);

    rig.feed.tick(start + Duration::from_secs(3));
    assert_eq!(dropped(&rig), 1);
    assert_eq!(sent_count(&rig), before + 1);
    assert_eq!(last_sent(&rig), to_nv12(&red_picture(), ImageFit::Fill));
}

#[test]
fn a_dropped_stale_camera_is_reopened_once_the_retry_time_has_passed() {
    let rig = rig();
    rig.feed.configure(enabled_with_camera("cam-1"));
    set_viewers(&rig, 1);
    let start = Instant::now();
    push_frame(&rig, red_picture());
    rig.feed.tick(start);
    rig.feed.tick(start + Duration::from_secs(3));
    assert_eq!(dropped(&rig), 1);

    rig.feed.tick(start + Duration::from_millis(4900));
    assert_eq!(opened(&rig).len(), 1);

    rig.feed.tick(start + Duration::from_secs(5));
    assert_eq!(opened(&rig).len(), 2);
}

#[test]
fn the_feed_is_a_camera_user() {
    let rig = rig();
    let user: &dyn CameraUser = &rig.feed;
    user.hold();
    user.resume();
    assert_eq!(dropped(&rig), 0);
}
