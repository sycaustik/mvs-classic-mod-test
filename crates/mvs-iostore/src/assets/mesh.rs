//! UE5 `USkeletalMesh` cooked render data parser (`FReferenceSkeleton`, `FSkeletalMaterial`, `FSkeletalMeshLODRenderData`,
//! positions, tangents, UVs, colors, indices, and 8-bit/16-bit skin weights), supporting both inlined LODs and
//! streamed IoStore `.ubulk` LODs.

use crate::assets::bulk::{
    StripFlags, UeBoxSphereBounds, read_bulk_array, read_bulk_data, read_fname, resolve_bulk_bytes_in_pkg,
    skip_fixed_array,
};
use crate::assets::skeleton::{UeReferenceSkeleton, read_reference_skeleton};
use crate::container::IoStoreSet;
use crate::props::{PropContext, UeValue, read_export_object};
use crate::toc::Reader;
use crate::zen::ZenPackageHeader;
use crate::{IoStoreError, Result};

/// Format flags distinguishing UE 5.0–5.4 `USkeletalMesh` serialization variants.
#[derive(Clone, Copy, Debug)]
pub struct MeshReadOptions {
    /// UE 5.0+ `FSkelMeshRenderSection::bVisibleInRayTracing` (u32 bool after `bCastShadow`).
    pub has_visible_in_ray_tracing: bool,
    /// UE 5.0+ `ClothMappingDataLODs` stored as `TArray<TArray<FMeshToMeshVertData>>` (vs UE4 1D array).
    pub cloth_mapping_lods_2d: bool,
    /// UE 5.1+ `FSkeletalMaterial::OverlayMaterialInterface` (optional extra `FPackageIndex`).
    pub material_has_overlay_interface: bool,
    /// UE 5.0+ `FSkinWeightVertexBuffer::bUse16BitBoneWeight` flag after `bUse16BitBoneIndex`.
    pub has_16bit_bone_weights_flag: bool,
    /// UE 5.0+ `FSkeletalMeshLODRenderData::bIsLODCookedOut` (u8 bool) preceding `bInlined` (u8 bool).
    pub has_lod_cooked_out_flag: bool,
}

impl Default for MeshReadOptions {
    fn default() -> Self {
        Self {
            has_visible_in_ray_tracing: true,
            cloth_mapping_lods_2d: true,
            material_has_overlay_interface: false,
            has_16bit_bone_weights_flag: false,
            has_lod_cooked_out_flag: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeSkeletalMaterial {
    pub slot_name: String,
    pub material: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeSkelMeshSection {
    pub material_index: i32,
    pub base_index: i32,
    pub num_triangles: i32,
    pub recompute_tangent: bool,
    pub cast_shadow: bool,
    pub base_vertex_index: i32,
    pub bone_map: Vec<i32>,
    pub num_vertices: i32,
    pub max_bone_influences: i32,
    pub cloth: bool,
    pub disabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UePositionBuffer {
    pub vertices: usize,
    /// `vertices * 12` bytes (`f32x3` cm, UE space).
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeStaticVertexBuffer {
    pub tex_coords: usize,
    pub vertices: usize,
    pub full_precision_uvs: bool,
    pub high_precision_tangents: bool,
    /// `vertices * (8 | 16)` bytes interleaved `TangentX`, `TangentZ`.
    pub tangents: Vec<u8>,
    /// `vertices * tex_coords * (4 | 8)` bytes interleaved UV channels.
    pub uvs: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeColorBuffer {
    pub vertices: usize,
    /// `vertices * 4` bytes (`FColor` B, G, R, A as cooked).
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeIndexBuffer {
    pub is32: bool,
    pub count: usize,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeSkinWeightBuffer {
    pub variable_bones_per_vertex: bool,
    pub max_bone_influences: usize,
    pub num_bones: usize,
    pub vertices: usize,
    pub use_16bit_bone_index: bool,
    pub use_16bit_bone_weight: bool,
    pub data: Vec<u8>,
    pub lookup: Option<Vec<u32>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeSkelMeshLod {
    pub screen_size: f32,
    pub required_bones: Vec<i32>,
    pub active_bone_indices: Vec<i32>,
    pub sections: Vec<UeSkelMeshSection>,
    pub index: UeIndexBuffer,
    pub position: UePositionBuffer,
    pub vertex: UeStaticVertexBuffer,
    pub weights: UeSkinWeightBuffer,
    pub color: Option<UeColorBuffer>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UeSkeletalMesh {
    pub path: String,
    pub bounds: UeBoxSphereBounds,
    pub materials: Vec<UeSkeletalMaterial>,
    pub ref_skeleton: UeReferenceSkeleton,
    pub lods: Vec<UeSkelMeshLod>,
}

/// Parses export `export_idx` of a Zen package chunk as a cooked UE5 `USkeletalMesh`.
pub fn read_skeletal_mesh(
    raw: &[u8],
    export_idx: usize,
    cx: &PropContext<'_>,
    package_id: u64,
    set: Option<&IoStoreSet>,
    opts: MeshReadOptions,
) -> Result<UeSkeletalMesh> {
    let slice = cx.hdr.export_data_slice(raw, export_idx)?;
    let obj = read_export_object(raw, export_idx, cx)?;
    let path = cx.hdr.export_object_path(export_idx, cx.global);

    let has_vertex_colors = obj.props.get("bHasVertexColors").and_then(UeValue::as_bool).unwrap_or(false);
    let lod_screen_sizes: Vec<f32> = obj
        .props
        .get("LODInfo")
        .and_then(UeValue::as_array)
        .map(|arr| {
            arr.iter()
                .map(|item| {
                    item.as_struct()
                        .and_then(|s| s.get("ScreenSize"))
                        .and_then(UeValue::as_struct)
                        .and_then(|p| p.get("Default"))
                        .and_then(UeValue::as_f64)
                        .unwrap_or(0.0) as f32
                })
                .collect()
        })
        .unwrap_or_default();

    let mut r = Reader::new(slice);
    r.pos = obj.tail_offset;

    let _strip = StripFlags::read(&mut r)?;
    let bounds = UeBoxSphereBounds::read(&mut r, cx.lwc_doubles)?;

    let mat_count = usize::try_from(r.i32()?)
        .map_err(|_| IoStoreError::Format(format!("{path}: negative SkeletalMaterials count")))?;
    if mat_count > 4096 || mat_count.checked_mul(32).is_none_or(|n| n > r.remaining()) {
        return Err(IoStoreError::Format(format!(
            "{path}: implausible SkeletalMaterials count {mat_count} (remaining {}B)",
            r.remaining()
        )));
    }
    let mut materials = Vec::with_capacity(mat_count);
    for _ in 0..mat_count {
        let mat_idx = r.i32()?;
        let material = cx.hdr.resolve_fpackage_index(mat_idx, cx.global);
        let slot_name = read_fname(&mut r, cx.hdr, cx.global)?;
        if r.bool_u32()? {
            let _imported_slot = read_fname(&mut r, cx.hdr, cx.global)?;
        }
        // FMeshUVChannelInfo: bInitialized(4) + bOverrideDensities(4) + LocalUVDensities[4](16)
        r.skip(24)?;
        if opts.material_has_overlay_interface {
            let _overlay = r.i32()?;
        }
        materials.push(UeSkeletalMaterial { slot_name, material });
    }

    let ref_skeleton = read_reference_skeleton(&mut r, cx.hdr, cx.global, cx.lwc_doubles)?;

    let cooked = r.bool_u32()?;
    if !cooked {
        return Err(IoStoreError::Format(format!("{path}: SkeletalMesh is not cooked")));
    }

    let lod_count =
        usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{path}: negative LODRenderData count")))?;
    if lod_count > 32 {
        return Err(IoStoreError::Format(format!("{path}: implausible LODRenderData count {lod_count}")));
    }
    let mut lods = Vec::with_capacity(lod_count);
    for li in 0..lod_count {
        match read_lod_render_data(&mut r, &path, li, has_vertex_colors, package_id, set, (raw, cx.hdr), opts) {
            Ok(Some(mut lod)) => {
                lod.screen_size = lod_screen_sizes.get(li).copied().unwrap_or(0.0);
                lods.push(lod);
            }
            Ok(None) => {}
            Err(_) if !lods.is_empty() => break,
            Err(e) => return Err(e),
        }
    }

    Ok(UeSkeletalMesh { path, bounds, materials, ref_skeleton, lods })
}

#[allow(clippy::too_many_arguments)]
fn read_lod_render_data(
    r: &mut Reader<'_>,
    path: &str,
    li: usize,
    has_vertex_colors: bool,
    package_id: u64,
    set: Option<&IoStoreSet>,
    pkg: (&[u8], &ZenPackageHeader),
    opts: MeshReadOptions,
) -> Result<Option<UeSkelMeshLod>> {
    let strip = StripFlags::read(r)?;

    if opts.has_lod_cooked_out_flag {
        // UE 5.0+ FSkeletalMeshLODRenderData::SerializeRenderItem (new cooked format):
        // bIsLODCookedOut (bool_u32), bInlined (bool_u32), RequiredBones, then when !av_stripped && !cooked_out:
        // Sections, ActiveBoneIndices, BuffersSize (u32), and either inlined SerializeStreamedData or
        // FBulkData (containing SerializeStreamedData) followed by SerializeAvailabilityInfo.
        let cooked_out = r.bool_u32()?;
        let inlined = r.bool_u32()?;
        let required_bones = read_u16_vec(r, path, "RequiredBones")?;
        if strip.av_stripped() || cooked_out {
            return Ok(None);
        }

        let sec_count = usize::try_from(r.i32()?)
            .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative section count")))?;
        if sec_count > 4096 || sec_count.checked_mul(32).is_none_or(|n| n > r.remaining()) {
            return Err(IoStoreError::Format(format!(
                "{path}: LOD {li}: implausible section count {sec_count} (remaining {}B)",
                r.remaining()
            )));
        }
        let mut sections = Vec::with_capacity(sec_count);
        for _ in 0..sec_count {
            sections.push(read_render_section(r, path, li, opts)?);
        }
        let has_cloth = sections.iter().any(|s| s.cloth);
        let active_bone_indices = read_u16_vec(r, path, "ActiveBoneIndices")?;
        let _buffers_size = r.u32()?;

        let (index, position, vertex, weights, color) = if inlined {
            read_streamed_lod_buffers(r, path, li, has_vertex_colors, opts)?
        } else {
            let (bhdr, place) = read_bulk_data(r, Some(pkg.1))?;
            if bhdr.element_count <= 0 {
                return Ok(None);
            }
            let streamed_bytes = resolve_bulk_bytes_in_pkg(&place, package_id, set, Some(pkg))?;
            let mut sr = Reader::new(&streamed_bytes);
            let bufs = read_streamed_lod_buffers(&mut sr, path, li, has_vertex_colors, opts)?;
            skip_availability_info(r, has_cloth, opts)?;
            bufs
        };
        return Ok(Some(UeSkelMeshLod {
            screen_size: 0.0,
            required_bones,
            active_bone_indices,
            sections,
            index,
            position,
            vertex,
            weights,
            color,
        }));
    }

    // Legacy UE4 SerializeRenderItem_Legacy path.
    let sec_count = usize::try_from(r.i32()?)
        .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative section count")))?;
    if sec_count > 4096 || sec_count.checked_mul(32).is_none_or(|n| n > r.remaining()) {
        return Err(IoStoreError::Format(format!(
            "{path}: LOD {li}: implausible section count {sec_count} (remaining {}B)",
            r.remaining()
        )));
    }
    let mut sections = Vec::with_capacity(sec_count);
    for _ in 0..sec_count {
        sections.push(read_render_section(r, path, li, opts)?);
    }

    let index = read_multisize_index_container(r, path, li)?;
    let active_bone_indices = read_u16_vec(r, path, "ActiveBoneIndices")?;
    let required_bones = read_u16_vec(r, path, "RequiredBones")?;

    if strip.av_stripped() {
        return Ok(None);
    }

    let position = read_position_buffer(r, path, li)?;
    let vertex = read_static_vertex_buffer(r, path, li)?;
    let weights = read_skin_weight_buffer(r, path, li, opts)?;
    let color = if has_vertex_colors { Some(read_color_buffer(r, path, li)?) } else { None };

    Ok(Some(UeSkelMeshLod {
        screen_size: 0.0,
        required_bones,
        active_bone_indices,
        sections,
        index,
        position,
        vertex,
        weights,
        color,
    }))
}

fn read_render_section(r: &mut Reader<'_>, path: &str, li: usize, opts: MeshReadOptions) -> Result<UeSkelMeshSection> {
    let strip = StripFlags::read(r)?;
    let material_index = i32::from(r.u16()?);
    let base_index = r.i32()?;
    let num_triangles = r.i32()?;
    let recompute_tangent = r.bool_u32()?;
    let _recompute_channel = r.u8()?;
    let cast_shadow = r.bool_u32()?;
    if opts.has_visible_in_ray_tracing {
        let _visible_rt = r.bool_u32()?;
    }
    let base_vertex_index = r.i32()?;

    let mut cloth = false;
    if opts.cloth_mapping_lods_2d {
        let lod_arrays = usize::try_from(r.i32()?)
            .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative ClothMappingDataLODs")))?;
        if lod_arrays.checked_mul(4).is_none_or(|n| n > r.remaining()) {
            return Err(IoStoreError::Format(format!(
                "{path}: LOD {li}: implausible ClothMappingDataLODs count {lod_arrays} (remaining {}B)",
                r.remaining()
            )));
        }
        for _ in 0..lod_arrays {
            let n = usize::try_from(r.i32()?)
                .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative ClothMappingData")))?;
            if n > 0 {
                cloth = true;
            }
            r.skip(n.checked_mul(64).ok_or_else(|| IoStoreError::Format("cloth mapping overflow".into()))?)?;
        }
    } else {
        let n = usize::try_from(r.i32()?)
            .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative ClothMappingData")))?;
        cloth = n > 0;
        r.skip(n.checked_mul(64).ok_or_else(|| IoStoreError::Format("cloth mapping overflow".into()))?)?;
    }

    let bone_map = read_u16_vec(r, path, "BoneMap")?;
    let num_vertices = r.i32()?;
    let max_bone_influences = r.i32()? & 0x7FFF_FFFF;
    let _correspond_cloth = r.i16()?;
    // FClothingSectionData: AssetGuid (16) + AssetLodIndex (4)
    r.skip(20)?;
    if !strip.class_stripped(1) {
        // FDuplicatedVerticesBuffer: DupVertData (u32[]) + DupVertIndexData (FIndexLengthPair: 8 bytes[])
        skip_fixed_array(r, 4, "DupVertData")?;
        skip_fixed_array(r, 8, "DupVertIndexData")?;
    }
    let disabled = r.bool_u32()?;

    Ok(UeSkelMeshSection {
        material_index,
        base_index,
        num_triangles,
        recompute_tangent,
        cast_shadow,
        base_vertex_index,
        bone_map,
        num_vertices,
        max_bone_influences,
        cloth,
        disabled,
    })
}

fn read_u16_vec(r: &mut Reader<'_>, path: &str, what: &str) -> Result<Vec<i32>> {
    let n = usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{path}: negative {what} count")))?;
    let raw = r.take(n.checked_mul(2).ok_or_else(|| IoStoreError::Format(format!("{what} overflow")))?)?;
    Ok(raw.as_chunks::<2>().0.iter().map(|&c| i32::from(u16::from_le_bytes(c))).collect())
}

fn read_multisize_index_container(r: &mut Reader<'_>, path: &str, li: usize) -> Result<UeIndexBuffer> {
    let data_size = r.u8()?;
    let is32 = match data_size {
        2 => false,
        4 => true,
        other => {
            return Err(IoStoreError::Format(format!("{path}: LOD {li}: invalid index DataSize {other}")));
        }
    };
    let (_elem, count, bytes) = read_bulk_array(r, Some(usize::from(data_size)), "FMultisizeIndexContainer")?;
    Ok(UeIndexBuffer { is32, count, data: bytes.to_vec() })
}

fn read_streamed_lod_buffers(
    r: &mut Reader<'_>,
    path: &str,
    li: usize,
    has_vertex_colors: bool,
    opts: MeshReadOptions,
) -> Result<(UeIndexBuffer, UePositionBuffer, UeStaticVertexBuffer, UeSkinWeightBuffer, Option<UeColorBuffer>)> {
    let _strip = StripFlags::read(r)?;
    let index = read_multisize_index_container(r, path, li)?;
    let position = read_position_buffer(r, path, li)?;
    let vertex = read_static_vertex_buffer(r, path, li)?;
    let weights = read_skin_weight_buffer(r, path, li, opts)?;
    let color = if has_vertex_colors { Some(read_color_buffer(r, path, li)?) } else { None };
    Ok((index, position, vertex, weights, color))
}

fn skip_availability_info(r: &mut Reader<'_>, has_cloth: bool, opts: MeshReadOptions) -> Result<()> {
    // FMultiSizeIndexContainer (5) + FStaticMeshVertexBuffer (16) + FPositionVertexBuffer (8)
    // + FColorVertexBuffer (8) + FSkinWeightVertexBuffer::MetadataSize (24 or 28)
    let skin_meta = if opts.has_16bit_bone_weights_flag { 28usize } else { 24usize };
    r.skip(5 + 16 + 8 + 8 + skin_meta)?;
    if has_cloth {
        let num =
            usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format("cloth availability count negative".into()))?;
        let cloth_bytes = num
            .checked_mul(12)
            .and_then(|n| n.checked_add(8))
            .ok_or_else(|| IoStoreError::Format("cloth availability overflow".into()))?;
        r.skip(cloth_bytes)?;
    }
    // FSkinWeightProfilesData::SerializeMetaData: TArray<FName> (8 bytes each)
    skip_fixed_array(r, 8, "SkinWeightProfilesMeta")?;
    Ok(())
}

fn read_position_buffer(r: &mut Reader<'_>, path: &str, li: usize) -> Result<UePositionBuffer> {
    let stride = r.i32()?;
    let vertices = usize::try_from(r.i32()?)
        .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative position count")))?;
    if stride != 12 {
        return Err(IoStoreError::Format(format!("{path}: LOD {li}: unsupported position stride {stride}")));
    }
    let (_, count, data) = read_bulk_array(r, Some(12), "FPositionVertexBuffer")?;
    if count != vertices {
        return Err(IoStoreError::Format(format!("{path}: LOD {li}: position buffer count {count} != {vertices}")));
    }
    Ok(UePositionBuffer { vertices, data: data.to_vec() })
}

fn read_static_vertex_buffer(r: &mut Reader<'_>, path: &str, li: usize) -> Result<UeStaticVertexBuffer> {
    let strip = StripFlags::read(r)?;
    let tex_coords = usize::try_from(r.i32()?)
        .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative NumTexCoords")))?;
    if tex_coords > 16 {
        return Err(IoStoreError::Format(format!("{path}: LOD {li}: implausible NumTexCoords {tex_coords}")));
    }
    let vertices = usize::try_from(r.i32()?)
        .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative NumVertices")))?;
    let full_precision_uvs = r.bool_u32()?;
    let high_precision_tangents = r.bool_u32()?;
    if strip.av_stripped() {
        return Ok(UeStaticVertexBuffer {
            tex_coords,
            vertices,
            full_precision_uvs,
            high_precision_tangents,
            tangents: Vec::new(),
            uvs: Vec::new(),
        });
    }
    let tsize = if high_precision_tangents { 16 } else { 8 };
    let (_, tcount, tangents) = read_bulk_array(r, Some(tsize), "FStaticMeshVertexBuffer tangents")?;
    if tcount != vertices {
        return Err(IoStoreError::Format(format!("{path}: LOD {li}: tangent count {tcount} != {vertices}")));
    }
    let uv_elem = if full_precision_uvs { 8 } else { 4 };
    let (_, _, uvs) = read_bulk_array(r, Some(uv_elem), "FStaticMeshVertexBuffer uvs")?;
    Ok(UeStaticVertexBuffer {
        tex_coords,
        vertices,
        full_precision_uvs,
        high_precision_tangents,
        tangents: tangents.to_vec(),
        uvs: uvs.to_vec(),
    })
}

fn read_skin_weight_buffer(
    r: &mut Reader<'_>,
    path: &str,
    li: usize,
    opts: MeshReadOptions,
) -> Result<UeSkinWeightBuffer> {
    let strip = StripFlags::read(r)?;
    let variable_bones_per_vertex = r.bool_u32()?;
    let max_bone_influences = r.u32()? as usize;
    if max_bone_influences > 64 {
        return Err(IoStoreError::Format(format!(
            "{path}: LOD {li}: implausible MaxBoneInfluences {max_bone_influences}"
        )));
    }
    let num_bones = r.u32()? as usize;
    let vertices = r.u32()? as usize;
    let use_16bit_bone_index = r.bool_u32()?;
    let use_16bit_bone_weight = if opts.has_16bit_bone_weights_flag { r.bool_u32()? } else { false };
    if strip.av_stripped() {
        return Err(IoStoreError::Format(format!("{path}: LOD {li}: skin weights audio-visual data stripped")));
    }
    let (_, _, data) = read_bulk_array(r, Some(1), "FSkinWeightVertexBuffer")?;

    let lookup_strip = StripFlags::read(r)?;
    let _lookup_vertices = r.i32()?;
    let lookup = if !lookup_strip.av_stripped() {
        let (_, _, lbytes) = read_bulk_array(r, Some(4), "FSkinWeightLookupVertexBuffer")?;
        if variable_bones_per_vertex {
            Some(lbytes.as_chunks::<4>().0.iter().map(|&c| u32::from_le_bytes(c)).collect())
        } else {
            None
        }
    } else {
        None
    };

    Ok(UeSkinWeightBuffer {
        variable_bones_per_vertex,
        max_bone_influences,
        num_bones,
        vertices,
        use_16bit_bone_index,
        use_16bit_bone_weight,
        data: data.to_vec(),
        lookup,
    })
}

fn read_color_buffer(r: &mut Reader<'_>, path: &str, li: usize) -> Result<UeColorBuffer> {
    let strip = StripFlags::read(r)?;
    let stride = r.i32()?;
    let vertices = usize::try_from(r.i32()?)
        .map_err(|_| IoStoreError::Format(format!("{path}: LOD {li}: negative color count")))?;
    if strip.av_stripped() || vertices == 0 {
        return Ok(UeColorBuffer { vertices: 0, data: Vec::new() });
    }
    if stride != 4 {
        return Err(IoStoreError::Format(format!("{path}: LOD {li}: unsupported color stride {stride}")));
    }
    let (_, _, data) = read_bulk_array(r, Some(4), "FColorVertexBuffer")?;
    Ok(UeColorBuffer { vertices, data: data.to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global::PackageObjectIndex;
    use crate::global::test_util::encode_name_batch;
    use crate::zen::ZenPackageHeader;

    #[test]
    fn parses_ue5_cooked_skeletal_mesh_triangle_with_16bit_weights() {
        let pkg_names =
            encode_name_batch(&["/Game/Characters/Marceline/SKM_Marceline", "SKM_Marceline", "None", "Body", "root"]);
        let imp_names = encode_name_batch(&["/Game/Characters/Marceline/MI_Marceline"]);
        let imp0 = PackageObjectIndex(2u64 << 62);

        let imp_off = 52 + pkg_names.len();
        let exp_off = imp_off + 8;
        let bundle_off = exp_off + 72;
        let header_size = bundle_off + imp_names.len();

        let mut exp = Vec::new();
        // Tagged props: None + bHasGuid = 0
        exp.extend_from_slice(&2u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        // USkeletalMesh FStripDataFlags
        exp.extend_from_slice(&[1u8, 0u8]);
        // ImportedBounds (LWC f64: origin, extent, radius)
        for v in [0.0f64, 0.0, 90.0, 40.0, 40.0, 90.0, 100.0] {
            exp.extend_from_slice(&v.to_le_bytes());
        }
        // 1 FSkeletalMaterial: import -1, slot "Body" (idx 3), hasImported=0, 24 bytes UVChannelData
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&(-1i32).to_le_bytes());
        exp.extend_from_slice(&3u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&[0u8; 24]);
        // FReferenceSkeleton: 1 bone "root" (idx 4, parent -1), LWC f64 transform, name map
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&4u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&(-1i32).to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());
        for v in [0.0f64, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0] {
            exp.extend_from_slice(&v.to_le_bytes());
        }
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&4u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0i32.to_le_bytes());
        // bCooked = 1, 1 LOD
        exp.extend_from_slice(&1u32.to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());
        // LOD 0 FStripDataFlags + bIsLODCookedOut (u32) + bInlined (u32) + RequiredBones [0]
        exp.extend_from_slice(&[1u8, 0u8]);
        exp.extend_from_slice(&0u32.to_le_bytes()); // bIsLODCookedOut = false
        exp.extend_from_slice(&1u32.to_le_bytes()); // bInlined = true
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&0u16.to_le_bytes());
        // 1 section
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&[1u8, 1u8]); // strip: class bit 1 set -> skip DupVerts
        exp.extend_from_slice(&0u16.to_le_bytes()); // material_index
        exp.extend_from_slice(&0i32.to_le_bytes()); // base_index
        exp.extend_from_slice(&1i32.to_le_bytes()); // 1 triangle
        exp.extend_from_slice(&0u32.to_le_bytes()); // recompute_tangent
        exp.push(0); // channel
        exp.extend_from_slice(&1u32.to_le_bytes()); // cast_shadow
        exp.extend_from_slice(&1u32.to_le_bytes()); // bVisibleInRayTracing (UE5)
        exp.extend_from_slice(&0i32.to_le_bytes()); // base_vertex_index
        exp.extend_from_slice(&0i32.to_le_bytes()); // ClothMappingDataLODs = empty
        exp.extend_from_slice(&1i32.to_le_bytes()); // BoneMap len 1
        exp.extend_from_slice(&0u16.to_le_bytes()); // bone 0
        exp.extend_from_slice(&3i32.to_le_bytes()); // 3 vertices
        exp.extend_from_slice(&1i32.to_le_bytes()); // max 1 influence
        exp.extend_from_slice(&(-1i16).to_le_bytes()); // cloth asset idx
        exp.extend_from_slice(&[0u8; 20]); // FClothingSectionData
        exp.extend_from_slice(&0u32.to_le_bytes()); // disabled = false
        // ActiveBoneIndices [0] + BuffersSize (u32)
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&0u16.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        // SerializeStreamedData FStripDataFlags + FMultisizeIndexContainer (2-byte indices [0, 1, 2])
        exp.extend_from_slice(&[1u8, 0u8]);
        exp.push(2);
        exp.extend_from_slice(&2i32.to_le_bytes());
        exp.extend_from_slice(&3i32.to_le_bytes());
        for idx in [0u16, 1, 2] {
            exp.extend_from_slice(&idx.to_le_bytes());
        }
        // FPositionVertexBuffer: stride 12, 3 verts
        exp.extend_from_slice(&12i32.to_le_bytes());
        exp.extend_from_slice(&3i32.to_le_bytes());
        exp.extend_from_slice(&12i32.to_le_bytes());
        exp.extend_from_slice(&3i32.to_le_bytes());
        for p in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 0.0, 10.0]] {
            for c in p {
                exp.extend_from_slice(&c.to_le_bytes());
            }
        }
        // FStaticMeshVertexBuffer: 1 UV, 3 verts, full_uv=false, high_tan=false
        exp.extend_from_slice(&[1u8, 0u8]);
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&3i32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        // tangents: 3 * 8 bytes
        exp.extend_from_slice(&8i32.to_le_bytes());
        exp.extend_from_slice(&3i32.to_le_bytes());
        exp.extend_from_slice(&[0u8; 24]);
        // uvs: 3 * 4 bytes (f16x2)
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&3i32.to_le_bytes());
        exp.extend_from_slice(&[0u8; 12]);
        // FSkinWeightVertexBuffer: fixed 1 influence, 3 verts, 8-bit bone idx, 16-bit UE5 bone weight!
        exp.extend_from_slice(&[1u8, 0u8]);
        exp.extend_from_slice(&0u32.to_le_bytes()); // variable = false
        exp.extend_from_slice(&1u32.to_le_bytes()); // max_influences = 1
        exp.extend_from_slice(&1u32.to_le_bytes()); // num_bones = 1
        exp.extend_from_slice(&3u32.to_le_bytes()); // 3 verts
        exp.extend_from_slice(&0u32.to_le_bytes()); // 8-bit idx
        exp.extend_from_slice(&1u32.to_le_bytes()); // 16-bit UE5 weights!
        // data: 3 verts * (1 byte idx + 2 byte u16 weight = 3 bytes) = 9 bytes
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&9i32.to_le_bytes());
        for _ in 0..3 {
            exp.push(0); // bone 0
            exp.extend_from_slice(&65535u16.to_le_bytes()); // full weight
        }
        // Lookup strip (av_stripped = 2) + 0 verts
        exp.extend_from_slice(&[2u8, 0u8]);
        exp.extend_from_slice(&0i32.to_le_bytes());

        // Assemble Zen package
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
        raw.extend_from_slice(&pkg_names);
        raw.extend_from_slice(&imp0.0.to_le_bytes());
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
        raw.extend_from_slice(&imp_names);
        raw.extend_from_slice(&exp);

        let hdr = ZenPackageHeader::parse(&raw).unwrap();
        let cx = PropContext::ue5(&hdr, None, None);
        let opts = MeshReadOptions { has_16bit_bone_weights_flag: true, ..MeshReadOptions::default() };
        let mesh = read_skeletal_mesh(&raw, 0, &cx, 0, None, opts).unwrap();
        assert_eq!(mesh.materials.len(), 1);
        assert_eq!(mesh.materials[0].slot_name, "Body");
        assert_eq!(mesh.materials[0].material.as_deref(), Some("/Game/Characters/Marceline/MI_Marceline.MI_Marceline"));
        assert_eq!(mesh.ref_skeleton.bones, ["root"]);
        assert_eq!(mesh.lods.len(), 1);
        assert_eq!(mesh.lods[0].position.vertices, 3);
        assert_eq!(mesh.lods[0].index.count, 3);
        assert!(mesh.lods[0].weights.use_16bit_bone_weight);
    }
}
