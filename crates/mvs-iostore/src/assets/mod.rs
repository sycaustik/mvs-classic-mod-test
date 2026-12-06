//! UE5 native binary asset parsers built over [`crate::zen::ZenPackageHeader`] and [`crate::props`]:
//! - [`bulk`]: UE5 IoStore `FBulkData`, `FStripDataFlags`, `FBoxSphereBounds`, and bulk byte arrays;
//! - [`texture`]: `UTexture2D` / `UTextureCube` cooked platform mips (inline + `.ubulk` / `.uptnl` chunks);
//! - [`skeleton`]: `USkeleton` & `FReferenceSkeleton` (UE5 LWC `f64` or `f32` transforms);
//! - [`mesh`]: `USkeletalMesh` cooked LOD render data (positions, tangents, UVs, colors, skin weights, sections);
//! - [`material`]: `UMaterialInstanceConstant` texture, scalar, vector, and override parameter extractor.

pub mod anim;
pub mod bulk;
pub mod material;
pub mod mesh;
pub mod skeleton;
pub mod texture;

pub use anim::{UeAnimSequence, UeCompressedAnimData};
pub use bulk::{BulkDataHeader, BulkPlace, StripFlags, UeBoxSphereBounds};
pub use material::{MaterialOverrides, UeMaterialInstance};
pub use mesh::{
    UeColorBuffer, UeIndexBuffer, UePositionBuffer, UeSkelMeshLod, UeSkelMeshSection, UeSkeletalMaterial,
    UeSkeletalMesh, UeSkinWeightBuffer, UeStaticVertexBuffer,
};
pub use skeleton::UeReferenceSkeleton;
pub use texture::{UeTexture, UeTextureMip};
