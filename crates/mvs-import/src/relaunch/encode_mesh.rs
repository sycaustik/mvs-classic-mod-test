//! Encodes a UE5 [`UeSkeletalMesh`] into MVS Classic's native `MVM1` container format, remapping per-section bone
//! indices onto the reference skeleton, converting UE5 16-bit bone weights to normalized `u8` weights, and clamping
//! meshes with >8 influences per vertex to their top 8 normalized influences.

use mvs_iostore::assets::{UeSkelMeshLod, UeSkeletalMesh};
use mvs_uasset::typed::f32_dotnet;
use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};

use crate::jsonbin::{json_bin, lay_out_body};
use crate::kinds::mesh::MESH_MAGIC;
use crate::kinds::skeleton::SkeletonEntry;
use crate::relaunch::encode_skeleton::skeleton_entry_from_ue;

#[derive(Serialize)]
struct Bounds {
    origin: [f64; 3],
    extent: [f64; 3],
    radius: f64,
}

#[derive(Serialize)]
struct Slot {
    name: String,
    material: Option<String>,
}

#[derive(Serialize)]
struct Stream {
    offset: usize,
    length: usize,
    format: &'static str,
}

struct Streams(Vec<(String, Stream)>);

impl Serialize for Streams {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

#[derive(Serialize)]
struct IndexRef {
    offset: usize,
    length: usize,
    format: &'static str,
    count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Section {
    slot: i32,
    first: i32,
    count: i64,
    min_vertex: i32,
    max_vertex: i32,
    max_influences: i32,
    cast_shadow: bool,
    disabled: bool,
    cloth: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Lod {
    screen_size: f64,
    vertices: i32,
    sections: Vec<Section>,
    streams: Streams,
    index: IndexRef,
}

#[derive(Serialize)]
struct Header {
    path: String,
    class: &'static str,
    bounds: Bounds,
    slots: Vec<Slot>,
    skeleton: SkeletonEntry,
    lods: Vec<Lod>,
}

/// Encodes a parsed UE5 skeletal mesh into an `MVM1` container readable by `mvs-render`.
pub fn encode_ue_skeletal_mesh(mesh: &UeSkeletalMesh) -> Result<Vec<u8>, String> {
    if mesh.lods.is_empty() {
        return Err(format!("{}: SkeletalMesh has no cooked LODs", mesh.path));
    }
    let skeleton = skeleton_entry_from_ue(&mesh.path, &mesh.ref_skeleton)?;
    let bones = skeleton.bones.len();

    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut add_part = |bytes: Vec<u8>| -> usize {
        parts.push(bytes);
        parts.len() - 1
    };

    struct LodPlan {
        screen_size: f64,
        vertices: i32,
        sections: Vec<Section>,
        streams: Vec<(String, &'static str, usize)>,
        index: (usize, &'static str, usize),
    }

    let mut lod_plans = Vec::with_capacity(mesh.lods.len());
    for (li, lod) in mesh.lods.iter().enumerate() {
        let n = lod.position.vertices;
        if lod.vertex.vertices != n {
            return Err(format!(
                "{}: LOD {li}: {n} positions != {} tangent/UV vertices",
                mesh.path, lod.vertex.vertices
            ));
        }

        let mut streams: Vec<(String, &'static str, usize)> = Vec::new();
        streams.push(("position".into(), "f32x3", add_part(lod.position.data.clone())));

        let (tan_fmt, tan_x, tan_z) = split_tangents(&mesh.path, li, lod)?;
        streams.push(("tangentX".into(), tan_fmt, add_part(tan_x)));
        streams.push(("tangentZ".into(), tan_fmt, add_part(tan_z)));

        let uv_fmt = if lod.vertex.full_precision_uvs { "f32x2" } else { "f16x2" };
        for c in 0..lod.vertex.tex_coords {
            streams.push((format!("uv{c}"), uv_fmt, add_part(extract_uv_channel(&mesh.path, li, lod, c)?)));
        }

        if let Some(color) = &lod.color
            && !color.data.is_empty()
        {
            if color.vertices != n {
                return Err(format!("{}: LOD {li}: {n} vertices != {} colors", mesh.path, color.vertices));
            }
            streams.push(("color".into(), "unorm8x4", add_part(swizzle_bgra_rgba(&color.data))));
        }

        let skin = build_skin_streams(&mesh.path, li, lod, bones)?;
        for (si, (j, w)) in skin.joints.into_iter().zip(skin.weights).enumerate() {
            streams.push((format!("joints{si}"), skin.format, add_part(j)));
            streams.push((format!("weights{si}"), "unorm8x4", add_part(w)));
        }

        let idx_fmt = if lod.index.is32 { "u32" } else { "u16" };
        let idx_part = add_part(lod.index.data.clone());

        let sections = lod
            .sections
            .iter()
            .map(|s| Section {
                slot: s.material_index,
                first: s.base_index,
                count: i64::from(s.num_triangles) * 3,
                min_vertex: s.base_vertex_index,
                max_vertex: s.base_vertex_index + s.num_vertices.saturating_sub(1),
                max_influences: s.max_bone_influences.min(8),
                cast_shadow: s.cast_shadow,
                disabled: s.disabled,
                cloth: s.cloth,
            })
            .collect();

        lod_plans.push(LodPlan {
            screen_size: f32_dotnet(lod.screen_size),
            vertices: i32::try_from(n).map_err(|_| format!("{}: LOD {li}: vertex count overflow", mesh.path))?,
            sections,
            streams,
            index: (idx_part, idx_fmt, lod.index.count),
        });
    }

    let (refs, _) = lay_out_body(&parts);
    let lods = lod_plans
        .into_iter()
        .map(|p| {
            let streams = p
                .streams
                .into_iter()
                .map(|(name, format, at)| (name, Stream { offset: refs[at].offset, length: refs[at].length, format }))
                .collect();
            let (at, format, count) = p.index;
            Lod {
                screen_size: p.screen_size,
                vertices: p.vertices,
                sections: p.sections,
                streams: Streams(streams),
                index: IndexRef { offset: refs[at].offset, length: refs[at].length, format, count },
            }
        })
        .collect();

    let header = Header {
        path: mesh.path.clone(),
        class: "SkeletalMesh",
        bounds: Bounds {
            origin: mesh.bounds.origin.map(f32_dotnet),
            extent: mesh.bounds.extent.map(f32_dotnet),
            radius: f32_dotnet(mesh.bounds.radius),
        },
        slots: mesh
            .materials
            .iter()
            .map(|m| Slot { name: m.slot_name.clone(), material: m.material.clone() })
            .collect(),
        skeleton,
        lods,
    };

    json_bin(MESH_MAGIC, &header, &parts, &refs).map_err(|e| format!("{}: MVM1 encode: {e}", mesh.path))
}

fn split_tangents(path: &str, li: usize, lod: &UeSkelMeshLod) -> Result<(&'static str, Vec<u8>, Vec<u8>), String> {
    let half = if lod.vertex.high_precision_tangents { 8usize } else { 4usize };
    let stride = half * 2;
    let n = lod.vertex.vertices;
    let need = n.checked_mul(stride).ok_or_else(|| format!("{path}: LOD {li}: tangent size overflow"))?;
    if lod.vertex.tangents.len() < need {
        return Err(format!("{path}: LOD {li}: tangent buffer truncated"));
    }
    let mut tx = Vec::with_capacity(n * half);
    let mut tz = Vec::with_capacity(n * half);
    for v in 0..n {
        let base = v * stride;
        tx.extend_from_slice(&lod.vertex.tangents[base..base + half]);
        tz.extend_from_slice(&lod.vertex.tangents[base + half..base + stride]);
    }
    Ok((if lod.vertex.high_precision_tangents { "snorm16x4" } else { "snorm8x4" }, tx, tz))
}

fn extract_uv_channel(path: &str, li: usize, lod: &UeSkelMeshLod, channel: usize) -> Result<Vec<u8>, String> {
    let elem = if lod.vertex.full_precision_uvs { 8usize } else { 4usize };
    let channels = lod.vertex.tex_coords;
    if channels > 16 {
        return Err(format!("{path}: LOD {li}: implausible UV channel count {channels}"));
    }
    let n = lod.vertex.vertices;
    let stride = channels * elem;
    let need = n.checked_mul(stride).ok_or_else(|| format!("{path}: LOD {li}: UV size overflow"))?;
    if lod.vertex.uvs.len() < need {
        return Err(format!("{path}: LOD {li}: UV buffer truncated"));
    }
    let mut out = Vec::with_capacity(n * elem);
    for v in 0..n {
        let off = v * stride + channel * elem;
        out.extend_from_slice(&lod.vertex.uvs[off..off + elem]);
    }
    Ok(out)
}

fn swizzle_bgra_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = bgra.to_vec();
    for px in out.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    out
}

struct SkinStreams {
    format: &'static str,
    joints: Vec<Vec<u8>>,
    weights: Vec<Vec<u8>>,
}

/// Converts UE5 per-vertex skin weights (fixed or variable, 8-bit or 16-bit indices, 8-bit or 16-bit weights) into
/// MVS Classic's 1 or 2 `joints`/`weights` streams (4 influences per stream, `u8` weights normalized to 255).
fn build_skin_streams(path: &str, li: usize, lod: &UeSkelMeshLod, bones: usize) -> Result<SkinStreams, String> {
    let w = &lod.weights;
    let n = lod.position.vertices;
    if w.vertices != n {
        return Err(format!("{path}: LOD {li}: {n} vertices != {} skin weight vertices", w.vertices));
    }
    if n > 4_000_000 || w.max_bone_influences > 64 {
        return Err(format!(
            "{path}: LOD {li}: implausible skin weight dimensions ({n} verts, {} max influences)",
            w.max_bone_influences
        ));
    }

    let capped_max = w.max_bone_influences.clamp(1, 8);
    let stream_count = if capped_max > 4 { 2 } else { 1 };
    let wide = bones > 256;
    let jw = if wide { 2 } else { 1 };
    let mut joints = vec![vec![0u8; n * 4 * jw]; stream_count];
    let mut weights = vec![vec![0u8; n * 4]; stream_count];

    let isz = if w.use_16bit_bone_index { 2 } else { 1 };
    let wsz = if w.use_16bit_bone_weight { 2 } else { 1 };
    let per_fixed = w.max_bone_influences * (isz + wsz);

    let mut covered = 0usize;
    for (si, sec) in lod.sections.iter().enumerate() {
        let base_v = usize::try_from(sec.base_vertex_index)
            .map_err(|_| format!("{path}: LOD {li}: section {si} negative BaseVertexIndex"))?;
        let count_v = usize::try_from(sec.num_vertices)
            .map_err(|_| format!("{path}: LOD {li}: section {si} negative NumVertices"))?;
        if base_v != covered || base_v.checked_add(count_v).is_none_or(|end| end > n) {
            return Err(format!(
                "{path}: LOD {li}: section {si} vertex range {base_v}..{} invalid for {n}",
                base_v.saturating_add(count_v)
            ));
        }

        for v in base_v..base_v + count_v {
            let (off, cnt) = if let Some(lookup) = &w.lookup {
                let &e = lookup
                    .get(v)
                    .ok_or_else(|| format!("{path}: LOD {li}: lookup index {v} out of range ({})", lookup.len()))?;
                ((e >> 8) as usize, (e & 0xFF) as usize)
            } else {
                (v * per_fixed, w.max_bone_influences)
            };
            if cnt > 64 {
                return Err(format!("{path}: LOD {li}: vertex {v} implausible influence count {cnt}"));
            }

            let mut pairs: Vec<(u16, u16)> = Vec::with_capacity(cnt);
            for k in 0..cnt {
                let raw_idx = if isz == 2 {
                    let b = w
                        .data
                        .get(off + 2 * k..off + 2 * k + 2)
                        .ok_or_else(|| format!("{path}: LOD {li}: vertex {v} bone index out of bounds"))?;
                    usize::from(u16::from_le_bytes([b[0], b[1]]))
                } else {
                    usize::from(w.data.get(off + k).copied().unwrap_or(0))
                };
                let raw_wt = if wsz == 2 {
                    let wb = w
                        .data
                        .get(off + cnt * isz + 2 * k..off + cnt * isz + 2 * k + 2)
                        .ok_or_else(|| format!("{path}: LOD {li}: vertex {v} 16-bit weight out of bounds"))?;
                    u16::from_le_bytes([wb[0], wb[1]])
                } else {
                    let wt8 = w.data.get(off + cnt * isz + k).copied().unwrap_or(0);
                    u16::from(wt8) * 257
                };

                let bone = match sec.bone_map.get(raw_idx) {
                    Some(&b) => b,
                    None if raw_wt != 0 => {
                        return Err(format!(
                            "{path}: LOD {li}: vertex {v} section bone {raw_idx} past BoneMap len {}",
                            sec.bone_map.len()
                        ));
                    }
                    None => 0,
                };
                let bone_u = usize::try_from(bone).unwrap_or(usize::MAX);
                if bone_u >= bones {
                    return Err(format!("{path}: LOD {li}: section {si} maps to bone {bone} >= {bones}"));
                }
                if raw_wt > 0 {
                    pairs.push((bone as u16, raw_wt));
                }
            }

            // If UE5 mesh had >8 influences, keep the 8 strongest and renormalize.
            if pairs.len() > stream_count * 4 {
                pairs.sort_by_key(|a| std::cmp::Reverse(a.1));
                pairs.truncate(stream_count * 4);
            }

            let norm_u8 = normalize_weights_u8(&pairs);
            for (k, (&(bone, _), &wt8)) in pairs.iter().zip(&norm_u8).enumerate() {
                let at = v * 4 + (k & 3);
                let jbuf = &mut joints[k >> 2];
                if wide {
                    jbuf[at * 2..at * 2 + 2].copy_from_slice(&bone.to_le_bytes());
                } else {
                    jbuf[at] = bone as u8;
                }
                weights[k >> 2][at] = wt8;
            }
        }
        covered += count_v;
    }

    if covered != n {
        return Err(format!("{path}: LOD {li}: sections cover {covered} of {n} vertices"));
    }
    Ok(SkinStreams { format: if wide { "u16x4" } else { "u8x4" }, joints, weights })
}

/// Converts `u16` weights (`0..=65535`) into `u8` weights summing exactly to `255` when non-empty.
fn normalize_weights_u8(pairs: &[(u16, u16)]) -> Vec<u8> {
    if pairs.is_empty() {
        return Vec::new();
    }
    let total: u64 = pairs.iter().map(|&(_, w)| u64::from(w)).sum();
    if total == 0 {
        return vec![0; pairs.len()];
    }
    let mut out: Vec<u8> = pairs.iter().map(|&(_, w)| ((u64::from(w) * 255 + total / 2) / total) as u8).collect();
    let sum: i32 = out.iter().map(|&v| i32::from(v)).sum();
    let diff = 255 - sum;
    if diff != 0
        && let Some((max_i, _)) = out.iter().enumerate().max_by_key(|&(_, v)| *v)
    {
        let adjusted = (i32::from(out[max_i]) + diff).clamp(0, 255);
        out[max_i] = adjusted as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use mvs_iostore::assets::{
        UeBoxSphereBounds, UeIndexBuffer, UePositionBuffer, UeReferenceSkeleton, UeSkelMeshSection, UeSkeletalMaterial,
        UeSkinWeightBuffer, UeStaticVertexBuffer,
    };

    use super::*;

    #[test]
    fn encodes_ue5_16bit_weighted_skeletal_mesh_to_mvm1() {
        let mut wdata = Vec::new();
        // 3 vertices, 2 influences each: bone 0 = 49151 (~75%), bone 1 = 16384 (~25%)
        for _ in 0..3 {
            wdata.push(0); // local bone 0 -> ref bone 1
            wdata.push(1); // local bone 1 -> ref bone 0
            wdata.extend_from_slice(&49151u16.to_le_bytes());
            wdata.extend_from_slice(&16384u16.to_le_bytes());
        }
        let mesh = UeSkeletalMesh {
            path: "/Game/Characters/Marceline/SKM_Marceline.SKM_Marceline".into(),
            bounds: UeBoxSphereBounds { origin: [0.0, 0.0, 90.0], extent: [40.0, 40.0, 90.0], radius: 100.0 },
            materials: vec![UeSkeletalMaterial {
                slot_name: "Body".into(),
                material: Some("/Game/Characters/Marceline/MI_Marceline.MI_Marceline".into()),
            }],
            ref_skeleton: UeReferenceSkeleton {
                bones: vec!["root".into(), "pelvis".into()],
                parents: vec![-1, 0],
                pose: vec![0.0; 20],
            },
            lods: vec![UeSkelMeshLod {
                screen_size: 1.0,
                required_bones: vec![0, 1],
                active_bone_indices: vec![0, 1],
                sections: vec![UeSkelMeshSection {
                    material_index: 0,
                    base_index: 0,
                    num_triangles: 1,
                    recompute_tangent: false,
                    cast_shadow: true,
                    base_vertex_index: 0,
                    bone_map: vec![1, 0], // swapped order to verify remapping!
                    num_vertices: 3,
                    max_bone_influences: 2,
                    cloth: false,
                    disabled: false,
                }],
                index: UeIndexBuffer {
                    is32: false,
                    count: 3,
                    data: [0u16, 1, 2].into_iter().flat_map(u16::to_le_bytes).collect(),
                },
                position: UePositionBuffer { vertices: 3, data: vec![0u8; 36] },
                vertex: UeStaticVertexBuffer {
                    tex_coords: 1,
                    vertices: 3,
                    full_precision_uvs: false,
                    high_precision_tangents: false,
                    tangents: vec![0u8; 24],
                    uvs: vec![0u8; 12],
                },
                weights: UeSkinWeightBuffer {
                    variable_bones_per_vertex: false,
                    max_bone_influences: 2,
                    num_bones: 2,
                    vertices: 3,
                    use_16bit_bone_index: false,
                    use_16bit_bone_weight: true,
                    data: wdata,
                    lookup: None,
                },
                color: None,
            }],
        };

        let bytes = encode_ue_skeletal_mesh(&mesh).unwrap();
        assert_eq!(&bytes[0..4], MESH_MAGIC);
        let hlen = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let hdr: serde_json::Value = serde_json::from_slice(&bytes[8..8 + hlen]).unwrap();
        assert_eq!(hdr["class"], "SkeletalMesh");
        assert_eq!(hdr["lods"][0]["vertices"], 3);
        let body_at = (8 + hlen + 15) & !15;
        let j0_off = hdr["lods"][0]["streams"]["joints0"]["offset"].as_u64().unwrap() as usize;
        let w0_off = hdr["lods"][0]["streams"]["weights0"]["offset"].as_u64().unwrap() as usize;
        // Local bones [0, 1] remapped via bone_map [1, 0] -> ref bones [1, 0, 0, 0]
        assert_eq!(&bytes[body_at + j0_off..body_at + j0_off + 4], &[1, 0, 0, 0]);
        // Normalized u8 weights sum to 255: ~191 + ~64 = 255
        let w0 = &bytes[body_at + w0_off..body_at + w0_off + 4];
        assert_eq!(u16::from(w0[0]) + u16::from(w0[1]), 255);
        assert_eq!((w0[2], w0[3]), (0, 0));
    }
}
