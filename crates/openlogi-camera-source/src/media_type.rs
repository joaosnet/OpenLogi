//! Builds the NV12 media type, its stream descriptor, and the sensor profile collection.

#![expect(
    unsafe_code,
    reason = "calls Media Foundation constructors and setters"
)]

use windows::Win32::Media::KernelStreaming::KSCAMERAPROFILE_Legacy;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSensorProfileCollection, IMFStreamDescriptor, MF_MT_ALL_SAMPLES_INDEPENDENT,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MFCreateMediaType, MFCreateSensorProfile,
    MFCreateSensorProfileCollection, MFCreateStreamDescriptor, MFMediaType_Video,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows::core::{PCWSTR, Result, w};

use openlogi_camera_feed::{FRAMES_PER_SECOND, HEIGHT, WIDTH};

/// Packs two 32-bit values into the `(high << 32) | low` form MF uses for ratios and sizes.
fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

/// Creates the single NV12 1280x720 30 fps media type.
///
/// # Errors
///
/// Returns the Media Foundation error when the type cannot be created or set.
pub(crate) fn nv12_media_type() -> Result<IMFMediaType> {
    // SAFETY: all keys are static GUIDs and all values are plain values or static GUIDs.
    unsafe {
        let media_type = MFCreateMediaType()?;
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack(WIDTH, HEIGHT))?;
        media_type.SetUINT64(&MF_MT_FRAME_RATE, pack(FRAMES_PER_SECOND, 1))?;
        media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        media_type.SetUINT32(
            &MF_MT_INTERLACE_MODE,
            MFVideoInterlace_Progressive.0.cast_unsigned(),
        )?;
        media_type.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        Ok(media_type)
    }
}

/// Creates the stream descriptor that carries [`nv12_media_type`] as its only type,
/// with that type set as the current type of its handler.
///
/// # Errors
///
/// Returns the Media Foundation error when the descriptor cannot be created or its
/// current type cannot be set.
pub(crate) fn nv12_stream_descriptor() -> Result<IMFStreamDescriptor> {
    let media_type = nv12_media_type()?;
    // SAFETY: the identifier is 0 and the single type is a valid, owned media type.
    let descriptor = unsafe { MFCreateStreamDescriptor(0, &[Some(media_type.clone())])? };
    // SAFETY: the descriptor was just created and owns a type handler; the type is valid.
    unsafe {
        descriptor
            .GetMediaTypeHandler()?
            .SetCurrentMediaType(&media_type)?;
    }
    Ok(descriptor)
}

/// Creates the sensor profile collection that tells consumers the legacy camera profile
/// for stream 0 is 30 fps or less at any resolution.
///
/// # Errors
///
/// Returns the Media Foundation error when the collection cannot be built.
pub(crate) fn sensor_profiles() -> Result<IMFSensorProfileCollection> {
    // SAFETY: the profile GUID is a static constant and the constraint string is null,
    // with the filter attached afterwards through AddProfileFilter.
    unsafe {
        let collection = MFCreateSensorProfileCollection()?;
        let profile = MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, PCWSTR::null())?;
        profile.AddProfileFilter(0, w!("((RES==;FRT<=30,1;SUT==))"))?;
        collection.AddProfile(&profile)?;
        Ok(collection)
    }
}
