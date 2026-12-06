//! UE5 `UTexture2D` / `UTextureCube` cooked platform data parser, resolving both inline mips and external IoStore
//! `.ubulk` / `.uptnl` bulk chunks into raw GPU mip payloads ready for MVS Classic `MVTX` encoding.

use crate::assets::bulk::{BulkPlace, StripFlags, read_bulk_data, read_fname, resolve_bulk_bytes_in_pkg};
use crate::container::IoStoreSet;
use crate::props::{PropContext, UeValue, read_export_object};
use crate::toc::{ChunkType, Reader};
use crate::zen::ZenPackageHeader;
use crate::{IoStoreError, Result};

/// One decoded cooked mip level of a UE5 texture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UeTextureMip {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// True when the mip originated from an external IoStore bulk chunk rather than inline export data.
    pub streamed: bool,
    pub bytes: Vec<u8>,
}

/// Decoded UE5 `UTexture2D` or `UTextureCube`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UeTexture {
    pub path: String,
    /// UE `EPixelFormat` name (e.g. `"PF_DXT1"`, `"PF_DXT5"`, `"PF_BC5"`, `"PF_BC7"`, `"PF_B8G8R8A8"`).
    pub pixel_format: String,
    pub width: u32,
    pub height: u32,
    pub srgb: bool,
    pub cube: bool,
    pub slices: u32,
    /// Sampling metadata pulled from `UTexture` properties for material re-parenting.
    pub filter: Option<String>,
    pub address_x: Option<String>,
    pub address_y: Option<String>,
    pub lod_group: Option<String>,
    pub lod_bias: i32,
    /// Mips ordered largest-first.
    pub mips: Vec<UeTextureMip>,
}

/// Parses export `export_idx` as a cooked UE5 `UTexture2D` / `UTextureCube` and resolves its mip payloads.
///
/// `package_id` is the IoStore `ChunkId.id` of the owning `.uasset` package (used to locate companion `BulkData` /
/// `OptionalBulkData` chunks in `set`). Pass `0` and `None` when all mips are inline.
pub fn read_texture(
    raw: &[u8],
    export_idx: usize,
    cx: &PropContext<'_>,
    package_id: u64,
    set: Option<&IoStoreSet>,
) -> Result<UeTexture> {
    let slice = cx.hdr.export_data_slice(raw, export_idx)?;
    let obj = read_export_object(raw, export_idx, cx)?;
    let path = cx.hdr.export_object_path(export_idx, cx.global);

    let srgb = obj.props.get("SRGB").and_then(UeValue::as_bool).unwrap_or(true);
    let filter = obj.props.get("Filter").and_then(UeValue::as_str).map(str::to_owned);
    let address_x = obj.props.get("AddressX").and_then(UeValue::as_str).map(str::to_owned);
    let address_y = obj.props.get("AddressY").and_then(UeValue::as_str).map(str::to_owned);
    let lod_group = obj.props.get("LODGroup").and_then(UeValue::as_str).map(str::to_owned);
    let lod_bias = obj.props.get("LODBias").and_then(UeValue::as_i64).unwrap_or(0) as i32;

    let mut r = Reader::new(slice);
    r.pos = obj.tail_offset;

    // UTexture::Serialize: FStripDataFlags (2 bytes)
    let tex_strip = StripFlags::read(&mut r)?;
    if !tex_strip.editor_stripped() {
        return Err(IoStoreError::Format(format!("{path}: uncooked texture source art is not supported")));
    }

    // UTexture2D / UTextureCube::Serialize: FStripDataFlags (2 bytes) + bCooked (u32 bool)
    let _sub_strip = StripFlags::read(&mut r)?;
    let cooked = r.bool_u32()?;
    if !cooked {
        return Err(IoStoreError::Format(format!("{path}: texture is not cooked")));
    }

    // SerializeCookedPlatformData loop: FName PixelFormatName (breaks on "None"), i64 SkipOffset, FTexturePlatformData
    let mut result: Option<UeTexture> = None;
    while r.remaining() >= 8 {
        let fmt_name = read_fname(&mut r, cx.hdr, cx.global)?;
        if fmt_name == "None" {
            break;
        }
        // UE5 Zen packages store SkipOffset as either relative-from-current or absolute-from-package; parse the first
        // platform data directly and stop once decoded.
        let _skip_offset = r.i64()?;
        if result.is_none() {
            let plat = read_platform_data(&mut r, &path, package_id, set, raw, cx.hdr)?;
            result = Some(UeTexture {
                path: path.clone(),
                pixel_format: plat.pixel_format,
                width: plat.width,
                height: plat.height,
                srgb,
                cube: plat.cube,
                slices: plat.slices,
                filter: filter.clone(),
                address_x: address_x.clone(),
                address_y: address_y.clone(),
                lod_group: lod_group.clone(),
                lod_bias,
                mips: plat.mips,
            });
            break;
        }
    }

    result.ok_or_else(|| IoStoreError::Format(format!("{path}: texture contains no cooked platform data")))
}

struct PlatformData {
    pixel_format: String,
    width: u32,
    height: u32,
    cube: bool,
    slices: u32,
    mips: Vec<UeTextureMip>,
}

fn read_platform_data(
    r: &mut Reader<'_>,
    path: &str,
    package_id: u64,
    set: Option<&IoStoreSet>,
    pkg_raw: &[u8],
    pkg_hdr: &ZenPackageHeader,
) -> Result<PlatformData> {
    // UE5.0+ FTexturePlatformData starts with 16-byte zeroed PlaceholderDerivedData before SizeX, SizeY, PackedData,
    // PixelFormatString. Detect and skip when the leading 16 bytes are zero and valid positive dimensions follow.
    if r.remaining() >= 24 && r.data[r.pos..r.pos + 16] == [0u8; 16] {
        let sx = i32::from_le_bytes(r.data[r.pos + 16..r.pos + 20].try_into().unwrap());
        let sy = i32::from_le_bytes(r.data[r.pos + 20..r.pos + 24].try_into().unwrap());
        if sx > 0 && sy > 0 {
            r.pos += 16;
        }
    }
    let mut size_x = r.i32()?;
    let mut size_y = r.i32()?;
    let packed = r.u32()?;
    let pixel_format = r.fstring()?;

    if (packed & 0x4000_0000) != 0 {
        // FOptTexturePlatformData: ExtData (u32), NumMipsInTail (u32)
        r.skip(8)?;
    }
    if (packed & 0x2000_0000) != 0 {
        return Err(IoStoreError::Format(format!("{path}: FTexturePlatformData CPU copy is not supported")));
    }

    let _first_mip = r.i32()?;
    let mip_count =
        usize::try_from(r.i32()?).map_err(|_| IoStoreError::Format(format!("{path}: negative mip count")))?;
    if mip_count == 0 || mip_count > 32 {
        return Err(IoStoreError::Format(format!("{path}: unexpected mip count {mip_count}")));
    }

    let mut mips = Vec::with_capacity(mip_count);
    for mi in 0..mip_count {
        // UE5.2+ uses BulkDataMap 4-byte `dataIndex` (which can be 1!), so only run the UE4 `bCooked` peek when no
        // BulkDataMap is present.
        if pkg_hdr.bulk_data_map.is_empty() && r.remaining() >= 8 {
            let w0 = u32::from_le_bytes(r.data[r.pos..r.pos + 4].try_into().unwrap());
            let w1 = u32::from_le_bytes(r.data[r.pos + 4..r.pos + 8].try_into().unwrap());
            if w0 == 1 && (w1 & 0x0001_FFFF) != 0 && (w1 & !0x0001_FFFF) == 0 {
                r.pos += 4;
            }
        }
        let (_hdr, place) = read_bulk_data(r, Some(pkg_hdr))?;
        let mw = r.i32()?;
        let mh = r.i32()?;
        let mz = r.i32()?;
        let streamed = matches!(
            place,
            BulkPlace::Chunk {
                chunk_type: ChunkType::BulkData | ChunkType::OptionalBulkData | ChunkType::MemoryMappedBulkData,
                ..
            }
        );
        let bytes = resolve_bulk_bytes_in_pkg(&place, package_id, set, Some((pkg_raw, pkg_hdr)))
            .map_err(|e| IoStoreError::Format(format!("{path}: mip {mi}: {e}")))?;
        mips.push(UeTextureMip {
            width: u32::try_from(mw).unwrap_or(0),
            height: u32::try_from(mh).unwrap_or(0),
            depth: u32::try_from(mz).unwrap_or(1),
            streamed,
            bytes,
        });
    }

    if let Some(first) = mips.first() {
        size_x = first.width as i32;
        size_y = first.height as i32;
    }

    let cube = (packed & 0x8000_0000) != 0;
    let slices = packed & 0x1FFF_FFFF;

    Ok(PlatformData {
        pixel_format,
        width: u32::try_from(size_x).unwrap_or(0),
        height: u32::try_from(size_y).unwrap_or(0),
        cube,
        slices: slices.max(1),
        mips,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::bulk::bulk_flags;
    use crate::global::PackageObjectIndex;
    use crate::global::test_util::encode_name_batch;
    use crate::toc::test_util::write_fstring;
    use crate::zen::ZenPackageHeader;

    #[test]
    fn parses_ue5_cooked_inline_texture2d() {
        // Build a minimal non-unversioned ZenPackage containing a cooked 4x4 PF_DXT1 Texture2D with 1 inline mip.
        let pkg_names =
            encode_name_batch(&["/Game/Characters/Marceline/T_Marceline_D", "T_Marceline_D", "None", "PF_DXT1"]);
        let imp_off = 52 + pkg_names.len();
        let exp_off = imp_off;
        let bundle_off = exp_off + 72;
        let header_size = bundle_off;

        let mut exp = Vec::new();
        // Tagged properties: just "None" (index 2, num 0)
        exp.extend_from_slice(&2u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        // bHasGuid = 0
        exp.extend_from_slice(&0u32.to_le_bytes());
        // UTexture FStripDataFlags (editor stripped = 1)
        exp.extend_from_slice(&[1u8, 0u8]);
        // UTexture2D FStripDataFlags + bCooked = 1
        exp.extend_from_slice(&[1u8, 0u8]);
        exp.extend_from_slice(&1u32.to_le_bytes());
        // Format name = "PF_DXT1" (index 3) + SkipOffset (i64)
        exp.extend_from_slice(&3u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0i64.to_le_bytes());
        // FTexturePlatformData: 4x4, packed=1 slice, PixelFormat="PF_DXT1", first_mip=0, 1 mip
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut exp, "PF_DXT1");
        exp.extend_from_slice(&0i32.to_le_bytes()); // first_mip
        exp.extend_from_slice(&1i32.to_le_bytes()); // 1 mip
        // FTexture2DMipMap (UE5 layout): FBulkData (inline 8 bytes) + SizeX/Y/Z
        let dxt1_block = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        exp.extend_from_slice(&bulk_flags::FORCE_INLINE_PAYLOAD.to_le_bytes());
        exp.extend_from_slice(&8i32.to_le_bytes()); // element_count
        exp.extend_from_slice(&8i32.to_le_bytes()); // size_on_disk
        exp.extend_from_slice(&0i64.to_le_bytes()); // offset
        exp.extend_from_slice(&dxt1_block);
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());

        let mut raw = Vec::new();
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes()); // tagged props
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        raw.extend_from_slice(&(imp_off as i32).to_le_bytes());
        raw.extend_from_slice(&(imp_off as i32).to_le_bytes());
        raw.extend_from_slice(&(exp_off as i32).to_le_bytes());
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes());
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes());
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes());
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes());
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
        let tex = read_texture(&raw, 0, &cx, 0, None).unwrap();
        assert_eq!(tex.pixel_format, "PF_DXT1");
        assert_eq!((tex.width, tex.height), (4, 4));
        assert!(tex.srgb);
        assert!(!tex.cube);
        assert_eq!(tex.mips.len(), 1);
        assert_eq!(tex.mips[0].bytes, dxt1_block);
    }

    #[test]
    fn parses_ue52_bulk_data_map_indexed_texture2d() {
        // UE 5.2 ZenPackage (44-byte summary) with a 2-entry BulkDataMap (indices 0 and 1, exercising dataIndex == 1
        // so the legacy UE4 bCooked peek cannot swallow it) and 16-byte PlaceholderDerivedData.
        let pkg_names = encode_name_batch(&["/Game/Characters/C031/T_C031_D", "T_C031_D", "None", "PF_DXT1"]);
        let mip0 = [0xAAu8; 32]; // 8x8 DXT1 (4 blocks = 32B)
        let mip1 = [0xBBu8; 8]; // 4x4 DXT1 (1 block = 8B)

        let mut bdm = Vec::new();
        bdm.extend_from_slice(&(64u64).to_le_bytes()); // 2 * 32B entries
        for sz in [mip0.len() as u64, mip1.len() as u64] {
            bdm.extend_from_slice(&0u64.to_le_bytes()); // serial_offset
            bdm.extend_from_slice(&u64::MAX.to_le_bytes()); // duplicate_serial_offset
            bdm.extend_from_slice(&sz.to_le_bytes()); // serial_size
            bdm.extend_from_slice(&bulk_flags::FORCE_INLINE_PAYLOAD.to_le_bytes()); // flags
            bdm.push(0); // cooked_index
            bdm.extend_from_slice(&[0u8; 3]); // pad
        }

        let hash_off = 44 + pkg_names.len() + bdm.len();
        let imp_off = hash_off;
        let exp_off = imp_off;
        let bundle_off = exp_off + 72;
        let header_size = bundle_off;

        let mut exp = Vec::new();
        // Tagged props: None + bHasGuid = 0
        exp.extend_from_slice(&2u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        // UTexture + UTexture2D strips + bCooked=1
        exp.extend_from_slice(&[1u8, 0u8, 1u8, 0u8]);
        exp.extend_from_slice(&1u32.to_le_bytes());
        // PF_DXT1 + SkipOffset
        exp.extend_from_slice(&3u32.to_le_bytes());
        exp.extend_from_slice(&0u32.to_le_bytes());
        exp.extend_from_slice(&0i64.to_le_bytes());
        // 16-byte UE5 PlaceholderDerivedData
        exp.extend_from_slice(&[0u8; 16]);
        // FTexturePlatformData: 8x8, packed=1, "PF_DXT1", first_mip=0, 2 mips
        exp.extend_from_slice(&8i32.to_le_bytes());
        exp.extend_from_slice(&8i32.to_le_bytes());
        exp.extend_from_slice(&1u32.to_le_bytes());
        write_fstring(&mut exp, "PF_DXT1");
        exp.extend_from_slice(&0i32.to_le_bytes());
        exp.extend_from_slice(&2i32.to_le_bytes());
        // Mip 0: dataIndex = 0 + inline payload + 8x8x1
        exp.extend_from_slice(&0i32.to_le_bytes());
        exp.extend_from_slice(&mip0);
        exp.extend_from_slice(&8i32.to_le_bytes());
        exp.extend_from_slice(&8i32.to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());
        // Mip 1: dataIndex = 1 + inline payload + 4x4x1
        exp.extend_from_slice(&1i32.to_le_bytes());
        exp.extend_from_slice(&mip1);
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&4i32.to_le_bytes());
        exp.extend_from_slice(&1i32.to_le_bytes());

        let mut raw = Vec::new();
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&(header_size as u32).to_le_bytes());
        raw.extend_from_slice(&(hash_off as i32).to_le_bytes());
        raw.extend_from_slice(&(imp_off as i32).to_le_bytes());
        raw.extend_from_slice(&(exp_off as i32).to_le_bytes());
        raw.extend_from_slice(&(bundle_off as i32).to_le_bytes());
        raw.extend_from_slice(&(header_size as i32).to_le_bytes()); // GraphDataOffset (UE 5.2 44B summary)
        raw.extend_from_slice(&pkg_names);
        raw.extend_from_slice(&bdm);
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
        assert_eq!(hdr.bulk_data_map.len(), 2);
        let cx = PropContext::ue5(&hdr, None, None);
        let tex = read_texture(&raw, 0, &cx, 0, None).unwrap();
        assert_eq!((tex.width, tex.height), (8, 8));
        assert_eq!(tex.mips.len(), 2);
        assert_eq!(tex.mips[0].bytes, mip0);
        assert_eq!(tex.mips[1].bytes, mip1);
    }
}
