//! Encodes a decoded UE5 [`UeAnimSequence`] into MVS Classic's native `MVA3` animation container by delegating track
//! block conversion and curve decoding to `mvs_uasset::natives::anim_codec`.

use mvs_iostore::assets::UeAnimSequence;
use mvs_uasset::natives::anim_codec::{AnimCurve, decode_curves, track_blocks};
use mvs_uasset::natives::anim_sequence::{AnimSequenceTail, CompressedDataStructure};
use mvs_uasset::typed::f32_dotnet;
use serde::Serialize;

use crate::jsonbin::{BodyRef, json_bin, lay_out_body};
use crate::kinds::animation::ANIM_MAGIC;

const ANIM_FORMAT_VERSION: u32 = 2;

#[derive(Serialize)]
struct CurveKey {
    time: f32,
    value: f32,
    arrive: f32,
    leave: f32,
    interp: u8,
}

#[derive(Serialize)]
struct Curve {
    name: String,
    keys: Vec<CurveKey>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Additive {
    #[serde(rename = "type")]
    type_: usize,
    ref_pose_type: usize,
    ref_pose_seq: Option<String>,
    ref_frame_index: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnimHeader {
    version: u32,
    path: String,
    skeleton: String,
    frames: i32,
    num_frames: f64,
    length: f64,
    rate_scale: f64,
    interpolation: usize,
    root_motion: bool,
    force_root_lock: bool,
    root_lock: usize,
    normalized_root_motion_scale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    additive: Option<Additive>,
    tracks: BodyRef,
    curves: Vec<Curve>,
    data: BodyRef,
}

fn enum_tail_index(raw: Option<&str>, names: &[&str], fallback: usize) -> usize {
    let Some(s) = raw else { return fallback };
    let tail = s.rsplit("::").next().unwrap_or(s);
    names.iter().position(|n| *n == tail).unwrap_or(fallback)
}

fn convert_curve(c: AnimCurve) -> Curve {
    Curve {
        name: c.name,
        keys: c
            .keys
            .into_iter()
            .map(|k| CurveKey { time: k.time, value: k.value, arrive: k.arrive, leave: k.leave, interp: k.interp })
            .collect(),
    }
}

/// Encodes a decoded UE5 [`UeAnimSequence`] into an MVS Classic `MVA3` entry.
pub fn encode_ue_anim_sequence(anim: &UeAnimSequence) -> Result<Vec<u8>, String> {
    let skeleton = anim
        .skeleton
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{}: AnimSequence has no Skeleton reference", anim.path))?;

    let tail = AnimSequenceTail {
        skeleton_guid: String::new(),
        compressed_raw_data_size: anim.compressed_raw_data_size,
        compressed_track_to_skeleton_map_table: anim.track_to_skeleton_map.clone(),
        compressed_curve_names: anim.curve_names.clone(),
        compressed_data_structure: anim.compressed_data.as_ref().map(|cd| CompressedDataStructure {
            compressed_number_of_frames: cd.compressed_number_of_frames,
            key_encoding_format: cd.key_encoding_format,
            translation_compression_format: cd.translation_compression_format,
            rotation_compression_format: cd.rotation_compression_format,
            scale_compression_format: cd.scale_compression_format,
            compressed_track_offsets: cd.compressed_track_offsets.clone(),
            compressed_scale_offsets: cd.compressed_scale_offsets.clone(),
            compressed_scale_strip_size: cd.compressed_scale_strip_size,
            compressed_byte_stream: &cd.compressed_byte_stream,
        }),
        bone_codec_ddc_handle: anim.bone_codec_ddc_handle.clone(),
        curve_codec_path: anim.curve_codec_path.clone(),
        compressed_curve_byte_stream: &anim.compressed_curve_byte_stream,
    };

    let cd = tail.compressed_data_structure.as_ref();
    let compressed_frames = cd.map_or(0, |c| c.compressed_number_of_frames);
    let num_frames = anim.num_frames.unwrap_or_else(|| f64::from(compressed_frames));
    let frames = cd.map_or_else(|| num_frames as i32, |c| c.compressed_number_of_frames);

    let blocks = if cd.is_some() {
        track_blocks(&tail, &anim.path).map_err(|e| format!("{}: track_blocks: {e}", anim.path))?
    } else {
        Default::default()
    };
    let map = if cd.is_some() { tail.compressed_track_to_skeleton_map_table.as_slice() } else { &[] };
    let mut tracks = Vec::with_capacity(map.len() * 16);
    for (bone, o) in map.iter().zip(&blocks.offsets) {
        for v in [*bone, o.rot, o.trans, o.scale] {
            tracks.extend_from_slice(&v.to_le_bytes());
        }
    }
    let sections = [tracks, blocks.data];
    let (refs, _) = lay_out_body(&sections);

    let additive_type = enum_tail_index(
        anim.additive_anim_type.as_deref(),
        &["AAT_None", "AAT_LocalSpaceBase", "AAT_RotationOffsetMeshSpace"],
        0,
    );
    let additive = (additive_type != 0).then(|| Additive {
        type_: additive_type,
        ref_pose_type: enum_tail_index(
            anim.ref_pose_type.as_deref(),
            &["ABPT_None", "ABPT_RefPose", "ABPT_AnimScaled", "ABPT_AnimFrame"],
            1,
        ),
        ref_pose_seq: anim.ref_pose_seq.clone(),
        ref_frame_index: anim.ref_frame_index,
    });

    let curves = decode_curves(&tail, &anim.path).unwrap_or_default().into_iter().map(convert_curve).collect();

    let header = AnimHeader {
        version: ANIM_FORMAT_VERSION,
        path: anim.path.clone(),
        skeleton,
        frames,
        num_frames,
        length: f32_dotnet(anim.sequence_length as f32),
        rate_scale: f32_dotnet(anim.rate_scale as f32),
        interpolation: enum_tail_index(anim.interpolation.as_deref(), &["Linear", "Step"], 0),
        root_motion: anim.enable_root_motion,
        force_root_lock: anim.force_root_lock,
        root_lock: enum_tail_index(anim.root_motion_root_lock.as_deref(), &["RefPose", "AnimFirstFrame", "Zero"], 0),
        normalized_root_motion_scale: anim.normalized_root_motion_scale,
        additive,
        tracks: refs[0],
        curves,
        data: refs[1],
    };

    json_bin(ANIM_MAGIC, &header, &sections, &refs).map_err(|e| format!("{}: MVA3 encode: {e}", anim.path))
}

#[cfg(test)]
mod tests {
    use mvs_iostore::assets::UeCompressedAnimData;

    use super::*;

    #[test]
    fn encodes_ue5_anim_sequence_to_mva3() {
        let anim = UeAnimSequence {
            path: "/Character_C031/C031/Animations/A_Idle.A_Idle".into(),
            skeleton: Some("/Character_C031/C031/C031_SkelMesh_Skeleton.C031_SkelMesh_Skeleton".into()),
            sequence_length: 1.0,
            rate_scale: 1.0,
            num_frames: Some(60.0),
            interpolation: Some("EAnimInterpolationType::Step".into()),
            enable_root_motion: false,
            force_root_lock: false,
            root_motion_root_lock: None,
            normalized_root_motion_scale: true,
            additive_anim_type: None,
            ref_pose_type: None,
            ref_pose_seq: None,
            ref_frame_index: 0.0,
            compressed_raw_data_size: 64,
            track_to_skeleton_map: vec![0],
            curve_names: Vec::new(),
            bone_codec_ddc_handle: "AnimCompress_PerTrackCompression".into(),
            curve_codec_path: "UniformIndexable".into(),
            compressed_curve_byte_stream: Vec::new(),
            compressed_data: Some(UeCompressedAnimData {
                compressed_number_of_frames: 60,
                key_encoding_format: "AKF_PerTrackCompression",
                translation_compression_format: "ACF_Identity",
                rotation_compression_format: "ACF_Identity",
                scale_compression_format: "ACF_Identity",
                compressed_track_offsets: vec![-1, -1],
                compressed_scale_offsets: Vec::new(),
                compressed_scale_strip_size: 1,
                compressed_byte_stream: Vec::new(),
            }),
        };
        let bytes = encode_ue_anim_sequence(&anim).unwrap();
        assert_eq!(&bytes[0..4], b"MVA3");
    }
}
