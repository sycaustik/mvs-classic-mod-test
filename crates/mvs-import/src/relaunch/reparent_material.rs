//! Re-parents a UE5 [`UeMaterialInstance`] onto an Open Beta donor `MVMT` character material from the player's own
//! base store. Keeps the donor's compiled D3D11 SM5 shaders, cel-shading, outlines, team colors, and hitflash intact
//! while substituting the UE5 character's textures, scalar/vector overrides, and re-evaluated preshader uniform buffer
//! values.

use indexmap::IndexMap;
use mvs_iostore::assets::UeMaterialInstance;
use mvs_material::material::{Entry, Material};
use mvs_material::preshader::PreshaderInputs;

use crate::jsonbin::{BodyRef, write_json_bin};
use crate::kinds::material::MATERIAL_MAGIC;

/// Optional sampling metadata for an imported UE5 texture used when writing a `TextureBind`.
#[derive(Clone, Debug)]
pub struct TextureInfo {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub filter: &'static str,
    pub address_x: &'static str,
    pub address_y: &'static str,
    pub group: String,
    pub lod_bias: f64,
}

impl TextureInfo {
    pub fn default_2d(path: String, width: u32, height: u32) -> Self {
        Self {
            path,
            width,
            height,
            filter: "anisotropicLinear",
            address_x: "wrap",
            address_y: "wrap",
            group: "TEXTUREGROUP_Character".into(),
            lod_bias: 0.0,
        }
    }
}

/// Semantic parameter name groups for matching UE5 texture parameters onto Open Beta donor material slots when exact
/// parameter names changed between 2023 Open Beta and 2024–2025 Relaunch.
const TEXTURE_ALIASES: &[&[&str]] = &[
    &[
        "basecolor",
        "albedo",
        "diffuse",
        "color",
        "basemap",
        "maintex",
        "diffusemap",
        "basecolormap",
        "basetexture",
        "portrait",
        "icon",
        "image",
        "characterportrait",
    ],
    &["normal", "normalmap", "bump", "bumpmap", "nrm", "normaltexture"],
    &["orm", "mrao", "arm", "roughness", "metallic", "packed", "materialmask", "ormtexture", "roughnessmetallic"],
    &["emissive", "emissivemap", "glow", "emission", "emissivetexture"],
    &["ramp", "toon", "toonramp", "lut", "shadowramp", "shadingramp"],
    &["mask", "tintmask", "colormask", "teamcolor", "teammask", "rgbmask"],
    &["opacity", "alpha", "opacitymask", "alphamask"],
];

fn normalize_param(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

fn find_ue_texture<'a>(mi: &'a UeMaterialInstance, donor_slot: &str) -> Option<&'a str> {
    let want = normalize_param(donor_slot);
    // 1. Exact case-insensitive / separator-normalized match.
    for (k, v) in &mi.textures {
        if normalize_param(k) == want {
            return Some(v.as_str());
        }
    }
    // 2. Semantic alias match (e.g. Open Beta `BaseColorMap` <-> Relaunch `Albedo` or `Diffuse`).
    for group in TEXTURE_ALIASES {
        if group.iter().any(|&a| want.contains(a)) {
            for (k, v) in &mi.textures {
                let nk = normalize_param(k);
                if group.iter().any(|&a| nk.contains(a)) {
                    return Some(v.as_str());
                }
            }
        }
    }
    // 3. BaseColor fallback for face/eye/decal flipbook materials whose texture parameter has a custom name
    // (e.g. `Eyes`, `Face`, `Mouth`, `Atlas`, `Sprite`, or a single texture override).
    if TEXTURE_ALIASES[0].iter().any(|&a| want.contains(a)) {
        for (k, v) in &mi.textures {
            let nk = normalize_param(k);
            if ["eye", "face", "mouth", "atlas", "flipbook", "sprite", "tex"].iter().any(|&a| nk.contains(a))
                && !nk.contains("normal")
                && !nk.contains("orm")
                && !nk.contains("mask")
                && !nk.contains("rough")
            {
                return Some(v.as_str());
            }
        }
    }
    None
}

fn find_ue_scalar(mi: &UeMaterialInstance, name: &str) -> Option<f64> {
    let want = normalize_param(name);
    mi.scalars.iter().find(|(k, _)| normalize_param(k) == want).map(|(_, &v)| f64::from(v))
}

fn find_ue_vector(mi: &UeMaterialInstance, name: &str) -> Option<[f64; 4]> {
    let want = normalize_param(name);
    mi.vectors
        .iter()
        .find(|(k, _)| normalize_param(k) == want)
        .map(|(_, &c)| [f64::from(c[0]), f64::from(c[1]), f64::from(c[2]), f64::from(c[3])])
}

struct PatchedInputs<'a> {
    mat: &'a Material,
    scalars: &'a [f64],
    vectors: &'a [[f64; 4]],
}

impl PreshaderInputs for PatchedInputs<'_> {
    fn scalar(&self, k: usize) -> f64 {
        self.scalars.get(k).copied().unwrap_or(0.0)
    }
    fn vector(&self, k: usize) -> [f64; 4] {
        self.vectors.get(k).copied().unwrap_or([0.0; 4])
    }
    fn texture_size(&self, k: usize) -> Option<[f64; 4]> {
        self.mat.uniforms.texture_sizes.as_ref()?.get(k).copied().flatten()
    }
}

/// Re-parents `mi` onto `donor_mvmt` (raw bytes of an Open Beta `MVMT` character material entry), resolving textures
/// through `imported_textures` (keyed by lowercased UE object path) and re-evaluating the donor's preshaders.
pub fn reparent_ue_material(
    donor_mvmt: &[u8],
    mi: &UeMaterialInstance,
    imported_textures: &IndexMap<String, TextureInfo>,
) -> Result<Vec<u8>, String> {
    if donor_mvmt.len() < 8 || &donor_mvmt[0..4] != MATERIAL_MAGIC {
        return Err(format!("{}: donor is not a valid MVMT entry", mi.path));
    }
    let hlen = u32::from_le_bytes(donor_mvmt[4..8].try_into().unwrap()) as usize;
    let body_at = (8 + hlen + 15) & !15;
    if donor_mvmt.len() < body_at {
        return Err(format!("{}: donor MVMT header truncated", mi.path));
    }

    // Decode donor via mvs-material for exact preshader re-evaluation.
    let Entry::Material(mat) =
        Entry::decode(donor_mvmt, &mi.path).map_err(|e| format!("{}: donor decode: {e}", mi.path))?
    else {
        return Err(format!("{}: donor MVMT is a global shader cache, not a material", mi.path));
    };

    let mut hdr: serde_json::Value =
        serde_json::from_slice(&donor_mvmt[8..8 + hlen]).map_err(|e| format!("{}: donor JSON header: {e}", mi.path))?;
    let body = &donor_mvmt[body_at..];

    // Patch top-level identity and base property overrides.
    hdr["material"] = serde_json::Value::String(mi.path.clone());
    if let Some(two_sided) = mi.overrides.two_sided {
        hdr["twoSided"] = serde_json::Value::Bool(two_sided);
    }
    if let Some(blend) = &mi.overrides.blend_mode {
        hdr["blend"] = serde_json::Value::String(blend.clone());
    }
    if let Some(clip) = mi.overrides.opacity_mask_clip_value {
        hdr["opacityMaskClipValue"] = serde_json::json!(f64::from(clip));
    }

    // Patch uniforms.textures by matching UE5 parameter names / aliases.
    if let Some(tex_arr) = hdr.pointer_mut("/uniforms/textures").and_then(serde_json::Value::as_array_mut) {
        for slot in tex_arr {
            let Some(slot_name) = slot.get("name").and_then(serde_json::Value::as_str).map(str::to_owned) else {
                continue;
            };
            if let Some(ue_tex_path) = find_ue_texture(mi, &slot_name) {
                let info = imported_textures
                    .get(&ue_tex_path.to_ascii_lowercase())
                    .cloned()
                    .unwrap_or_else(|| TextureInfo::default_2d(ue_tex_path.to_owned(), 1024, 1024));
                slot["texture"] = serde_json::json!({
                    "bind": "texture",
                    "path": info.path,
                    "sampler": {
                        "filter": info.filter,
                        "addressX": info.address_x,
                        "addressY": info.address_y,
                        "group": info.group,
                        "lodBias": info.lod_bias,
                    }
                });
            }
        }
    }

    // Patch uniforms.scalars & uniforms.vectors, then re-evaluate preshaders into uniforms.values.
    let mut new_scalars: Vec<f64> = mat.uniforms.scalars.iter().map(|s| s.value).collect();
    if let Some(arr) = hdr.pointer_mut("/uniforms/scalars").and_then(serde_json::Value::as_array_mut) {
        for (i, item) in arr.iter_mut().enumerate() {
            if let Some(name) = item.get("name").and_then(serde_json::Value::as_str)
                && let Some(val) = find_ue_scalar(mi, name)
            {
                item["value"] = serde_json::json!(val);
                if let Some(slot) = new_scalars.get_mut(i) {
                    *slot = val;
                }
            }
        }
    }

    let mut new_vectors: Vec<[f64; 4]> = mat.uniforms.vectors.iter().map(|v| v.value).collect();
    if let Some(arr) = hdr.pointer_mut("/uniforms/vectors").and_then(serde_json::Value::as_array_mut) {
        for (i, item) in arr.iter_mut().enumerate() {
            if let Some(name) = item.get("name").and_then(serde_json::Value::as_str)
                && let Some(val) = find_ue_vector(mi, name)
            {
                item["value"] = serde_json::json!(val);
                if let Some(slot) = new_vectors.get_mut(i) {
                    *slot = val;
                }
            }
        }
    }

    // Re-evaluate donor preshaders with the patched scalars and vectors.
    let inputs = PatchedInputs { mat: &mat, scalars: &new_scalars, vectors: &new_vectors };
    if let Ok(rows) = mat.uniform_rows(&inputs) {
        let flat: Vec<f64> = rows.into_iter().flatten().collect();
        hdr["uniforms"]["values"] = serde_json::json!(flat);
    }

    let new_header = serde_json::to_vec(&hdr).map_err(|e| format!("{}: serialize header: {e}", mi.path))?;
    Ok(write_json_bin(MATERIAL_MAGIC, &new_header, &[body], &[BodyRef { offset: 0, length: body.len() }]))
}

#[cfg(test)]
mod tests {
    use mvs_iostore::assets::MaterialOverrides;
    use mvs_material::material::{Entry, TextureBind};

    use super::*;

    fn synthetic_donor_mvmt() -> Vec<u8> {
        // Minimal valid MVMT with 1 vector preshader reading vector param 0 (opcode 0x04, index 0u16)
        // and 1 scalar preshader reading scalar param 0 (opcode 0x03, index 0u16).
        let preshader: Vec<u8> = vec![
            0x04, 0x00, 0x00, // vector param 0 (bytes 0..3)
            0x03, 0x00, 0x00, // scalar param 0 (bytes 3..6)
        ];
        let hbytes = format!(
            r#"{{
                "kind": "material",
                "version": 1,
                "material": "/Game/Beta/MI_Donor.MI_Donor",
                "base": "/Game/Beta/M_CharMaster.M_CharMaster",
                "shaderMap": "0000000000000000000000000000000000000000",
                "qualityLevel": 0,
                "featureLevel": 3,
                "domain": "MD_Surface",
                "blend": "BLEND_Opaque",
                "shadingModel": "MSM_DefaultLit",
                "shadingModels": 2,
                "twoSided": false,
                "opacityMaskClipValue": 0.3333,
                "ditheredLODTransition": false,
                "castDynamicShadowAsMasked": false,
                "translucencyLightingMode": "TLM_VolumetricNonDirectional",
                "decalBlendMode": "DBM_Translucent",
                "disableDepthTest": false,
                "responsiveAA": false,
                "translucencyVertexFog": true,
                "separateTranslucency": true,
                "allowTranslucentCustomDepthWrites": false,
                "usedSceneTextures": 0,
                "usedDBufferTextures": 0,
                "compilationFlags": [0, 0],
                "uniforms": {{
                    "layoutName": "Material",
                    "size": 32,
                    "resources": [],
                    "vectorPreshaders": [[0, 3]],
                    "scalarPreshaders": [[3, 3]],
                    "preshaderNames": [],
                    "scalars": [{{ "name": "Roughness", "value": 0.5 }}],
                    "vectors": [{{ "name": "TintColor", "value": [1.0, 1.0, 1.0, 1.0] }}],
                    "textures": [{{
                        "name": "BaseColorMap",
                        "type": "2d",
                        "textureIndex": 0,
                        "samplerSource": 0,
                        "texture": {{ "bind": "white", "missing": null }}
                    }}],
                    "values": [1.0, 1.0, 1.0, 1.0, 0.5, 0.0, 0.0, 0.0]
                }},
                "collections": [],
                "codes": [],
                "params": [],
                "shaders": {{ "offset": 0, "length": 0 }},
                "preshader": {{ "offset": 0, "length": {} }}
            }}"#,
            preshader.len()
        )
        .into_bytes();
        write_json_bin(
            MATERIAL_MAGIC,
            &hbytes,
            &[preshader.as_slice()],
            &[BodyRef { offset: 0, length: preshader.len() }],
        )
    }

    #[test]
    fn reparents_ue5_material_onto_donor_and_reevaluates_preshaders() {
        let donor = synthetic_donor_mvmt();
        let mut mi = UeMaterialInstance {
            path: "/Game/Characters/Marceline/MI_Marceline.MI_Marceline".into(),
            parent: Some("/Game/Relaunch/M_UE5Master.M_UE5Master".into()),
            textures: IndexMap::new(),
            scalars: IndexMap::new(),
            vectors: IndexMap::new(),
            overrides: MaterialOverrides {
                blend_mode: Some("BLEND_Masked".into()),
                shading_model: None,
                two_sided: Some(true),
                opacity_mask_clip_value: Some(0.5),
            },
        };
        mi.textures.insert("Albedo".into(), "/Game/Characters/Marceline/T_Marceline_D.T_Marceline_D".into());
        mi.scalars.insert("Roughness".into(), 0.25);
        mi.vectors.insert("TintColor".into(), [0.8, 0.1, 0.2, 1.0]);

        let mut tex_map = IndexMap::new();
        tex_map.insert(
            "/game/characters/marceline/t_marceline_d.t_marceline_d".into(),
            TextureInfo::default_2d("/Game/Characters/Marceline/T_Marceline_D.T_Marceline_D".into(), 2048, 2048),
        );

        let out = reparent_ue_material(&donor, &mi, &tex_map).unwrap();
        let Entry::Material(decoded) = Entry::decode(&out, &mi.path).unwrap() else {
            panic!("expected Material entry");
        };
        assert_eq!(decoded.path, mi.path);
        assert!(decoded.state.two_sided);
        assert_eq!(decoded.state.blend, "BLEND_Masked");
        // Texture alias Albedo matched donor BaseColorMap
        match &decoded.uniforms.textures[0].texture {
            TextureBind::Texture { path, .. } => {
                assert_eq!(path, "/Game/Characters/Marceline/T_Marceline_D.T_Marceline_D");
            }
            other => panic!("expected TextureBind::Texture, got {other:?}"),
        }
        // Preshader re-evaluation updated uniforms.values from patched vector + scalar!
        assert!((decoded.uniforms.values[0] - 0.8).abs() < 1e-5);
        assert!((decoded.uniforms.values[1] - 0.1).abs() < 1e-5);
        assert!((decoded.uniforms.values[4] - 0.25).abs() < 1e-5);
    }
}
