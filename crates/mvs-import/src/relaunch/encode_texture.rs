//! Encodes a UE5 [`UeTexture`] into MVS Classic's native `MVTX` v1 container format.

use mvs_iostore::assets::UeTexture;

use crate::kinds::texture::{TextureHeader, TextureMip, format_code, texture_header_size, write_header};

/// Maps UE `EPixelFormat` names to MVS Classic's `MVTX` format names (`kinds::texture::FORMATS`).
fn mvtx_format_name(pf: &str) -> Option<&'static str> {
    Some(match pf {
        "PF_DXT1" => "DXT1",
        "PF_DXT3" => "DXT3",
        "PF_DXT5" => "DXT5",
        "PF_BC4" => "BC4",
        "PF_BC5" => "BC5",
        "PF_BC7" => "BC7",
        "PF_G8" => "G8",
        "PF_B8G8R8A8" | "PF_R8G8B8A8" => "RGBA8",
        "PF_FloatRGBA" => "FloatRGBA",
        "PF_BC6H" => "BC6H",
        _ => return None,
    })
}

fn expected_face_bytes(pf: &str, w: u32, h: u32) -> Option<usize> {
    let (w, h) = (w as usize, h as usize);
    let blocks = |b: usize| w.div_ceil(4).max(1) * h.div_ceil(4).max(1) * b;
    Some(match pf {
        "PF_DXT1" | "PF_BC4" => blocks(8),
        "PF_DXT3" | "PF_DXT5" | "PF_BC5" | "PF_BC6H" | "PF_BC7" => blocks(16),
        "PF_G8" => w * h,
        "PF_B8G8R8A8" | "PF_R8G8B8A8" => w * h * 4,
        "PF_FloatRGBA" => w * h * 8,
        _ => return None,
    })
}

/// Encodes `tex` into a complete `MVTX` v1 binary entry, swizzling `PF_B8G8R8A8` pixels into `RGBA8`.
pub fn encode_ue_texture(tex: &UeTexture) -> Result<Vec<u8>, String> {
    let fmt_name = mvtx_format_name(&tex.pixel_format)
        .ok_or_else(|| format!("{}: unsupported UE5 pixel format {}", tex.path, tex.pixel_format))?;
    let format = format_code(fmt_name).ok_or_else(|| format!("{}: no MVTX format code for {fmt_name}", tex.path))?;
    if tex.mips.is_empty() {
        return Err(format!("{}: texture has 0 mips", tex.path));
    }
    let faces = if tex.cube { 6u32 } else { 1u32 };

    // Keep only non-empty mips whose byte count matches their dimensions.
    let mut valid_mips = Vec::with_capacity(tex.mips.len());
    for (i, m) in tex.mips.iter().enumerate() {
        if m.width == 0 || m.height == 0 || m.bytes.is_empty() {
            continue;
        }
        let want = expected_face_bytes(&tex.pixel_format, m.width, m.height)
            .ok_or_else(|| format!("{}: unsupported format {}", tex.path, tex.pixel_format))?
            * (faces as usize);
        if m.bytes.len() < want {
            return Err(format!(
                "{}: mip {i} ({}x{} {}) has {} bytes, expected at least {want}",
                tex.path,
                m.width,
                m.height,
                tex.pixel_format,
                m.bytes.len()
            ));
        }
        valid_mips.push((m, want));
    }
    if valid_mips.is_empty() {
        return Err(format!("{}: texture has no usable mip payloads", tex.path));
    }

    let streamed = valid_mips.iter().take_while(|(m, _)| m.streamed).count().min(u8::MAX as usize) as u8;
    let mut at = texture_header_size(valid_mips.len());
    let mut offsets = Vec::with_capacity(valid_mips.len());
    let mut header_mips = Vec::with_capacity(valid_mips.len());
    for (m, len) in &valid_mips {
        let width = u16::try_from(m.width).map_err(|_| format!("{}: mip width {} > u16::MAX", tex.path, m.width))?;
        let height =
            u16::try_from(m.height).map_err(|_| format!("{}: mip height {} > u16::MAX", tex.path, m.height))?;
        let offset = u32::try_from(at).map_err(|_| format!("{}: texture exceeds 4 GB", tex.path))?;
        let length = u32::try_from(*len).map_err(|_| format!("{}: mip exceeds 4 GB", tex.path))?;
        offsets.push(at);
        header_mips.push(TextureMip { width, height, offset, length });
        at = (at + *len + 15) & !15;
    }

    let last = header_mips.last().expect("non-empty");
    let total = (last.offset as usize)
        .checked_add(last.length as usize)
        .filter(|&t| t <= 512 * 1024 * 1024)
        .ok_or_else(|| format!("{}: texture exceeds 512 MB limit", tex.path))?;
    let mut out = vec![0u8; total];
    let header = TextureHeader {
        format,
        srgb: tex.srgb,
        cube: tex.cube,
        width: header_mips[0].width,
        height: header_mips[0].height,
        depth: faces as u16,
        streamed,
        mips: header_mips,
    };
    write_header(&header, &mut out);

    let swap_bgra = tex.pixel_format == "PF_B8G8R8A8";
    for ((m, len), &off) in valid_mips.iter().zip(&offsets) {
        let dst = &mut out[off..off + *len];
        dst.copy_from_slice(&m.bytes[..*len]);
        if swap_bgra {
            for px in dst.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use mvs_iostore::assets::UeTextureMip;

    use super::*;
    use crate::kinds::texture::read_header;

    #[test]
    fn encodes_ue5_bgra_texture_into_valid_mvtx_with_rgba_swizzle() {
        let tex = UeTexture {
            path: "/Game/Characters/Marceline/T_Marceline_D.T_Marceline_D".into(),
            pixel_format: "PF_B8G8R8A8".into(),
            width: 2,
            height: 2,
            srgb: true,
            cube: false,
            slices: 1,
            filter: None,
            address_x: None,
            address_y: None,
            lod_group: None,
            lod_bias: 0,
            mips: vec![UeTextureMip {
                width: 2,
                height: 2,
                depth: 1,
                streamed: true,
                // 4 pixels of BGRA (B=10, G=20, R=30, A=255)
                bytes: [10u8, 20, 30, 255].repeat(4),
            }],
        };

        let bytes = encode_ue_texture(&tex).unwrap();
        let hdr = read_header(&bytes).unwrap();
        assert_eq!(hdr.format, format_code("RGBA8").unwrap());
        assert!(hdr.srgb);
        assert!(!hdr.cube);
        assert_eq!((hdr.width, hdr.height), (2, 2));
        assert_eq!(hdr.streamed, 1);
        assert_eq!(hdr.mips.len(), 1);
        let mip0 = &bytes[hdr.mips[0].offset as usize..(hdr.mips[0].offset + hdr.mips[0].length) as usize];
        assert_eq!(&mip0[0..4], &[30u8, 20, 10, 255]);
    }
}
