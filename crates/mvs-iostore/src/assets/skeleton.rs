//! UE5 `USkeleton` & `FReferenceSkeleton` binary parser supporting both UE5 LWC (`f64` transforms, 80 bytes/bone)
//! and `f32` transforms (40 bytes/bone), outputting MVS Classic's `[tx, ty, tz, rx, ry, rz, rw, sx, sy, sz]` `f32`
//! pose layout.

use crate::assets::bulk::read_fname;
use crate::global::GlobalScriptObjects;
use crate::props::{PropContext, read_export_object};
use crate::toc::Reader;
use crate::zen::ZenPackageHeader;
use crate::{IoStoreError, Result};

/// Decoded UE5 `FReferenceSkeleton` ready for MVS Classic `skeleton` and `MVM1` encoding.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeReferenceSkeleton {
    pub bones: Vec<String>,
    pub parents: Vec<i32>,
    /// 10 `f32` values per bone: `[tx, ty, tz, rx, ry, rz, rw, sx, sy, sz]`.
    pub pose: Vec<f32>,
}

/// Reads an `FReferenceSkeleton` starting at `r.pos` (`FMeshBoneInfo[]`, `FTransform[]`, `FinalNameToIndexMap`).
pub(crate) fn read_reference_skeleton(
    r: &mut Reader<'_>,
    hdr: &ZenPackageHeader,
    global: Option<&GlobalScriptObjects>,
    lwc_doubles: bool,
) -> Result<UeReferenceSkeleton> {
    let n = r.i32()?;
    let count = usize::try_from(n).map_err(|_| IoStoreError::Format(format!("negative bone count {n}")))?;
    let min_bytes = count.saturating_mul(if lwc_doubles { 92 } else { 52 });
    if count > 65_536 || min_bytes > r.remaining() {
        return Err(IoStoreError::Format(format!("implausible bone count {count} (remaining {}B)", r.remaining())));
    }

    let mut bones = Vec::with_capacity(count);
    let mut parents = Vec::with_capacity(count);
    for i in 0..count {
        let name = read_fname(r, hdr, global)?;
        let parent = r.i32()?;
        let ok = usize::try_from(parent).map_or(parent == -1, |p| p < i) && (parent == -1) == (i == 0);
        if !ok {
            return Err(IoStoreError::Format(format!("bone {i} ({name}) has invalid parent {parent}")));
        }
        bones.push(name);
        parents.push(parent);
    }

    let np = r.i32()?;
    if np != n {
        return Err(IoStoreError::Format(format!("RefBonePose count {np} != bone count {n}")));
    }

    // UE5 FTransform is 10x f64 (80 bytes: Quat4d xyzw, Vector3d xyz, Vector3d scale xyz) when LWC is active,
    // or 10x f32 (40 bytes) otherwise.
    let mut pose = vec![0f32; count * 10];
    if lwc_doubles {
        for o in (0..count).map(|i| i * 10) {
            let [rx, ry, rz, rw] = [r.f64()? as f32, r.f64()? as f32, r.f64()? as f32, r.f64()? as f32];
            let [tx, ty, tz] = [r.f64()? as f32, r.f64()? as f32, r.f64()? as f32];
            let [sx, sy, sz] = [r.f64()? as f32, r.f64()? as f32, r.f64()? as f32];
            pose[o..o + 10].copy_from_slice(&[tx, ty, tz, rx, ry, rz, rw, sx, sy, sz]);
        }
    } else {
        for o in (0..count).map(|i| i * 10) {
            let [rx, ry, rz, rw] = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
            let [tx, ty, tz] = [r.f32()?, r.f32()?, r.f32()?];
            let [sx, sy, sz] = [r.f32()?, r.f32()?, r.f32()?];
            pose[o..o + 10].copy_from_slice(&[tx, ty, tz, rx, ry, rz, rw, sx, sy, sz]);
        }
    }

    let nm = r.i32()?;
    if nm != n {
        return Err(IoStoreError::Format(format!("FinalNameToIndexMap count {nm} != bone count {n}")));
    }
    for _ in 0..count {
        let _name = read_fname(r, hdr, global)?;
        let _idx = r.i32()?;
    }

    Ok(UeReferenceSkeleton { bones, parents, pose })
}

/// Parses export `export_idx` of a Zen package chunk as a UE5 `USkeleton`.
pub fn read_skeleton(raw: &[u8], export_idx: usize, cx: &PropContext<'_>) -> Result<UeReferenceSkeleton> {
    let slice = cx.hdr.export_data_slice(raw, export_idx)?;
    let obj = read_export_object(raw, export_idx, cx)?;
    let mut r = Reader::new(slice);
    r.pos = obj.tail_offset;
    read_reference_skeleton(&mut r, cx.hdr, cx.global, cx.lwc_doubles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::PackageObjectIndex;
    use crate::global::test_util::encode_name_batch;

    #[test]
    fn parses_ue5_lwc_reference_skeleton() {
        let names =
            encode_name_batch(&["/Game/Characters/Marceline/SK_Marceline", "SK_Marceline", "None", "root", "pelvis"]);
        let imp_off = 52 + names.len();
        let exp_off = imp_off;
        let bundle_off = exp_off + 72;
        let header_size = bundle_off;

        let mut exp = Vec::new();
        // Tagged props: None + bHasGuid = 0
        exp.extend_from_slice(&2u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        // 2 bones: root (-1), pelvis (0)
        exp.extend_from_slice(&2i32.to_le_bytes());
        exp.extend_from_slice(&3u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&(-1i32).to_le_bytes());
        exp.extend_from_slice(&4u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0i32.to_le_bytes());
        // 2 LWC f64 transforms (rot xyzw, trans xyz, scale xyz)
        exp.extend_from_slice(&2i32.to_le_bytes());
        for (tx, ty, tz) in [(0.0f64, 0.0, 0.0), (0.0, 0.0, 95.0)] {
            for v in [0.0f64, 0.0, 0.0, 1.0, tx, ty, tz, 1.0, 1.0, 1.0] {
                exp.extend_from_slice(&v.to_le_bytes());
            }
        }
        // FinalNameToIndexMap
        exp.extend_from_slice(&2i32.to_le_bytes());
        exp.extend_from_slice(&3u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0i32.to_le_bytes());
        exp.extend_from_slice(&4u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());

        let mut raw = Vec::new();
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        for off in [imp_off, imp_off, exp_off, bundle_off, bundle_off, bundle_off, bundle_off] {
            raw.extend_from_slice(&(off as i32).to_le_bytes());
        }
        raw.extend_from_slice(&names);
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
        let sk = read_skeleton(&raw, 0, &cx).unwrap();
        assert_eq!(sk.bones, ["root", "pelvis"]);
        assert_eq!(sk.parents, [-1, 0]);
        assert_eq!(&sk.pose[10..13], &[0.0f32, 0.0, 95.0]);
        assert_eq!(&sk.pose[13..17], &[0.0f32, 0.0, 0.0, 1.0]);
        assert_eq!(&sk.pose[17..20], &[1.0f32, 1.0, 1.0]);
    }
}
