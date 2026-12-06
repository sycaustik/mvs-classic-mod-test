//! UE5 `UAnimSequence` cooked animation parser (`SerializeCompressedData3` + `FUECompressedAnimData`), producing a
//! decoded bone track stream and compressed curve stream ready for MVS Classic `MVA3` encoding.

use crate::assets::bulk::{StripFlags, read_bulk_data, read_fname, resolve_bulk_bytes_in_pkg};
use crate::container::IoStoreSet;
use crate::props::{PropContext, UeValue, read_export_object};
use crate::toc::Reader;
use crate::{IoStoreError, Result};

/// `AnimationKeyFormat` names matching `mvs-uasset`'s `anim_codec`.
const KEY_FORMATS: [&str; 3] = ["AKF_ConstantKeyLerp", "AKF_VariableKeyLerp", "AKF_PerTrackCompression"];
/// `AnimationCompressionFormat` names matching `mvs-uasset`'s `anim_codec`.
const COMPRESSION_FORMATS: [&str; 7] = [
    "ACF_None",
    "ACF_Float96NoW",
    "ACF_Fixed48NoW",
    "ACF_IntervalFixed32NoW",
    "ACF_Fixed32NoW",
    "ACF_Float32NoW",
    "ACF_Identity",
];

/// Decoded `FUECompressedAnimData` section of a UE5 `UAnimSequence`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UeCompressedAnimData {
    pub compressed_number_of_frames: i32,
    pub key_encoding_format: &'static str,
    pub translation_compression_format: &'static str,
    pub rotation_compression_format: &'static str,
    pub scale_compression_format: &'static str,
    pub compressed_track_offsets: Vec<i32>,
    pub compressed_scale_offsets: Vec<i32>,
    pub compressed_scale_strip_size: i32,
    pub compressed_byte_stream: Vec<u8>,
}

/// Decoded cooked UE5 `UAnimSequence`.
#[derive(Clone, Debug, PartialEq)]
pub struct UeAnimSequence {
    pub path: String,
    pub skeleton: Option<String>,
    pub sequence_length: f64,
    pub rate_scale: f64,
    pub num_frames: Option<f64>,
    pub interpolation: Option<String>,
    pub enable_root_motion: bool,
    pub force_root_lock: bool,
    pub root_motion_root_lock: Option<String>,
    pub normalized_root_motion_scale: bool,
    pub additive_anim_type: Option<String>,
    pub ref_pose_type: Option<String>,
    pub ref_pose_seq: Option<String>,
    pub ref_frame_index: f64,
    pub compressed_raw_data_size: i32,
    pub track_to_skeleton_map: Vec<i32>,
    pub curve_names: Vec<String>,
    pub bone_codec_ddc_handle: String,
    pub curve_codec_path: String,
    pub compressed_curve_byte_stream: Vec<u8>,
    pub compressed_data: Option<UeCompressedAnimData>,
}

/// Parses export `export_idx` as a cooked UE5 `UAnimSequence`.
pub fn read_anim_sequence(
    raw: &[u8],
    export_idx: usize,
    cx: &PropContext<'_>,
    package_id: u64,
    set: Option<&IoStoreSet>,
) -> Result<UeAnimSequence> {
    let slice = cx.hdr.export_data_slice(raw, export_idx)?;
    let obj = read_export_object(raw, export_idx, cx)?;
    let path = cx.hdr.export_object_path(export_idx, cx.global);

    let skeleton = obj.props.get("Skeleton").and_then(UeValue::as_object_path);
    let sequence_length = obj.props.get("SequenceLength").and_then(UeValue::as_f64).unwrap_or(0.0);
    let rate_scale = obj.props.get("RateScale").and_then(UeValue::as_f64).unwrap_or(1.0);
    let num_frames = obj.props.get("NumFrames").and_then(UeValue::as_f64);
    let interpolation = obj.props.get("Interpolation").and_then(UeValue::as_str).map(str::to_owned);
    let enable_root_motion = obj.props.get("bEnableRootMotion").and_then(UeValue::as_bool).unwrap_or(false);
    let force_root_lock = obj.props.get("bForceRootLock").and_then(UeValue::as_bool).unwrap_or(false);
    let root_motion_root_lock = obj.props.get("RootMotionRootLock").and_then(UeValue::as_str).map(str::to_owned);
    let normalized_root_motion_scale =
        obj.props.get("bUseNormalizedRootMotionScale").and_then(UeValue::as_bool).unwrap_or(true);
    let additive_anim_type = obj.props.get("AdditiveAnimType").and_then(UeValue::as_str).map(str::to_owned);
    let ref_pose_type = obj.props.get("RefPoseType").and_then(UeValue::as_str).map(str::to_owned);
    let ref_pose_seq = obj.props.get("RefPoseSeq").and_then(UeValue::as_object_path);
    let ref_frame_index = obj.props.get("RefFrameIndex").and_then(UeValue::as_f64).unwrap_or(0.0);

    let mut r = Reader::new(slice);
    r.pos = obj.tail_offset;

    // UE 5.0+ UAnimSequenceBase::Serialize writes a 16-byte SkeletonGuid before UAnimSequence's FStripDataFlags
    // (whereas UE 4.26 stored SkeletonGuid as a tagged UPROPERTY). Detect cleanly when `[r.pos..r.pos+2]` is not
    // `[1, 0]` (`editor_stripped`) + `[1, 0, 0, 0]` (`bSerializeCompressedData`) but `[r.pos+16..r.pos+18]` is.
    if r.remaining() >= 22 {
        let strip0 = (r.data[r.pos] & 1) != 0 && r.data[r.pos + 1] == 0;
        let bcomp0 = u32::from_le_bytes(r.data[r.pos + 2..r.pos + 6].try_into().unwrap()) <= 1;
        let strip16 = (r.data[r.pos + 16] & 1) != 0 && r.data[r.pos + 17] == 0;
        let bcomp16 = u32::from_le_bytes(r.data[r.pos + 18..r.pos + 22].try_into().unwrap()) <= 1;
        if !(strip0 && bcomp0) && (strip16 && bcomp16) {
            r.pos += 16;
        }
    }

    let strip = StripFlags::read(&mut r)?;
    if !strip.editor_stripped() {
        return Err(IoStoreError::Format(format!("{path}: uncooked AnimSequence with raw tracks is not supported")));
    }
    let has_compressed = r.bool_u32()?;
    if !has_compressed {
        return Err(IoStoreError::Format(format!("{path}: AnimSequence has no compressed data")));
    }

    // FCompressedAnimSequence::SerializeCompressedData (SerializeCompressedData3).
    let compressed_raw_data_size = r.i32()?;
    let track_count =
        usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{path}: negative track map count")))?;
    if track_count > 65536 || track_count.checked_mul(4).is_none_or(|n| n > r.remaining()) {
        return Err(IoStoreError::Format(format!(
            "{path}: implausible track map count {track_count} (remaining {}B)",
            r.remaining()
        )));
    }
    let mut track_to_skeleton_map = Vec::with_capacity(track_count);
    for _ in 0..track_count {
        track_to_skeleton_map.push(r.i32()?);
    }

    let curve_count =
        usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{path}: negative curve name count")))?;
    if curve_count > 65536 || curve_count.checked_mul(8).is_none_or(|n| n > r.remaining()) {
        return Err(IoStoreError::Format(format!(
            "{path}: implausible curve name count {curve_count} (remaining {}B)",
            r.remaining()
        )));
    }
    let mut curve_names = Vec::with_capacity(curve_count);
    for _ in 0..curve_count {
        curve_names.push(read_fname(&mut r, cx.hdr, cx.global)?);
    }

    // ReadSerializedByteStream: NumBytes (i32) + bUseBulkData (bool_u32) + inline bytes or FBulkData.
    let num_bytes = usize::try_from(r.i32()?)
        .map_err(|_| IoStoreError::Format(format!("{path}: negative compressed byte stream length")))?;
    let use_bulk = r.bool_u32()?;
    let serialized_stream = if use_bulk {
        let (_bhdr, place) = read_bulk_data(&mut r, Some(cx.hdr))?;
        resolve_bulk_bytes_in_pkg(&place, package_id, set, Some((raw, cx.hdr)))?
    } else {
        r.take(num_bytes)?.to_vec()
    };

    let bone_codec_ddc_handle = r.fstring()?;
    let curve_codec_path = r.fstring()?;
    let curve_bytes_len =
        usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{path}: negative curve stream length")))?;
    let compressed_curve_byte_stream = r.take(curve_bytes_len)?.to_vec();

    let compressed_data = if bone_codec_ddc_handle.is_empty() {
        None
    } else {
        // FUECompressedAnimData::SerializeCompressedData (UE 4.25+ / UE 5.x).
        let compressed_number_of_frames = r.i32()?;
        let kf = r.u8()?;
        let Some(&key_encoding_format) = KEY_FORMATS.get(usize::from(kf)) else {
            return Err(IoStoreError::Format(format!("{path}: unknown AnimationKeyFormat {kf}")));
        };
        let translation_compression_format = read_comp_fmt(&mut r, &path)?;
        let rotation_compression_format = read_comp_fmt(&mut r, &path)?;
        let scale_compression_format = read_comp_fmt(&mut r, &path)?;
        let n_stream = usize::try_from(r.i32()?)
            .map_err(|_| IoStoreError::Format(format!("{path}: negative compressed byte stream count")))?;
        let n_track = usize::try_from(r.i32()?)
            .map_err(|_| IoStoreError::Format(format!("{path}: negative compressed track offset count")))?;
        let n_scale = usize::try_from(r.i32()?)
            .map_err(|_| IoStoreError::Format(format!("{path}: negative compressed scale offset count")))?;
        let strip_size = r.i32()?;

        let expected = n_track
            .checked_mul(4)
            .and_then(|a| n_scale.checked_mul(4).and_then(|b| a.checked_add(b)))
            .and_then(|ab| ab.checked_add(n_stream));
        if expected != Some(serialized_stream.len()) {
            return Err(IoStoreError::Format(format!(
                "{path}: compressed anim views ({n_track} tracks, {n_scale} scales, {n_stream}B stream) != {}B buffer",
                serialized_stream.len()
            )));
        }
        let mut sr = Reader::new(&serialized_stream);
        let mut compressed_track_offsets = Vec::with_capacity(n_track);
        for _ in 0..n_track {
            compressed_track_offsets.push(sr.i32()?);
        }
        let mut compressed_scale_offsets = Vec::with_capacity(n_scale);
        for _ in 0..n_scale {
            compressed_scale_offsets.push(sr.i32()?);
        }
        let compressed_byte_stream = sr.take(n_stream)?.to_vec();

        Some(UeCompressedAnimData {
            compressed_number_of_frames,
            key_encoding_format,
            translation_compression_format,
            rotation_compression_format,
            scale_compression_format,
            compressed_track_offsets,
            compressed_scale_offsets,
            compressed_scale_strip_size: strip_size,
            compressed_byte_stream,
        })
    };

    Ok(UeAnimSequence {
        path,
        skeleton,
        sequence_length,
        rate_scale,
        num_frames,
        interpolation,
        enable_root_motion,
        force_root_lock,
        root_motion_root_lock,
        normalized_root_motion_scale,
        additive_anim_type,
        ref_pose_type,
        ref_pose_seq,
        ref_frame_index,
        compressed_raw_data_size,
        track_to_skeleton_map,
        curve_names,
        bone_codec_ddc_handle,
        curve_codec_path,
        compressed_curve_byte_stream,
        compressed_data,
    })
}

fn read_comp_fmt(r: &mut Reader<'_>, path: &str) -> Result<&'static str> {
    let v = r.u8()?;
    COMPRESSION_FORMATS
        .get(usize::from(v))
        .copied()
        .ok_or_else(|| IoStoreError::Format(format!("{path}: unknown AnimationCompressionFormat {v}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::PackageObjectIndex;
    use crate::global::test_util::encode_name_batch;
    use crate::toc::test_util::write_fstring;
    use crate::zen::ZenPackageHeader;

    #[test]
    fn parses_ue5_cooked_anim_sequence_with_skeleton_guid() {
        let pkg_names = encode_name_batch(&["/Game/Characters/C031/A_Idle", "A_Idle", "None"]);
        let imp_off = 44 + pkg_names.len();
        let exp_off = imp_off;
        let bundle_off = exp_off + 72;

        let mut exp = Vec::new();
        // Tagged props: None + bHasGuid = 0
        exp.extend_from_slice(&2u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        // 16-byte UE5 SkeletonGuid (non-strip first byte)
        exp.extend_from_slice(&[0xF3u8; 16]);
        // FStripDataFlags (editor stripped = 1, class = 0) + bSerializeCompressedData = 1
        exp.extend_from_slice(&[1u8, 0u8]);
        exp.extend_from_slice(&1u32.to_le_bytes());
        // CompressedRawDataSize = 64, 1 track -> bone 0, 0 curves
        exp.extend_from_slice(&64i32.to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&0i32.to_le_bytes());
        exp.extend_from_slice(&0i32.to_le_bytes());
        // SerializedByteStream: 2 track offsets (8B) + 0 scale offsets + 4B stream = 12B, inline (bUseBulk=0)
        exp.extend_from_slice(&12i32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&(-1i32).to_le_bytes());
        exp.extend_from_slice(&(-1i32).to_le_bytes());
        exp.extend_from_slice(&[0u8; 4]);
        // BoneCodecDDCHandle + CurveCodecPath + 0 curve bytes
        write_fstring(&mut exp, "AnimCompress_PerTrackCompression");
        write_fstring(&mut exp, "UniformIndexable");
        exp.extend_from_slice(&0i32.to_le_bytes());
        // FUECompressedAnimData: 30 frames, AKF_PerTrackCompression(2), ACF_Identity(6) x3, stream=4, track=2, scale=0, strip=1
        exp.extend_from_slice(&30i32.to_le_bytes());
        exp.extend_from_slice(&[2u8, 6u8, 6u8, 6u8]);
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&2i32.to_le_bytes());
        exp.extend_from_slice(&0i32.to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());

        let mut raw = Vec::new();
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(bundle_off as u32).to_le_bytes());
        for off in [imp_off, imp_off, exp_off, bundle_off, bundle_off] {
            raw.extend_from_slice(&(off as i32).to_le_bytes());
        }
        raw.extend_from_slice(&pkg_names);
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&(exp.len() as u64).to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..4 {
            raw.extend_from_slice(&PackageObjectIndex::NULL.0.to_le_bytes());
        }
        raw.extend_from_slice(&0u64.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&[0u8; 4]);
        raw.extend_from_slice(&exp);

        let hdr = ZenPackageHeader::parse(&raw).unwrap();
        let cx = PropContext::ue5(&hdr, None, None);
        let anim = read_anim_sequence(&raw, 0, &cx, 0, None).unwrap();
        assert_eq!(anim.track_to_skeleton_map, vec![0]);
        let cd = anim.compressed_data.unwrap();
        assert_eq!(cd.compressed_number_of_frames, 30);
        assert_eq!(cd.key_encoding_format, "AKF_PerTrackCompression");
        assert_eq!(cd.compressed_track_offsets, vec![-1, -1]);
    }
}
