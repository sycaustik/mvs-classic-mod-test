//! Encodes a UE5 [`UeReferenceSkeleton`] into MVS Classic's native `skeleton` JSON format ([`SkeletonEntry`]).

use mvs_iostore::assets::UeReferenceSkeleton;
use mvs_uasset::typed::f32_dotnet;

use crate::json;
use crate::kinds::skeleton::SkeletonEntry;

/// Converts a UE5 reference skeleton into a [`SkeletonEntry`], checking every pose value is finite.
pub fn skeleton_entry_from_ue(path: &str, sk: &UeReferenceSkeleton) -> Result<SkeletonEntry, String> {
    if sk.bones.len() != sk.parents.len() {
        return Err(format!("skeleton: {path}: {} bones != {} parents", sk.bones.len(), sk.parents.len()));
    }
    if sk.pose.len() != sk.bones.len() * 10 {
        return Err(format!("skeleton: {path}: pose has {} floats, expected {}", sk.pose.len(), sk.bones.len() * 10));
    }
    let mut pose = Vec::with_capacity(sk.pose.len());
    for &v in &sk.pose {
        if !v.is_finite() {
            return Err(format!("skeleton: {path}: non-finite reference pose value ({v})"));
        }
        pose.push(f32_dotnet(v));
    }
    Ok(SkeletonEntry { path: path.to_owned(), bones: sk.bones.clone(), parents: sk.parents.clone(), pose })
}

/// Encodes `sk` as a `skeleton` store pack entry (JSON bytes).
pub fn encode_ue_skeleton(path: &str, sk: &UeReferenceSkeleton) -> Result<Vec<u8>, String> {
    let entry = skeleton_entry_from_ue(path, sk)?;
    json::to_vec(&entry).map_err(|e| format!("skeleton: {path}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_ue5_skeleton_entry_json() {
        let sk = UeReferenceSkeleton {
            bones: vec!["root".into(), "pelvis".into()],
            parents: vec![-1, 0],
            pose: vec![
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 95.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0,
            ],
        };
        let bytes = encode_ue_skeleton("/Game/Characters/Marceline/SK_Marceline.SK_Marceline", &sk).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["bones"][0], "root");
        assert_eq!(v["parents"][1], 0);
        assert_eq!(v["pose"].as_array().unwrap().len(), 20);
        assert_eq!(v["pose"][12], 95.0);
    }
}
