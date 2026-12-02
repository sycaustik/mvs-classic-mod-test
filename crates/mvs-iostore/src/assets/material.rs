//! UE5 `UMaterialInstanceConstant` parameter extractor: pulls parent path, texture/scalar/vector parameter overrides,
//! and base property overrides (`BlendMode`, `TwoSided`, `ShadingModel`, `OpacityMaskClipValue`) from decoded
//! [`UeValue`] properties so `mvs-import` can re-parent UE5 character materials onto an Open Beta master material.

use indexmap::IndexMap;

use crate::Result;
use crate::props::{PropContext, UeValue, read_export_object};

/// `FMaterialInstanceBasePropertyOverrides` fields relevant to Open Beta `MVMT` materials.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaterialOverrides {
    pub blend_mode: Option<String>,
    pub shading_model: Option<String>,
    pub two_sided: Option<bool>,
    pub opacity_mask_clip_value: Option<f32>,
}

/// Extracted UE5 `UMaterialInstanceConstant` parameters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeMaterialInstance {
    pub path: String,
    pub parent: Option<String>,
    /// Parameter name -> resolved UE texture object path (e.g. `/Game/.../T_Marceline_D.T_Marceline_D`).
    pub textures: IndexMap<String, String>,
    /// Parameter name -> scalar float value.
    pub scalars: IndexMap<String, f32>,
    /// Parameter name -> `[R, G, B, A]` linear color value.
    pub vectors: IndexMap<String, [f32; 4]>,
    pub overrides: MaterialOverrides,
}

/// Extracts material parameters from an already-decoded property map.
pub fn extract_material_instance(path: String, props: &IndexMap<String, UeValue>) -> UeMaterialInstance {
    let parent = props.get("Parent").and_then(UeValue::as_object_path);

    let mut textures = IndexMap::new();
    if let Some(arr) = props.get("TextureParameterValues").and_then(UeValue::as_array) {
        for item in arr {
            if let Some(s) = item.as_struct()
                && let Some(name) = param_info_name(s)
                && let Some(tex) =
                    s.get("ParameterValue").or_else(|| s.get("TextureValue")).and_then(UeValue::as_object_path)
            {
                textures.insert(name, tex);
            }
        }
    }

    let mut scalars = IndexMap::new();
    if let Some(arr) = props.get("ScalarParameterValues").and_then(UeValue::as_array) {
        for item in arr {
            if let Some(s) = item.as_struct()
                && let Some(name) = param_info_name(s)
                && let Some(v) = s.get("ParameterValue").and_then(UeValue::as_f64)
            {
                scalars.insert(name, v as f32);
            }
        }
    }

    let mut vectors = IndexMap::new();
    if let Some(arr) = props.get("VectorParameterValues").and_then(UeValue::as_array) {
        for item in arr {
            if let Some(s) = item.as_struct()
                && let Some(name) = param_info_name(s)
                && let Some(c) = s.get("ParameterValue").and_then(UeValue::as_linear_color)
            {
                vectors.insert(name, c);
            }
        }
    }

    let mut overrides = MaterialOverrides::default();
    if let Some(ov) = props.get("BasePropertyOverrides").and_then(UeValue::as_struct) {
        if ov.get("bOverride_BlendMode").and_then(UeValue::as_bool).unwrap_or(false) {
            overrides.blend_mode = ov.get("BlendMode").and_then(UeValue::as_str).map(strip_enum_prefix);
        }
        if ov.get("bOverride_ShadingModel").and_then(UeValue::as_bool).unwrap_or(false) {
            overrides.shading_model = ov.get("ShadingModel").and_then(UeValue::as_str).map(strip_enum_prefix);
        }
        if ov.get("bOverride_TwoSided").and_then(UeValue::as_bool).unwrap_or(false) {
            overrides.two_sided = ov.get("TwoSided").and_then(UeValue::as_bool);
        }
        if ov.get("bOverride_OpacityMaskClipValue").and_then(UeValue::as_bool).unwrap_or(false) {
            overrides.opacity_mask_clip_value =
                ov.get("OpacityMaskClipValue").and_then(UeValue::as_f64).map(|v| v as f32);
        }
    }

    UeMaterialInstance { path, parent, textures, scalars, vectors, overrides }
}

/// Decodes export `export_idx` as a UE5 `UMaterialInstanceConstant` and extracts its parameters.
pub fn read_material_instance(raw: &[u8], export_idx: usize, cx: &PropContext<'_>) -> Result<UeMaterialInstance> {
    let obj = read_export_object(raw, export_idx, cx)?;
    let path = cx.hdr.export_object_path(export_idx, cx.global);
    Ok(extract_material_instance(path, &obj.props))
}

fn param_info_name(entry: &IndexMap<String, UeValue>) -> Option<String> {
    entry
        .get("ParameterInfo")
        .and_then(UeValue::as_struct)
        .and_then(|p| p.get("Name"))
        .and_then(UeValue::as_str)
        .or_else(|| entry.get("ParameterName").and_then(UeValue::as_str))
        .filter(|s| !s.is_empty() && *s != "None")
        .map(str::to_owned)
}

fn strip_enum_prefix(raw: &str) -> String {
    raw.rsplit("::").next().unwrap_or(raw).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_textures_scalars_vectors_and_overrides() {
        let mut pinfo = IndexMap::new();
        pinfo.insert("Name".into(), UeValue::Name("BaseColor".into()));
        let mut tparam = IndexMap::new();
        tparam.insert("ParameterInfo".into(), UeValue::Struct(pinfo));
        tparam.insert("ParameterValue".into(), UeValue::Object(Some("/Game/M/T_Base.T_Base".into())));

        let mut sinfo = IndexMap::new();
        sinfo.insert("Name".into(), UeValue::Name("Roughness".into()));
        let mut sparam = IndexMap::new();
        sparam.insert("ParameterInfo".into(), UeValue::Struct(sinfo));
        sparam.insert("ParameterValue".into(), UeValue::Float(0.65));

        let mut vinfo = IndexMap::new();
        vinfo.insert("Name".into(), UeValue::Name("OutlineColor".into()));
        let mut col = IndexMap::new();
        col.insert("R".into(), UeValue::Float(0.1));
        col.insert("G".into(), UeValue::Float(0.2));
        col.insert("B".into(), UeValue::Float(0.3));
        col.insert("A".into(), UeValue::Float(1.0));
        let mut vparam = IndexMap::new();
        vparam.insert("ParameterInfo".into(), UeValue::Struct(vinfo));
        vparam.insert("ParameterValue".into(), UeValue::Struct(col));

        let mut ov = IndexMap::new();
        ov.insert("bOverride_TwoSided".into(), UeValue::Bool(true));
        ov.insert("TwoSided".into(), UeValue::Bool(true));
        ov.insert("bOverride_BlendMode".into(), UeValue::Bool(true));
        ov.insert("BlendMode".into(), UeValue::Enum("EBlendMode::BLEND_Masked".into()));

        let mut props = IndexMap::new();
        props.insert("Parent".into(), UeValue::Object(Some("/Game/M/Master.Master".into())));
        props.insert("TextureParameterValues".into(), UeValue::Array(vec![UeValue::Struct(tparam)]));
        props.insert("ScalarParameterValues".into(), UeValue::Array(vec![UeValue::Struct(sparam)]));
        props.insert("VectorParameterValues".into(), UeValue::Array(vec![UeValue::Struct(vparam)]));
        props.insert("BasePropertyOverrides".into(), UeValue::Struct(ov));

        let mi = extract_material_instance("/Game/M/MI_Marceline.MI_Marceline".into(), &props);
        assert_eq!(mi.parent.as_deref(), Some("/Game/M/Master.Master"));
        assert_eq!(mi.textures.get("BaseColor").map(String::as_str), Some("/Game/M/T_Base.T_Base"));
        assert_eq!(mi.scalars.get("Roughness").copied(), Some(0.65));
        assert_eq!(mi.vectors.get("OutlineColor").copied(), Some([0.1, 0.2, 0.3, 1.0]));
        assert_eq!(mi.overrides.two_sided, Some(true));
        assert_eq!(mi.overrides.blend_mode.as_deref(), Some("BLEND_Masked"));
    }
}
