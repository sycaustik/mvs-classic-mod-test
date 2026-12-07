//! UE5 Relaunch inspection and asset conversion pipeline (`mvs-iostore` -> MVS Classic store entries).
//!
//! - [`inspect`]: CLI inspection shared by `mvs-import inspect-relaunch` and `mvs --inspect-relaunch`;
//! - [`encode_texture`]: UE5 `UeTexture` -> MVS Classic `MVTX` container;
//! - [`encode_skeleton`]: UE5 `UeReferenceSkeleton` -> MVS Classic `skeleton` JSON;
//! - [`encode_mesh`]: UE5 `UeSkeletalMesh` -> MVS Classic `MVM1` container (supporting UE5 16-bit bone weights);
//! - [`reparent_material`]: UE5 `UeMaterialInstance` re-parented onto an Open Beta donor `MVMT` material with live
//!   preshader re-evaluation.

pub mod bake_boxes;
pub mod char_mod;
pub mod encode_anim;
pub mod encode_mesh;
pub mod encode_skeleton;
pub mod encode_texture;
pub mod import_char;
pub mod inspect;
pub mod install_char;
pub mod reparent_material;
pub mod ue5_combat;

pub use char_mod::{
    export_char_tune_file, install_char_mod_file, pack_char_mod_file, run_export_char_tune, run_install_char_mod,
    run_pack_char_mod,
};
pub use encode_anim::encode_ue_anim_sequence;
pub use encode_mesh::encode_ue_skeletal_mesh;
pub use encode_skeleton::{encode_ue_skeleton, skeleton_entry_from_ue};
pub use encode_texture::encode_ue_texture;
pub use import_char::{
    ConvertedCharAssets, RelaunchImportOptions, RelaunchImportReport, convert_relaunch_character_assets,
    find_donor_character_material,
};
pub use inspect::run_inspect;
pub use install_char::{install_relaunch_character, run_import_relaunch_char};
pub use reparent_material::{TextureInfo, reparent_ue_material};
