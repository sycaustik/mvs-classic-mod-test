//! Decodes MultiVersus Relaunch (UE5) combat AnimNotifyState inner exports (`MvsHitboxSetAnimNotifyState`,
//! `MvsDistanceOverTimeMoveCommandNotifyState`, `MvsLaunchMoveCommandNotifyState`, `MvsGravityMoveCommandNotifyState`,
//! `MvsClampMoveCommandNotifyState`, `MvsChargeAttackAnimNotifyState`, `MvsSpawnNotifyState`, and
//! `MvsActionBranchNotifyState_*`) and translates them into native MVS Classic `Notify` records.

use indexmap::IndexMap;
use mvs_data::boxes::BoxKind;
use mvs_data::fighter::{Notify, NotifyTick};
use mvs_data::value::{Props as DataProps, Value as DataValue};
use mvs_iostore::props::UeValue;

use crate::relaunch::bake_boxes::BakeShapeDef;

/// UE5 `FPfgFixedPoint` scale (`2^32`).
const Q32_32: f64 = 4_294_967_296.0;

/// Decodes a UE5 `FPfgFixedPoint` (`Struct { Data: Int(raw) }`), raw Q32.32 `Int`, or plain `Float`/`Double`.
pub fn fixed_point(v: Option<&UeValue>) -> Option<f64> {
    let v = v?;
    match v {
        UeValue::Struct(s) => {
            if let Some(UeValue::Int(raw)) = s.get("Data") {
                return Some((*raw as f64) / Q32_32);
            }
            if let Some(UeValue::UInt(raw)) = s.get("Data") {
                return Some((*raw as i64 as f64) / Q32_32);
            }
            None
        }
        UeValue::Int(raw) => {
            // Bare PfgFixedPoint fields (like `X`/`Y` inside `FPfgFixedVector2D`) are stored directly as Q32.32 i64.
            if raw.abs() > 1_000_000 { Some((*raw as f64) / Q32_32) } else { Some(*raw as f64) }
        }
        UeValue::UInt(raw) => {
            let signed = *raw as i64;
            if signed.abs() > 1_000_000 { Some((signed as f64) / Q32_32) } else { Some(signed as f64) }
        }
        UeValue::Float(f) if f.is_finite() => Some(f64::from(*f)),
        UeValue::Double(d) if d.is_finite() => Some(*d),
        _ => None,
    }
}

/// Decodes a UE5 `FPfgFixedVector2D` (`Struct { X, Y }`) or 3D `FVector` (`Struct { X, Y, Z }`) into 2D fighting-plane
/// `(forward, up)` floats.
pub fn fixed_vec2(v: Option<&UeValue>) -> Option<(f64, f64)> {
    let s = v?.as_struct()?;
    let x = fixed_point(s.get("X")).unwrap_or(0.0);
    let y = fixed_point(s.get("Y")).unwrap_or(0.0);
    if let Some(z) = fixed_point(s.get("Z")) {
        // 3D FVector in UE space: Z is vertical up; horizontal forward is X (or Y if X is zero).
        let fwd = if x.abs() > 1e-4 { x } else { y };
        return Some((fwd, z));
    }
    Some((x, y))
}

#[derive(Clone, Debug)]
pub struct Ue5Collider {
    pub bone: Option<String>,
    pub bone_end: Option<String>,
    pub offset: [f64; 3],
    pub radius: f64,
    pub half_x: f64,
    pub half_height: f64,
    pub rotation_deg: f64,
    pub capsule: bool,
    pub raw_fields: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Ue5Vacuum {
    pub socket: String,
    pub offset: (f64, f64),
    pub duration: f64,
    pub strength: f64,
}

#[derive(Clone, Debug)]
pub struct Ue5HitboxNotify {
    pub t: f64,
    pub dur: f64,
    pub damage: f64,
    pub base_kb: f64,
    pub kb_scaling: f64,
    pub kb_dir: (f64, f64),
    pub has_base_kb: bool,
    pub has_kb_scale: bool,
    pub has_kb_dir: bool,
    pub hitpause_frames: i32,
    pub hitstun_mult: f64,
    pub kbi_mult: f64,
    pub attack_decay_tag: Option<String>,
    pub vacuum: Option<Ue5Vacuum>,
    pub colliders: Vec<Ue5Collider>,
    pub raw_keys: Vec<String>,
}

/// Slot metadata passed to [`build_hitframe_notify`] for move-aware knockback, multi-hit linking & hit VFX.
#[derive(Clone, Copy, Debug, Default)]
pub struct HitSlotHint<'a> {
    pub is_air: bool,
    pub is_special: bool,
    pub combo_step: u8,
    pub direction: &'a str,
    /// True for non-final hits of multi-hit ground normals (e.g. Ground Neutral Hit 1, Ground Down Hit 1).
    pub is_multi_hit_linker: bool,
    pub on_hit_vfx_big: Option<&'a str>,
    pub on_hit_vfx_normal: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ue5MoveKind {
    DistanceOverTime,
    Launch,
    Gravity,
    Clamp,
}

#[derive(Clone, Debug)]
pub struct Ue5MoveNotify {
    pub t: f64,
    pub dur: f64,
    pub kind: Ue5MoveKind,
    pub vec_xy: (f64, f64),
    pub gravity: f64,
    pub stop_on_end: bool,
}

#[derive(Clone, Debug)]
pub struct Ue5ChargeNotify {
    pub t: f64,
    pub dur: f64,
    pub dmg_mult: f64,
    pub kb_mult: f64,
    pub is_special: bool,
}

#[derive(Clone, Debug)]
pub struct Ue5SpawnNotify {
    pub t: f64,
    pub dur: f64,
    pub hint: String,
    pub offset_xy: (f64, f64),
    pub vel_xy: (f64, f64),
}

#[derive(Clone, Debug)]
pub struct Ue5BranchNotify {
    pub t: f64,
    pub dur: f64,
    pub immediate: bool,
}

#[derive(Clone, Debug, Default)]
pub struct DecodedCombatNotifies {
    pub hitboxes: Vec<Ue5HitboxNotify>,
    pub moves: Vec<Ue5MoveNotify>,
    pub charges: Vec<Ue5ChargeNotify>,
    pub spawns: Vec<Ue5SpawnNotify>,
    pub branches: Vec<Ue5BranchNotify>,
}

fn ue_num(v: Option<&UeValue>, default: f64) -> f64 {
    match v {
        Some(UeValue::Float(x)) if x.is_finite() => f64::from(*x),
        Some(UeValue::Double(x)) if x.is_finite() => *x,
        Some(UeValue::Int(x)) => *x as f64,
        Some(UeValue::UInt(x)) => *x as f64,
        _ => default,
    }
}

fn struct_get_ci<'a>(st: &'a IndexMap<String, UeValue>, names: &[&str]) -> Option<&'a UeValue> {
    for n in names {
        if let Some(v) = st.get(*n) {
            return Some(v);
        }
    }
    for n in names {
        if let Some((_, v)) = st.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)) {
            return Some(v);
        }
    }
    None
}

fn norm_dir2(x: f64, y: f64) -> Option<(f64, f64)> {
    let len = (x * x + y * y).sqrt();
    if len.is_finite() && len > 1e-4 { Some((x / len, y / len)) } else { None }
}

fn read_bone_or_socket(st: &IndexMap<String, UeValue>) -> Option<String> {
    const KEYS: &[&str] = &[
        "SocketStart",
        "BoneName",
        "SocketName",
        "AttachSocketName",
        "AttachSocket",
        "AttachBone",
        "ParentSocketName",
        "ParentSocket",
        "TrackedSocket",
        "TrackedBone",
        "AttachedSocketName",
        "AttachedBoneName",
        "FollowSocket",
        "FollowBone",
        "BoneOrSocketName",
        "Socket",
        "Bone",
        "AttachName",
    ];
    if let Some(s) = struct_get_ci(st, KEYS).and_then(UeValue::as_str).filter(|s| !s.is_empty() && *s != "None") {
        return Some(s.to_owned());
    }
    // Catch any other UE5 start/attach socket name property without grabbing SocketEnd or booleans.
    for (k, v) in st {
        let kl = k.to_ascii_lowercase();
        if (kl.contains("socket") || kl.contains("bone"))
            && !kl.contains("end")
            && !kl.starts_with('b')
            && let Some(s) = v.as_str().filter(|s| !s.is_empty() && *s != "None")
        {
            return Some(s.to_owned());
        }
    }
    None
}

fn read_socket_end(st: &IndexMap<String, UeValue>) -> Option<String> {
    const END_KEYS: &[&str] = &["SocketEnd", "EndSocket", "EndSocketName", "BoneEnd", "EndBone", "EndBoneName"];
    struct_get_ci(st, END_KEYS).and_then(UeValue::as_str).filter(|s| !s.is_empty() && *s != "None").map(str::to_owned)
}

fn read_collider_rotation(st: &IndexMap<String, UeValue>) -> f64 {
    let parse_rot = |v: Option<&UeValue>| -> Option<f64> {
        let val = v?;
        if let Some(deg) = fixed_point(Some(val)) {
            return Some(deg);
        }
        if let Some(s) = val.as_struct() {
            for k in ["Pitch", "Roll", "Yaw", "Z", "Angle"] {
                if let Some(deg) = fixed_point(s.get(k))
                    && deg.abs() > 1e-3
                {
                    return Some(deg);
                }
            }
        }
        None
    };
    if let Some(deg) = parse_rot(struct_get_ci(st, &["RelativeRotation", "Rotation", "Angle"]))
        && deg.abs() > 1e-3
    {
        return deg;
    }
    parse_rot(struct_get_ci(st, &["WorldRotation"])).unwrap_or(0.0)
}

fn read_collider_offset(st: &IndexMap<String, UeValue>) -> Option<(f64, f64)> {
    const PRIMARY: &[&str] =
        &["RelativeOffset", "Offset", "RelativeLocation", "Center", "Location", "Position", "Pivot", "LocalOffset"];
    if let Some(v) = fixed_vec2(struct_get_ci(st, PRIMARY))
        && (v.0.abs() > 1e-4 || v.1.abs() > 1e-4)
    {
        return Some(v);
    }
    if let Some(v) = fixed_vec2(struct_get_ci(st, &["WorldOffset"]))
        && (v.0.abs() > 1e-4 || v.1.abs() > 1e-4)
    {
        return Some(v);
    }
    fixed_vec2(struct_get_ci(st, PRIMARY)).or_else(|| fixed_vec2(struct_get_ci(st, &["WorldOffset"])))
}

/// Recursively extracts UE5 `FPfgCollider2D` / `PfgColliderSet` shapes from an inline property or external asset props.
pub fn extract_colliders_from_value(
    v: &UeValue,
    external_sets: &IndexMap<String, Vec<Ue5Collider>>,
    out: &mut Vec<Ue5Collider>,
) {
    extract_colliders_rec(v, external_sets, None, (0.0, 0.0), out);
}

fn extract_colliders_rec(
    v: &UeValue,
    external_sets: &IndexMap<String, Vec<Ue5Collider>>,
    parent_bone: Option<&str>,
    parent_off: (f64, f64),
    out: &mut Vec<Ue5Collider>,
) {
    if let Some(path) = v.as_object_path() {
        let short = path.rsplit(['.', '/']).next().unwrap_or(&path).to_ascii_lowercase();
        if let Some(list) = external_sets.get(&path.to_ascii_lowercase()).or_else(|| external_sets.get(&short)) {
            for c in list {
                let mut cloned = c.clone();
                if cloned.bone.is_none()
                    && let Some(pb) = parent_bone
                {
                    cloned.bone = Some(pb.to_owned());
                }
                if cloned.offset[0].abs() < 1e-4 && cloned.offset[2].abs() < 1e-4 {
                    cloned.offset[0] = (cloned.offset[0] + parent_off.0).clamp(-220.0, 220.0);
                    cloned.offset[2] = (cloned.offset[2] + parent_off.1).clamp(-220.0, 220.0);
                }
                out.push(cloned);
            }
        }
        return;
    }
    match v {
        UeValue::Array(arr) => {
            for item in arr {
                extract_colliders_rec(item, external_sets, parent_bone, parent_off, out);
            }
        }
        UeValue::Struct(st) => {
            let local_bone = read_bone_or_socket(st);
            let local_bone_end = read_socket_end(st);
            let eff_bone = local_bone.as_deref().or(parent_bone);
            let local_off = read_collider_offset(st);
            let eff_off = match local_off {
                Some(lo) if lo.0.abs() > 1e-4 || lo.1.abs() > 1e-4 => lo,
                _ => parent_off,
            };

            let radius = fixed_point(struct_get_ci(st, &["Radius", "SphereRadius", "CapsuleRadius", "InnerRadius"]))
                .or_else(|| fixed_point(struct_get_ci(st, &["Diameter"])).map(|d| d * 0.5));
            let dim_val = struct_get_ci(st, &["Dimensions", "Extents", "HalfExtents", "BoxExtents", "HalfSize"]);
            let full_size_val = struct_get_ci(st, &["Size", "BoxSize"]);
            let ext_is_half = dim_val.is_some();
            let ext_vec = fixed_vec2(dim_val.or(full_size_val));
            let width =
                fixed_point(struct_get_ci(st, &["Width", "ExtentX", "BoxWidth"])).or_else(|| ext_vec.map(|e| e.0));
            let height =
                fixed_point(struct_get_ci(st, &["Height", "HalfHeight", "CapsuleHalfHeight", "ExtentY", "BoxHeight"]))
                    .or_else(|| ext_vec.map(|e| e.1));

            if radius.is_some() || width.is_some() || height.is_some() {
                let scale_xy = fixed_vec2(struct_get_ci(st, &["RelativeScale", "Scale", "WorldScale"]))
                    .map(|(sx, sy)| {
                        let sx = if sx.abs() > 1e-3 { sx.abs().clamp(0.25, 4.0) } else { 1.0 };
                        let sy = if sy.abs() > 1e-3 { sy.abs().clamp(0.25, 4.0) } else { 1.0 };
                        (sx, sy)
                    })
                    .unwrap_or((1.0, 1.0));
                let shape_ty = struct_get_ci(st, &["Type", "ShapeType"])
                    .and_then(UeValue::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let is_circle = shape_ty.contains("circle") || shape_ty.contains("sphere");
                let rot_deg = read_collider_rotation(st);

                // UE5 `FPfgCollider2D::Dimensions` stores half-extents for Box/Capsule, and diameter in X for Circle!
                let width_is_half =
                    ext_is_half || struct_get_ci(st, &["ExtentX", "HalfWidth", "HalfSize", "HalfExtents"]).is_some();
                let height_is_half = ext_is_half
                    || struct_get_ci(st, &["HalfHeight", "CapsuleHalfHeight", "ExtentY", "HalfSize", "HalfExtents"])
                        .is_some();

                let raw_hx = width.filter(|w| w.abs() > 1e-3).map(|w| {
                    let h = if width_is_half { w.abs() } else { w.abs() * 0.5 };
                    (h * scale_xy.0).clamp(22.0, 150.0)
                });
                let raw_hy = height.filter(|h| h.abs() > 1e-3).map(|h| {
                    let hh = if height_is_half { h.abs() } else { h.abs() * 0.5 };
                    (hh * scale_xy.1).clamp(22.0, 160.0)
                });
                let (hx, hy) = if is_circle {
                    // For `EPfgCollisionShapeType2D::Circle`, `Dimensions.X` is full diameter (e.g. 124 -> r=62).
                    let cr = radius
                        .map(|rad| (rad.abs() * scale_xy.0.max(scale_xy.1)).clamp(22.0, 90.0))
                        .or_else(|| {
                            width.filter(|w| w.abs() > 1e-3).map(|w| (w.abs() * 0.5 * scale_xy.0).clamp(22.0, 90.0))
                        })
                        .or_else(|| {
                            height.filter(|h| h.abs() > 1e-3).map(|h| (h.abs() * 0.5 * scale_xy.1).clamp(22.0, 90.0))
                        })
                        .unwrap_or(42.0);
                    (Some(cr), Some(cr))
                } else {
                    (raw_hx, raw_hy)
                };
                let r = radius
                    .map(|rad| (rad.abs() * scale_xy.0.max(scale_xy.1)).clamp(22.0, 90.0))
                    .unwrap_or_else(|| match (hx, hy) {
                        (Some(x), Some(y)) => x.min(y),
                        (Some(x), None) => x,
                        (None, Some(y)) => y,
                        (None, None) => 42.0,
                    })
                    .clamp(22.0, 90.0);
                let half_x = hx.unwrap_or(r).clamp(r, 150.0);
                let hh = hy.unwrap_or(r).clamp(r, 160.0);
                let capsule = hh > r + 4.0 || half_x > r + 4.0 || local_bone_end.is_some();
                let keys_str = st.keys().cloned().collect::<Vec<_>>().join(",");
                let ty_tag = if shape_ty.is_empty() { String::new() } else { format!(" ty={shape_ty}") };
                out.push(Ue5Collider {
                    bone: eff_bone.map(str::to_owned),
                    bone_end: local_bone_end,
                    offset: [eff_off.0.clamp(-220.0, 220.0), 0.0, eff_off.1.clamp(-220.0, 220.0)],
                    radius: r,
                    half_x,
                    half_height: hh,
                    rotation_deg: rot_deg,
                    capsule,
                    raw_fields: Some(format!("[{keys_str}]{ty_tag}")),
                });
                return;
            }
            for child in st.values() {
                extract_colliders_rec(child, external_sets, eff_bone, eff_off, out);
            }
        }
        _ => {}
    }
}

/// Parses all UE5 combat notifies on a single `AnimMontage` given its top-level `props` and its decoded inner exports
/// (`inner_by_path`: lowercased export object path -> `(class_short_name, decoded_props)`).
pub fn decode_montage_combat_notifies(
    props: &IndexMap<String, UeValue>,
    length: f64,
    inner_by_path: &IndexMap<String, (String, IndexMap<String, UeValue>)>,
    external_collider_sets: &IndexMap<String, Vec<Ue5Collider>>,
) -> DecodedCombatNotifies {
    let mut out = DecodedCombatNotifies::default();
    let Some(notifies) = props.get("Notifies").and_then(UeValue::as_array) else {
        return out;
    };

    for n in notifies.iter().filter_map(UeValue::as_struct) {
        let obj_ref = n.get("NotifyStateClass").or_else(|| n.get("Notify")).and_then(UeValue::as_object_path);
        let notify_name = n.get("NotifyName").and_then(UeValue::as_str).unwrap_or("");
        let seg_begin = ue_num(n.get("SegmentBeginTime"), 0.0);
        let link_val = ue_num(n.get("LinkValue"), f64::NAN);
        let t0 = if link_val.is_finite() {
            link_val
        } else {
            ue_num(n.get("Time"), ue_num(n.get("TriggerTimeOffset"), 0.0)) + seg_begin
        }
        .clamp(0.0, (length - 0.02).max(0.0));
        let dur = ue_num(n.get("Duration"), 0.08).clamp(0.02, (length - t0).max(0.02));

        let inner = obj_ref.as_deref().and_then(|p| {
            let low = p.to_ascii_lowercase();
            inner_by_path.get(&low).or_else(|| {
                let tail = low.rsplit([':', '.', '/']).next().unwrap_or(&low);
                inner_by_path.get(tail)
            })
        });
        let cls = inner.map_or(notify_name, |(c, _)| c.as_str());
        let cls_low = cls.to_ascii_lowercase();
        let ip = inner.map(|(_, p)| p);

        if cls_low.contains("hitbox") {
            let mut dmg = 6.0;
            let mut base_kb = 1150.0;
            let mut kb_scale = 11.0;
            let mut kb_dir = (0.88, 0.47);
            let mut has_base_kb = false;
            let mut has_kb_scale = false;
            let mut has_kb_dir = false;
            let mut hp_frames = 7i32;
            let mut hitstun_mult = 1.0;
            let mut kbi_mult = 1.0;
            let mut decay_tag = None;
            let mut vacuum = None;
            let mut colliders = Vec::new();
            let mut raw_keys = Vec::new();

            if let Some(ip) = ip {
                let hd = struct_get_ci(ip, &["HitboxData", "MvsHitboxData", "HitData", "AttackData", "DamageData"])
                    .and_then(UeValue::as_struct)
                    .unwrap_or(ip);
                raw_keys = hd.keys().take(12).cloned().collect();

                if let Some(d) = fixed_point(struct_get_ci(hd, &["Damage", "BaseDamage"]))
                    && (0.5..=60.0).contains(&d)
                {
                    dmg = d;
                }
                if let Some(kb) = fixed_point(struct_get_ci(hd, &["BaseKnockback", "BaseKnockBack", "Knockback"]))
                    && (0.0..=10_000.0).contains(&kb)
                {
                    base_kb = kb;
                    has_base_kb = true;
                }
                if let Some(ks) =
                    fixed_point(struct_get_ci(hd, &["KnockbackScaling", "KnockBackScaling", "ScalingKnockback"]))
                    && (0.0..=120.0).contains(&ks)
                {
                    kb_scale = ks;
                    has_kb_scale = true;
                }
                if let Some((kx, ky)) = fixed_vec2(struct_get_ci(
                    hd,
                    &[
                        "KnockbackDirection",
                        "KnockBackDirection",
                        "KnockbackDirectionVector",
                        "KnockBackDirectionVector",
                    ],
                )) && let Some(unit) = norm_dir2(kx, ky)
                {
                    kb_dir = unit;
                    has_kb_dir = true;
                } else if let Some(deg) = fixed_point(struct_get_ci(hd, &["KnockbackAngle", "Angle"]))
                    && (-360.0..=360.0).contains(&deg)
                {
                    let rad = deg.to_radians();
                    kb_dir = (rad.cos(), rad.sin());
                    has_kb_dir = true;
                }
                if let Some(UeValue::Int(f)) = struct_get_ci(
                    hd,
                    &["DefenderHitpauseFrames", "AttackerHitpauseFrames", "HitpauseFrames", "HitPauseFrames"],
                ) {
                    hp_frames = (*f as i32).clamp(0, 24);
                }
                if let Some(hs) =
                    fixed_point(struct_get_ci(hd, &["HitstunMultiplier", "HitStunMultiplier", "HitStunMult"]))
                    && (0.1..=4.0).contains(&hs)
                {
                    hitstun_mult = hs;
                }
                if let Some(kbi) = fixed_point(struct_get_ci(
                    hd,
                    &["KnockbackDirectionalInfluenceMultiplier", "KBIMultiplier", "KBI_Multiplier"],
                )) && (0.0..=3.0).contains(&kbi)
                {
                    kbi_mult = kbi;
                }
                decay_tag = struct_get_ci(hd, &["AttackDecayTag", "AttackDecayName"])
                    .and_then(UeValue::as_str)
                    .filter(|s| !s.is_empty() && *s != "None")
                    .map(str::to_owned);
                if let Some(vd) = struct_get_ci(hd, &["VacuumData", "VacuumInfo"]).and_then(UeValue::as_struct)
                    && struct_get_ci(vd, &["bUseVauumKnockback", "bUseVacuumKnockback", "UseVacuumKnockBack"])
                        .and_then(UeValue::as_bool)
                        == Some(true)
                {
                    let socket = struct_get_ci(vd, &["VacuumSocket", "VacuumTargetSocket"])
                        .and_then(UeValue::as_str)
                        .filter(|s| !s.is_empty() && *s != "None")
                        .unwrap_or("VacuumFront")
                        .to_owned();
                    let offset = fixed_vec2(struct_get_ci(vd, &["VacuumSocketOffset"])).unwrap_or((0.0, 0.0));
                    let vdur = fixed_point(struct_get_ci(vd, &["VacuumDuration"])).unwrap_or(0.16).clamp(0.05, 0.45);
                    let vstr = fixed_point(struct_get_ci(vd, &["VacuumStrengthAlpha"])).unwrap_or(0.80).clamp(0.1, 1.0);
                    vacuum = Some(Ue5Vacuum { socket, offset, duration: vdur, strength: vstr });
                }

                let notify_bone = read_bone_or_socket(ip);
                let notify_off = read_collider_offset(ip).unwrap_or((0.0, 0.0));
                if let Some(cs) = struct_get_ci(
                    ip,
                    &["ColliderSet", "ColliderShapes", "Shapes", "Colliders", "HitboxShapes", "CollisionShapes"],
                ) {
                    extract_colliders_rec(
                        cs,
                        external_collider_sets,
                        notify_bone.as_deref(),
                        notify_off,
                        &mut colliders,
                    );
                }
                if colliders.is_empty() {
                    for (k, val) in ip {
                        if !k.eq_ignore_ascii_case("HitboxData") {
                            extract_colliders_rec(
                                val,
                                external_collider_sets,
                                notify_bone.as_deref(),
                                notify_off,
                                &mut colliders,
                            );
                        }
                    }
                }
            }

            out.hitboxes.push(Ue5HitboxNotify {
                t: t0,
                dur,
                damage: dmg,
                base_kb,
                kb_scaling: kb_scale,
                kb_dir,
                has_base_kb,
                has_kb_scale,
                has_kb_dir,
                hitpause_frames: hp_frames,
                hitstun_mult,
                kbi_mult,
                attack_decay_tag: decay_tag,
                vacuum,
                colliders,
                raw_keys,
            });
        } else if cls_low.contains("distanceovertimemovecommand") || cls_low.contains("launchmovecommand") {
            let is_dot = cls_low.contains("distanceovertimemovecommand");
            let mut vec_xy = (0.0, 0.0);
            let mut is_distance = is_dot;
            let mut stop_on_end = is_dot;
            if let Some(ip) = ip {
                let mut scopes: Vec<&IndexMap<String, UeValue>> = Vec::with_capacity(4);
                for key in ["LaunchParameters", "MoveParameters", "MoveCommand", "CommandData", "Parameters", "Data"] {
                    if let Some(st) = struct_get_ci(ip, &[key]).and_then(UeValue::as_struct) {
                        scopes.push(st);
                    }
                }
                scopes.push(ip);
                for lp in scopes {
                    if let Some(v) = fixed_vec2(struct_get_ci(lp, &["Distance", "Displacement", "MoveVector"]))
                        && (v.0.abs() > 1.0 || v.1.abs() > 1.0)
                    {
                        vec_xy = v;
                        is_distance = true;
                        break;
                    }
                    if let Some(v) = fixed_vec2(struct_get_ci(
                        lp,
                        &["Velocity", "LaunchVelocity", "MoveVelocity", "Impulse", "LaunchVector", "Direction"],
                    )) && (v.0.abs() > 1e-3 || v.1.abs() > 1e-3)
                    {
                        // If a unit Direction vector is accompanied by Speed/LaunchSpeed, scale it!
                        let mag = (v.0 * v.0 + v.1 * v.1).sqrt();
                        let speed =
                            fixed_point(struct_get_ci(lp, &["Speed", "LaunchSpeed", "MaxSpeed"])).unwrap_or(0.0);
                        vec_xy = if mag <= 1.5 && speed.abs() > 1.0 { (v.0 * speed, v.1 * speed) } else { v };
                        is_distance = false;
                        break;
                    }
                    let hspd = fixed_point(struct_get_ci(lp, &["HorizontalSpeed", "SpeedX", "ForwardSpeed"]));
                    let vspd = fixed_point(struct_get_ci(lp, &["VerticalSpeed", "SpeedY", "UpSpeed"]));
                    if hspd.is_some() || vspd.is_some() {
                        let vx = hspd.unwrap_or(0.0);
                        let vy = vspd.unwrap_or(0.0);
                        if vx.abs() > 1.0 || vy.abs() > 1.0 {
                            vec_xy = (vx, vy);
                            is_distance = false;
                            break;
                        }
                    }
                    let speed = fixed_point(struct_get_ci(lp, &["Speed", "LaunchSpeed"])).unwrap_or(0.0);
                    if speed.abs() > 1.0 {
                        vec_xy = (speed, 0.0);
                        is_distance = false;
                        break;
                    }
                }
                if let Some(stop) = struct_get_ci(ip, &["EndMoveCommandOnNotifyEnd"]).and_then(UeValue::as_bool) {
                    stop_on_end = stop;
                }
            }
            if vec_xy.0.abs() > 1.0 || vec_xy.1.abs() > 1.0 {
                // `AnimNotify_MoveCommand_C`'s `MoveVector` is total displacement in cm (mvs-sim divides by `dur`!).
                // Never divide a UE5 `Distance` by `dur` here; instead convert velocities by multiplying by `dur`.
                let (vx, vy) = if is_dot {
                    let (dx, dy) = if is_distance { vec_xy } else { (vec_xy.0 * dur, vec_xy.1 * dur) };
                    (dx.clamp(-420.0, 420.0), dy.clamp(-420.0, 420.0))
                } else {
                    (vec_xy.0.clamp(-2000.0, 2000.0), vec_xy.1.clamp(-2000.0, 2000.0))
                };
                out.moves.push(Ue5MoveNotify {
                    t: t0,
                    dur,
                    kind: if is_dot { Ue5MoveKind::DistanceOverTime } else { Ue5MoveKind::Launch },
                    vec_xy: (vx, vy),
                    gravity: 1.0,
                    stop_on_end,
                });
            }
        } else if cls_low.contains("gravitymovecommand") {
            let grav =
                ip.and_then(|p| fixed_point(struct_get_ci(p, &["GravityOverride"]))).unwrap_or(0.15).clamp(0.0, 3.0);
            out.moves.push(Ue5MoveNotify {
                t: t0,
                dur,
                kind: Ue5MoveKind::Gravity,
                vec_xy: (0.0, 0.0),
                gravity: grav,
                stop_on_end: true,
            });
        } else if cls_low.contains("clampmovecommand") {
            out.moves.push(Ue5MoveNotify {
                t: t0,
                dur,
                kind: Ue5MoveKind::Clamp,
                vec_xy: (600.0, 600.0),
                gravity: 1.0,
                stop_on_end: true,
            });
        } else if cls_low.contains("chargeattack") {
            let dmg_m =
                ip.and_then(|p| fixed_point(struct_get_ci(p, &["DamageMultiplier"]))).unwrap_or(1.4).clamp(1.0, 2.5);
            let kb_m = ip
                .and_then(|p| fixed_point(struct_get_ci(p, &["KnockbackMultiplier"])))
                .unwrap_or(1.35)
                .clamp(1.0, 2.5);
            let btn = ip.and_then(|p| struct_get_ci(p, &["HoldingButton"])).and_then(UeValue::as_str).unwrap_or("");
            out.charges.push(Ue5ChargeNotify {
                t: t0,
                dur,
                dmg_mult: dmg_m,
                kb_mult: kb_m,
                is_special: btn.to_ascii_lowercase().contains("special"),
            });
        } else if cls_low.contains("spawnnotify") {
            let mut hint = String::new();
            let mut offset_xy = (75.0, 105.0);
            let mut vel_xy = (1650.0, 0.0);
            if let Some(ip) = ip
                && let Some(sd) = struct_get_ci(ip, &["SpawnerData"]).and_then(UeValue::as_struct)
            {
                let mut parts: Vec<String> = Vec::new();
                for v in sd.values() {
                    if let Some(p) = v.as_object_path() {
                        parts.push(p);
                    } else if let Some(s) = v.as_str()
                        && !s.is_empty()
                        && s != "None"
                    {
                        parts.push(s.to_owned());
                    }
                }
                hint = parts.join(" ");
                if let Some(off) = fixed_vec2(struct_get_ci(sd, &["Offset", "SpawnOffset"])) {
                    offset_xy = (off.0.clamp(-200.0, 200.0), off.1.clamp(-100.0, 220.0));
                }
                if let Some(vel) = fixed_vec2(struct_get_ci(sd, &["Velocity", "InitialVelocity"]))
                    && (vel.0.abs() + vel.1.abs() > 10.0)
                {
                    vel_xy = (vel.0.clamp(-2600.0, 2600.0), vel.1.clamp(-2600.0, 2600.0));
                }
            }
            out.spawns.push(Ue5SpawnNotify { t: t0, dur, hint, offset_xy, vel_xy });
        } else if cls_low.contains("actionbranch") {
            out.branches.push(Ue5BranchNotify { t: t0, dur, immediate: cls_low.contains("immediate") });
        }
    }

    out
}

/// Chooses tight bone-tracked hitbox tags for a move when its `ColliderSet` didn't inline concrete colliders.
pub fn choose_fallback_hitbox_tags(montage_name: &str, uses_guitar: bool) -> Vec<String> {
    let l = montage_name.to_ascii_lowercase();
    if uses_guitar {
        // Track ONLY the two tight spheres on the Axe Bass shaft & blade (`GuitarHitBox`).
        return vec!["GuitarHitBox".into()];
    }
    if l.contains("air_neutral") {
        vec!["WideSpinHitBox".into()]
    } else if l.contains("air_down") || l.contains("special_down") {
        vec!["DownSweepHitBox".into(), "RightFootHitBox".into(), "LeftFootHitBox".into()]
    } else if l.contains("air_up") || l.contains("attack_up") || l.contains("special_up") {
        vec!["UpSweepHitBox".into(), "RightHandHitBox".into(), "LeftHandHitBox".into()]
    } else if l.contains("combo") || l.contains("attack_neutral") || l.contains("air_forward") {
        vec!["RightHandHitBox".into(), "LeftHandHitBox".into(), "FrontSweepHitBox".into()]
    } else {
        vec!["FrontSweepHitBox".into(), "BodyHitBox".into()]
    }
}

fn default_move_kb(montage_key: &str, slot: HitSlotHint<'_>) -> (f64, f64, (f64, f64), bool) {
    let l = montage_key.to_ascii_lowercase();
    let d = slot.direction.to_ascii_lowercase();
    // Strictly match Jab 1 & Jab 2 linkers (NEVER `slot.combo_step == 1` alone, which also tags Ground Down/Neutral/Up!).
    let is_jab_linker = !slot.is_air
        && !slot.is_special
        && (l.contains("combo_01") || l.contains("combo_02") || l.contains("combo1") || l.contains("combo2"))
        && !l.contains("combo_03")
        && !l.contains("combo3");
    if is_jab_linker {
        return (380.0, 0.8, (0.96, 0.28), true);
    }
    let is_air_down = (slot.is_air && d.contains("down")) || l.contains("air_down") || l.contains("air_special_down");
    if is_air_down {
        return (1250.0, 14.0, (0.20, -0.98), false);
    }
    let is_up = d.contains("up") || l.contains("_up") || l.contains("air_up") || l.contains("special_up");
    if is_up {
        return (1350.0, 15.0, (0.18, 0.98), false);
    }
    let is_gnd_down = (!slot.is_air && d.contains("down")) || l.contains("attack_down") || l.contains("special_down");
    if is_gnd_down {
        return (1150.0, 12.0, (0.38, 0.92), false);
    }
    let is_neutral = d.contains("neutral") || l.contains("air_neutral") || l.contains("attack_neutral");
    if is_neutral && !slot.is_special {
        return (1050.0, 10.5, (0.76, 0.65), false);
    }
    if slot.is_special {
        return (1400.0, 14.5, (0.88, 0.47), false);
    }
    (1280.0, 13.0, (0.88, 0.47), false)
}

/// Converts a decoded [`Ue5HitboxNotify`] into a native MVS Classic `AnimNotify_Hitframe_C` notify (and emits any
/// concrete collider shapes into `extra_shapes` so they are baked into the character's `BoxIndex`).
pub fn build_hitframe_notify(
    montage_key: &str,
    hit_idx: usize,
    hb: &Ue5HitboxNotify,
    uses_guitar: bool,
    slot: HitSlotHint<'_>,
    extra_shapes: &mut Vec<BakeShapeDef>,
) -> Notify {
    let mut tags = Vec::new();
    for (ci, c) in hb.colliders.iter().enumerate() {
        let tag = format!("UE5Hit_{montage_key}_{hit_idx}_{ci}");
        // UE5 `FPfgCollider2D` offsets are 2D fighting-plane `(fwd, up)` offsets around the tracked bone/socket
        // position, so keep `bone_space = false` (tracks bone translation without wrist/foot roll skewing into depth).
        // Unboned offsets <= 65 cm are relative to fighter COM rather than floor-level Root.
        let bone_space = false;
        let bone = c.bone.clone().unwrap_or_else(|| if c.offset[2] > 65.0 { "Root".into() } else { "__COM__".into() });
        // mvs-sim `BoxSampler::build` rejects `BoxKind::Hit` shapes with `capsule: true` unless they only overlap
        // `Pawn` (ignoring hurtboxes!). Decompose elongated or two-socket capsules into 2-3 overlapping hit spheres
        // sharing `tag`, so every UE5 shape hits hurtboxes cleanly without failing `BoxSampler::new`.
        let base_r = c.radius.clamp(22.0, 90.0);
        let ml_hit = montage_key.to_ascii_lowercase();
        let r = if ml_hit.contains("air_forward") { (base_r * 1.24).clamp(32.0, 96.0) } else { base_r };
        let distinct_end = c.bone_end.as_deref().filter(|end| !end.eq_ignore_ascii_case(&bone));
        if let Some(end_bone) = distinct_end {
            for (si, lerp_t) in [0.0, 0.5, 1.0].into_iter().enumerate() {
                let name = if si == 0 { format!("Shape_{tag}") } else { format!("Shape_{tag}_{si}") };
                extra_shapes.push(BakeShapeDef {
                    name,
                    kind: BoxKind::Hit,
                    bone: bone.clone(),
                    bone2: Some(end_bone.to_owned()),
                    lerp_t,
                    tags: vec![tag.clone()],
                    loc: c.offset,
                    bone_space,
                    radius: r,
                    half_height: r,
                    capsule: false,
                    abs_scale: true,
                });
            }
        } else {
            let horiz_span = (c.half_x - base_r).clamp(0.0, 90.0);
            let vert_span = (c.half_height - base_r).clamp(0.0, 90.0);
            let offsets: Vec<[f64; 3]> = if horiz_span > 6.0 || vert_span > 6.0 {
                let (base_sx, base_sz, major) =
                    if horiz_span >= vert_span { (horiz_span, 0.0, horiz_span) } else { (0.0, vert_span, vert_span) };
                let (sx, sz) = if c.rotation_deg.abs() > 1.0 {
                    let rad = c.rotation_deg.to_radians();
                    let (sin_r, cos_r) = rad.sin_cos();
                    (base_sx * cos_r - base_sz * sin_r, base_sx * sin_r + base_sz * cos_r)
                } else {
                    (base_sx, base_sz)
                };
                if major > base_r * 1.15 {
                    vec![
                        [c.offset[0] - sx, c.offset[1], c.offset[2] - sz],
                        c.offset,
                        [c.offset[0] + sx, c.offset[1], c.offset[2] + sz],
                    ]
                } else {
                    vec![
                        [c.offset[0] - sx, c.offset[1], c.offset[2] - sz],
                        [c.offset[0] + sx, c.offset[1], c.offset[2] + sz],
                    ]
                }
            } else {
                vec![c.offset]
            };
            for (si, loc) in offsets.into_iter().enumerate() {
                let name = if si == 0 { format!("Shape_{tag}") } else { format!("Shape_{tag}_{si}") };
                extra_shapes.push(BakeShapeDef {
                    name,
                    kind: BoxKind::Hit,
                    bone: bone.clone(),
                    bone2: None,
                    lerp_t: 0.0,
                    tags: vec![tag.clone()],
                    loc,
                    bone_space,
                    radius: r,
                    half_height: r,
                    capsule: false,
                    abs_scale: true,
                });
            }
        }
        tags.push(tag);
    }
    if tags.is_empty() {
        tags = choose_fallback_hitbox_tags(montage_key, uses_guitar);
    }
    let push_unique = |list: &mut Vec<String>, t: &str| {
        if !list.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            list.push(t.to_owned());
        }
    };
    let ml = montage_key.to_ascii_lowercase();
    if uses_guitar {
        // Always include the Axe Bass shaft & blade spheres so guitar swings (Air Forward, Jab 1/2, Down Attack,
        // Rock Out, Stance Swap) have full coverage across the whole blade!
        push_unique(&mut tags, "GuitarHitBox");
    }
    if ml.contains("combo_01") || ml.contains("combo1") {
        push_unique(&mut tags, "FrontSweepHitBox");
        push_unique(&mut tags, "RightHandHitBox");
    } else if ml.contains("combo_02")
        || ml.contains("combo2")
        || ml.contains("combo_03")
        || ml.contains("combo3")
        || ml.contains("attack_down")
        || ml.contains("air_forward")
    {
        push_unique(&mut tags, "FrontSweepHitBox");
        if ml.contains("combo_03") || ml.contains("combo3") || ml.contains("air_forward") {
            push_unique(&mut tags, "WideSpinHitBox");
        }
    } else if ml.contains("attack_neutral")
        || ml.contains("air_neutral_special")
        || ml.contains("special_forward_intro")
        || ml.contains("special_neutral")
        || ml.contains("finisher")
    {
        push_unique(&mut tags, "WideSpinHitBox");
        push_unique(&mut tags, "FrontSweepHitBox");
        if ml.contains("attack_neutral") {
            push_unique(&mut tags, "RightHandHitBox");
            push_unique(&mut tags, "LeftHandHitBox");
        }
    }

    let (def_bkb, def_kbs, def_dir, is_jab_linker) = default_move_kb(montage_key, slot);
    let mut base_kb = if hb.has_base_kb { hb.base_kb } else { def_bkb };
    let mut kb_scaling = if hb.has_kb_scale { hb.kb_scaling } else { def_kbs };
    let mut kb_dir = if hb.has_kb_dir { hb.kb_dir } else { def_dir };
    let mut hitstun_mult = hb.hitstun_mult;
    let mut hp_frames = hb.hitpause_frames;
    let mut vacuum = hb.vacuum.clone();

    // Ensure Jab 1 (Slash & Rock Swipe) stays a true horizontal combo linker straight into the Bass Strum finisher.
    if is_jab_linker {
        base_kb = base_kb.min(180.0);
        kb_scaling = kb_scaling.min(0.25);
        kb_dir = (0.96, 0.18);
        hitstun_mult = hitstun_mult.max(1.80);
        hp_frames = hp_frames.clamp(3, 5);
        vacuum = Some(Ue5Vacuum { socket: "VacuumFront".into(), offset: (0.0, 0.0), duration: 0.18, strength: 0.92 });
    } else if slot.is_multi_hit_linker {
        // Non-final hits of multi-hit attacks (Ground Neutral Stake Spin, Rock Out) pull tightly into the follow-up
        // hit instead of knocking opponents out of range!
        if ml.contains("attack_neutral") {
            base_kb = base_kb.min(70.0);
            kb_scaling = kb_scaling.min(0.08);
            kb_dir = (0.94, 0.12);
            hitstun_mult = hitstun_mult.max(2.15);
            hp_frames = hp_frames.clamp(3, 4);
            vacuum =
                Some(Ue5Vacuum { socket: "VacuumFront".into(), offset: (0.0, 0.0), duration: 0.26, strength: 0.96 });
        } else {
            base_kb = base_kb.min(140.0);
            kb_scaling = kb_scaling.min(0.20);
            kb_dir = if ml.contains("attack_down") { (0.55, 0.83) } else { (0.94, 0.14) };
            hitstun_mult = hitstun_mult.max(1.90);
            hp_frames = hp_frames.clamp(3, 5);
            vacuum =
                Some(Ue5Vacuum { socket: "VacuumFront".into(), offset: (0.0, 0.0), duration: 0.20, strength: 0.94 });
        }
    }

    let mut p = DataProps::new();
    p.insert("Damage".into(), DataValue::Num(hb.damage));
    p.insert("BaseKnockBack".into(), DataValue::Num(base_kb));
    p.insert("KnockBackScaling".into(), DataValue::Num(kb_scaling));
    let mut dir_p = DataProps::new();
    dir_p.insert("X".into(), DataValue::Num(kb_dir.0));
    dir_p.insert("Y".into(), DataValue::Num(kb_dir.1));
    p.insert("KnockBackDirection".into(), DataValue::Obj(dir_p));
    p.insert("HitReaction".into(), DataValue::Num(if base_kb >= 1450.0 { 2.0 } else { 1.0 }));
    p.insert("HitPauseTime".into(), DataValue::Num(f64::from(hp_frames) / 60.0));
    p.insert("HitStunMult".into(), DataValue::Num(hitstun_mult));
    p.insert("KBI_Multiplier".into(), DataValue::Num(hb.kbi_mult));
    p.insert("HitEachActorOnlyOnce".into(), DataValue::Bool(true));
    p.insert("ApplyHitPauseToDamageDealer".into(), DataValue::Bool(true));
    p.insert("PlayOnHitEffects".into(), DataValue::Bool(true));
    let hit_vfx = if base_kb >= 1400.0 || slot.is_special { slot.on_hit_vfx_big } else { slot.on_hit_vfx_normal };
    if let Some(vfx) = hit_vfx {
        p.insert("OnHitEffectOverride".into(), DataValue::Str(vfx.to_owned()));
    }
    p.insert("HitBoxTags".into(), DataValue::Arr(tags.into_iter().map(DataValue::Str).collect()));
    if let Some(ref decay) = hb.attack_decay_tag {
        p.insert("AttackDecayName".into(), DataValue::Str(decay.clone()));
    }
    if let Some(ref vac) = vacuum {
        p.insert("VacuumKnockback".into(), DataValue::Bool(true));
        let mut vp = DataProps::new();
        vp.insert("UseVacuumKnockBack".into(), DataValue::Bool(true));
        vp.insert("VacuumStrengthAlpha".into(), DataValue::Num(vac.strength));
        vp.insert("VacuumTowardsInstigatingFighter".into(), DataValue::Bool(true));
        vp.insert("VacuumTargetSocket".into(), DataValue::Str(vac.socket.clone()));
        let mut voff = DataProps::new();
        // `mvs-sim` `vacuum_knockback` reads 2D `(X=fwd, Y=up)` via `vec_of`.
        voff.insert("X".into(), DataValue::Num(vac.offset.0));
        voff.insert("Y".into(), DataValue::Num(vac.offset.1));
        vp.insert("VacuumSocketOffset".into(), DataValue::Obj(voff));
        vp.insert("VacuumDuration".into(), DataValue::Num(vac.duration));
        p.insert("VacuumInfo".into(), DataValue::Obj(vp));
    }

    let dur = if slot.is_multi_hit_linker { hb.dur.max(0.10) } else { hb.dur };
    Notify {
        cls: "AnimNotify_Hitframe_C".into(),
        inst: None,
        t: hb.t,
        dur,
        state: true,
        tick: NotifyTick::Queued,
        track: 1,
        p,
        seq: None,
        slot: None,
    }
}

/// Builds a fallback move-aware `AnimNotify_Hitframe_C` when an attack/special montage had no decoded UE5
/// `MvsHitboxSetAnimNotifyState`.
pub fn build_default_hitframe_notify(
    montage_key: &str,
    t: f64,
    dur: f64,
    uses_guitar: bool,
    slot: HitSlotHint<'_>,
) -> Notify {
    let (base_kb, kb_scaling, kb_dir, is_jab) = default_move_kb(montage_key, slot);
    let damage = if is_jab {
        3.5
    } else if slot.is_special {
        7.5
    } else {
        6.0
    };
    let hb = Ue5HitboxNotify {
        t,
        dur,
        damage,
        base_kb,
        kb_scaling,
        kb_dir,
        has_base_kb: true,
        has_kb_scale: true,
        has_kb_dir: true,
        hitpause_frames: if is_jab { 4 } else { 7 },
        hitstun_mult: if is_jab { 1.15 } else { 1.0 },
        kbi_mult: 1.0,
        attack_decay_tag: None,
        vacuum: None,
        colliders: Vec::new(),
        raw_keys: Vec::new(),
    };
    let mut unused = Vec::new();
    build_hitframe_notify(montage_key, 0, &hb, uses_guitar, slot, &mut unused)
}

/// Converts a decoded [`Ue5MoveNotify`] into a native MVS Classic movement notify.
pub fn build_move_notify(mv: &Ue5MoveNotify) -> Notify {
    let mut p = DataProps::new();
    match mv.kind {
        Ue5MoveKind::DistanceOverTime => {
            let mut v = DataProps::new();
            v.insert("X".into(), DataValue::Num(mv.vec_xy.0));
            v.insert("Y".into(), DataValue::Num(mv.vec_xy.1));
            p.insert("MoveVector".into(), DataValue::Obj(v));
            p.insert("StopOnEnd".into(), DataValue::Bool(mv.stop_on_end));
            p.insert("XYOverride".into(), DataValue::Bool(mv.vec_xy.0.abs() > 1.0));
            p.insert("ZOverride".into(), DataValue::Bool(mv.vec_xy.1.abs() > 1.0));
            Notify {
                cls: "AnimNotify_MoveCommand_C".into(),
                inst: None,
                t: mv.t,
                dur: mv.dur,
                state: true,
                tick: NotifyTick::Queued,
                track: 2,
                p,
                seq: None,
                slot: None,
            }
        }
        Ue5MoveKind::Launch => {
            let mut v = DataProps::new();
            v.insert("X".into(), DataValue::Num(0.0));
            v.insert("Y".into(), DataValue::Num(mv.vec_xy.0));
            v.insert("Z".into(), DataValue::Num(mv.vec_xy.1));
            p.insert("LaunchDirection".into(), DataValue::Obj(v));
            p.insert("XYOverride".into(), DataValue::Bool(mv.vec_xy.0.abs() > 1.0));
            p.insert("ZOverride".into(), DataValue::Bool(mv.vec_xy.1.abs() > 1.0));
            Notify {
                cls: "AnimNotify_LaunchSelf_C".into(),
                inst: None,
                t: mv.t,
                dur: mv.dur,
                state: true,
                tick: NotifyTick::Queued,
                track: 2,
                p,
                seq: None,
                slot: None,
            }
        }
        Ue5MoveKind::Gravity => {
            p.insert("NewGravityScale".into(), DataValue::Num(mv.gravity));
            Notify {
                cls: "AnimNotify_SetGravity_C".into(),
                inst: None,
                t: mv.t,
                dur: mv.dur,
                state: true,
                tick: NotifyTick::Queued,
                track: 3,
                p,
                seq: None,
                slot: None,
            }
        }
        Ue5MoveKind::Clamp => {
            p.insert("SpeedClamp".into(), DataValue::Bool(true));
            let mut lo = DataProps::new();
            lo.insert("X".into(), DataValue::Num(-mv.vec_xy.0.abs()));
            lo.insert("Y".into(), DataValue::Num(-mv.vec_xy.1.abs()));
            let mut hi = DataProps::new();
            hi.insert("X".into(), DataValue::Num(mv.vec_xy.0.abs()));
            hi.insert("Y".into(), DataValue::Num(mv.vec_xy.1.abs()));
            p.insert("SpeedClampMin".into(), DataValue::Obj(lo));
            p.insert("SpeedClampMax".into(), DataValue::Obj(hi));
            Notify {
                cls: "AnimNotify_LaunchSelf_C".into(),
                inst: None,
                t: mv.t,
                dur: mv.dur,
                state: true,
                tick: NotifyTick::Queued,
                track: 3,
                p,
                seq: None,
                slot: None,
            }
        }
    }
}

/// Builds a native `AnimNotify_Spawner_C` spawning `actor_class` (e.g. `CustomProjectileA_C` Stake or
/// `CustomProjectileB_C` Amp/Note) forward from the fighter.
pub fn build_spawner_notify(
    actor_class: &str,
    t: f64,
    offset_yz: (f64, f64),
    dir_yz: (f64, f64),
    initial_speed: f64,
    max_speed: f64,
) -> Notify {
    let mut p = DataProps::new();
    p.insert("ActorClass".into(), DataValue::Str(actor_class.to_owned()));
    p.insert("Socket".into(), DataValue::Str("None".into()));
    p.insert("AttachToActor".into(), DataValue::Bool(false));
    p.insert("InitialSpeed".into(), DataValue::Num(initial_speed));
    p.insert("MaxSpeed".into(), DataValue::Num(max_speed));

    let mut dir = DataProps::new();
    dir.insert("X".into(), DataValue::Num(0.0));
    dir.insert("Y".into(), DataValue::Num(dir_yz.0));
    dir.insert("Z".into(), DataValue::Num(dir_yz.1));
    p.insert("InitialMovementDirection".into(), DataValue::Obj(dir));

    let mut trans = DataProps::new();
    trans.insert("X".into(), DataValue::Num(0.0));
    trans.insert("Y".into(), DataValue::Num(offset_yz.0));
    trans.insert("Z".into(), DataValue::Num(offset_yz.1));
    let mut scale = DataProps::new();
    scale.insert("X".into(), DataValue::Num(1.0));
    scale.insert("Y".into(), DataValue::Num(1.0));
    scale.insert("Z".into(), DataValue::Num(1.0));
    let mut tf = DataProps::new();
    tf.insert("Translation".into(), DataValue::Obj(trans));
    tf.insert("Scale3D".into(), DataValue::Obj(scale));
    p.insert("Transforms".into(), DataValue::Obj(tf));

    Notify {
        cls: "AnimNotify_Spawner_C".into(),
        inst: None,
        t,
        dur: 0.05,
        state: true,
        tick: NotifyTick::Queued,
        track: 5,
        p,
        seq: None,
        slot: None,
    }
}

/// Builds a stick-aimable projectile pair (`AnimNotify_Spawner_C` with `AimOn: true` spanning `aim_start..aim_end`,
/// plus `AnimNotify_ActivateSpawned_C` on `ProjectileAimer_C` at `fire_t`) so the player can aim throws up/down with
/// the left stick!
#[allow(clippy::too_many_arguments)]
pub fn build_aimed_spawner_notifies(
    actor_class: &str,
    aim_start: f64,
    fire_t: f64,
    aim_end: f64,
    offset_yz: (f64, f64),
    initial_speed: f64,
    max_speed: f64,
    min_deg: f64,
    max_deg: f64,
    aim_speed: f64,
) -> (Notify, Notify) {
    let mut sp = build_spawner_notify(actor_class, aim_start, offset_yz, (1.0, 0.0), initial_speed, max_speed);
    sp.dur = (aim_end - aim_start).max(0.10);
    sp.p.insert("AimOn".into(), DataValue::Bool(true));

    let mut start_dir = DataProps::new();
    start_dir.insert("X".into(), DataValue::Num(0.0));
    start_dir.insert("Y".into(), DataValue::Num(1.0));
    start_dir.insert("Z".into(), DataValue::Num(0.0));
    let mut aim_info = DataProps::new();
    aim_info.insert("AimType".into(), DataValue::Num(0.0));
    aim_info.insert("StartAimDirection".into(), DataValue::Obj(start_dir));
    aim_info.insert("AimAngleMin".into(), DataValue::Num(min_deg));
    aim_info.insert("AimAngleMax".into(), DataValue::Num(max_deg));
    aim_info.insert("AimSpeed".into(), DataValue::Num(aim_speed));
    aim_info.insert("OnlyUseInputeY".into(), DataValue::Bool(false));
    aim_info.insert("UseRightStickToAim".into(), DataValue::Bool(false));
    aim_info.insert("LockAimDirection".into(), DataValue::Bool(false));
    sp.p.insert("AimInfo".into(), DataValue::Obj(aim_info));

    let mut act_p = DataProps::new();
    act_p.insert("SpawnedActorClass".into(), DataValue::Str("ProjectileAimer_C".into()));
    act_p.insert("ActivateLastObject".into(), DataValue::Bool(true));
    act_p.insert("ActivateAllObjects".into(), DataValue::Bool(false));
    act_p.insert("ActivateFirstObject".into(), DataValue::Bool(false));
    act_p.insert("ActivateOnEnd?".into(), DataValue::Bool(false));
    let act = Notify {
        cls: "AnimNotify_ActivateSpawned_C".into(),
        inst: None,
        t: fire_t,
        dur: 0.05,
        state: true,
        tick: NotifyTick::Queued,
        track: 5,
        p: act_p,
        seq: None,
        slot: None,
    };

    (sp, act)
}

/// Builds a native `AnimNotify_PlayVFX_C` notify using a verified particle system name from the player's Open Beta
/// base store `"particles"` pack. Use `socket = "None"` for unattached bursts (shockwaves, slams, slashes) and a body
/// bone name (e.g. `"fml_un_COM"`) with `kill_on_end = true` for attached loops (charge glow, bat aura).
pub fn build_play_vfx_notify(
    vfx_name: &str,
    socket: &str,
    t: f64,
    dur: f64,
    loc: [f64; 3],
    scale: f64,
    kill_on_end: bool,
) -> Notify {
    let mut p = DataProps::new();
    p.insert("ParticleTeam0".into(), DataValue::Str(vfx_name.to_owned()));
    p.insert("ParticleTeam1".into(), DataValue::Str(vfx_name.to_owned()));
    p.insert("TeamVFX?".into(), DataValue::Bool(false));
    p.insert("UseTeamColorParam?".into(), DataValue::Bool(true));
    p.insert("UseLocalOnlineColoring".into(), DataValue::Bool(true));
    p.insert("SocketName".into(), DataValue::Str(socket.to_owned()));
    p.insert("KillOnNotifyEnd".into(), DataValue::Bool(kill_on_end));

    let mut loc_p = DataProps::new();
    loc_p.insert("X".into(), DataValue::Num(loc[0]));
    loc_p.insert("Y".into(), DataValue::Num(loc[1]));
    loc_p.insert("Z".into(), DataValue::Num(loc[2]));
    p.insert("Location".into(), DataValue::Obj(loc_p));

    let mut scale_p = DataProps::new();
    scale_p.insert("X".into(), DataValue::Num(scale));
    scale_p.insert("Y".into(), DataValue::Num(scale));
    scale_p.insert("Z".into(), DataValue::Num(scale));
    p.insert("VFX Scale".into(), DataValue::Obj(scale_p));

    Notify {
        cls: "AnimNotify_PlayVFX_C".into(),
        inst: None,
        t,
        dur: dur.max(0.05),
        state: true,
        tick: NotifyTick::Queued,
        track: 8,
        p,
        seq: None,
        slot: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_q32_32_fixed_points_from_real_marceline_values() {
        let mut s = IndexMap::new();
        s.insert("Data".into(), UeValue::Int(30_064_771_072));
        assert!((fixed_point(Some(&UeValue::Struct(s))).unwrap() - 7.0).abs() < 1e-6);

        let mut kb = IndexMap::new();
        kb.insert("Data".into(), UeValue::Int(7_945_689_497_600));
        assert!((fixed_point(Some(&UeValue::Struct(kb))).unwrap() - 1850.0).abs() < 1e-4);

        let mut v = IndexMap::new();
        v.insert("X".into(), UeValue::Int(4_294_967_296));
        v.insert("Y".into(), UeValue::Int(2_576_980_480));
        let (x, y) = fixed_vec2(Some(&UeValue::Struct(v))).unwrap();
        assert!((x - 1.0).abs() < 1e-6);
        assert!((y - 0.6).abs() < 1e-4);
    }

    #[test]
    fn jab_combo_and_multi_hit_linkers_use_horizontal_vacuum_kb_and_down_air_spikes() {
        let jab = build_default_hitframe_notify(
            "C031_Attack_Combo_01_Montage",
            0.1,
            0.08,
            false,
            HitSlotHint { is_air: false, is_special: false, combo_step: 1, direction: "Forward", ..Default::default() },
        );
        assert!(jab.p.get("BaseKnockBack").and_then(DataValue::as_f64).unwrap() <= 260.0);
        assert_eq!(jab.p.get("VacuumKnockback").and_then(DataValue::as_bool), Some(true));
        let jab_dir = jab.p.get("KnockBackDirection").and_then(DataValue::as_obj).unwrap();
        assert!(jab_dir.get("X").and_then(DataValue::as_f64).unwrap() > 0.9);
        assert!(jab_dir.get("Y").and_then(DataValue::as_f64).unwrap() < 0.3);
        let voff = jab
            .p
            .get("VacuumInfo")
            .and_then(DataValue::as_obj)
            .and_then(|v| v.get("VacuumSocketOffset"))
            .and_then(DataValue::as_obj)
            .unwrap();
        assert!(voff.contains_key("X") && voff.contains_key("Y") && !voff.contains_key("Z"));

        // Multi-hit ground normal linker (e.g. Ground Down Hit 1) caps KB & flattens upward pop!
        let dtilt1_hb = Ue5HitboxNotify {
            t: 0.12,
            dur: 0.08,
            damage: 4.0,
            base_kb: 1200.0,
            kb_scaling: 12.0,
            kb_dir: (0.24, 0.97),
            has_base_kb: true,
            has_kb_scale: true,
            has_kb_dir: true,
            hitpause_frames: 6,
            hitstun_mult: 1.0,
            kbi_mult: 1.0,
            attack_decay_tag: None,
            vacuum: None,
            colliders: Vec::new(),
            raw_keys: Vec::new(),
        };
        let mut shapes = Vec::new();
        let dtilt1 = build_hitframe_notify(
            "C031_Attack_Down_Montage",
            0,
            &dtilt1_hb,
            true,
            HitSlotHint {
                is_air: false,
                is_special: false,
                combo_step: 1,
                direction: "Down",
                is_multi_hit_linker: true,
                on_hit_vfx_big: Some("PS_HitImpact_Big"),
                on_hit_vfx_normal: Some("PS_HitImpact_Directional"),
            },
            &mut shapes,
        );
        assert!(dtilt1.p.get("BaseKnockBack").and_then(DataValue::as_f64).unwrap() <= 280.0);
        assert_eq!(dtilt1.p.get("VacuumKnockback").and_then(DataValue::as_bool), Some(true));
        assert_eq!(dtilt1.p.get("OnHitEffectOverride").and_then(DataValue::as_str), Some("PS_HitImpact_Directional"));

        // Non-jab Ground Up normal MUST NOT be capped!
        let gnd_up = build_default_hitframe_notify(
            "C031_Attack_Up_Montage",
            0.2,
            0.08,
            true,
            HitSlotHint { is_air: false, is_special: false, combo_step: 1, direction: "Up", ..Default::default() },
        );
        assert!(gnd_up.p.get("BaseKnockBack").and_then(DataValue::as_f64).unwrap() >= 1000.0);

        let dair = build_default_hitframe_notify(
            "C031_Attack_Air_Down_Montage",
            0.15,
            0.08,
            true,
            HitSlotHint { is_air: true, is_special: false, combo_step: 1, direction: "Down", ..Default::default() },
        );
        let dir = dair.p.get("KnockBackDirection").and_then(DataValue::as_obj).unwrap();
        assert!(dir.get("Y").and_then(DataValue::as_f64).unwrap() < -0.9);
    }

    #[test]
    fn elongated_and_two_socket_ue5_colliders_decompose_into_hit_spheres() {
        let hb = Ue5HitboxNotify {
            t: 0.1,
            dur: 0.08,
            damage: 6.0,
            base_kb: 1400.0,
            kb_scaling: 14.0,
            kb_dir: (0.85, 0.52),
            has_base_kb: true,
            has_kb_scale: true,
            has_kb_dir: true,
            hitpause_frames: 6,
            hitstun_mult: 1.0,
            kbi_mult: 1.0,
            attack_decay_tag: None,
            vacuum: None,
            colliders: vec![
                Ue5Collider {
                    bone: Some("fml_un_R_hand_middle".into()),
                    bone_end: Some("bass3".into()),
                    offset: [0.0, 0.0, 0.0],
                    radius: 40.0,
                    half_x: 90.0,
                    half_height: 40.0,
                    rotation_deg: 0.0,
                    capsule: true,
                    raw_fields: None,
                },
                Ue5Collider {
                    bone: None,
                    bone_end: None,
                    offset: [55.0, 0.0, 20.0],
                    radius: 28.0,
                    half_x: 90.0,
                    half_height: 28.0,
                    rotation_deg: 90.0,
                    capsule: true,
                    raw_fields: None,
                },
            ],
            raw_keys: Vec::new(),
        };
        let mut shapes = Vec::new();
        let n = build_hitframe_notify(
            "C031_Attack_Air_ForwardV2_Montage1",
            0,
            &hb,
            true,
            HitSlotHint { is_air: true, is_special: false, combo_step: 1, direction: "Forward", ..Default::default() },
            &mut shapes,
        );
        // 3 interpolated spheres for SocketStart..SocketEnd + 3 rotated spheres for the second collider.
        assert_eq!(shapes.len(), 6);
        assert!(shapes.iter().all(|s| s.kind == BoxKind::Hit && !s.capsule));
        assert_eq!(shapes[0].bone2.as_deref(), Some("bass3"));
        assert!((shapes[1].lerp_t - 0.5).abs() < 1e-6);
        assert!((shapes[2].lerp_t - 1.0).abs() < 1e-6);
        // Second collider was horizontal rotated 90 deg -> offsets vary along Z instead of X!
        assert!((shapes[3].loc[0] - 55.0).abs() < 1e-3);
        assert!((shapes[3].loc[2] - (20.0 - 62.0)).abs() < 1e-3);
        // GuitarHitBox and FrontSweepHitBox are appended on guitar air forward!
        let tags = n.p.get("HitBoxTags").and_then(DataValue::as_arr).unwrap();
        assert!(tags.iter().any(|v| v.as_str() == Some("GuitarHitBox")));
        assert!(tags.iter().any(|v| v.as_str() == Some("FrontSweepHitBox")));
    }

    #[test]
    fn extracts_ue5_pfg_collider_2d_socket_start_end_rotation_and_circle_diameter() {
        let fp = |v: f64| -> UeValue {
            let mut m = IndexMap::new();
            m.insert("Data".into(), UeValue::Int((v * Q32_32) as i64));
            UeValue::Struct(m)
        };
        let vec2 = |x: f64, y: f64| -> UeValue {
            let mut m = IndexMap::new();
            m.insert("X".into(), fp(x));
            m.insert("Y".into(), fp(y));
            UeValue::Struct(m)
        };
        let mut cap = IndexMap::new();
        cap.insert("Type".into(), UeValue::Str("EPfgCollisionShapeType2D::Capsule".into()));
        cap.insert("RelativeOffset".into(), vec2(35.0, -15.0));
        cap.insert("Dimensions".into(), vec2(90.0, 50.0));
        cap.insert("RelativeScale".into(), vec2(1.0, 1.0));
        cap.insert("RelativeRotation".into(), fp(30.0));
        cap.insert("SocketStart".into(), UeValue::Str("fml_un_R_hand_middle".into()));
        cap.insert("SocketEnd".into(), UeValue::Str("bass3".into()));

        let mut circ = IndexMap::new();
        circ.insert("Type".into(), UeValue::Str("EPfgCollisionShapeType2D::Circle".into()));
        circ.insert("Dimensions".into(), vec2(124.0, 124.0));
        circ.insert("SocketStart".into(), UeValue::Str("fml_un_COM".into()));

        let mut set = IndexMap::new();
        set.insert("ColliderShapes".into(), UeValue::Array(vec![UeValue::Struct(cap), UeValue::Struct(circ)]));

        let mut out = Vec::new();
        extract_colliders_from_value(&UeValue::Struct(set), &IndexMap::new(), &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].bone.as_deref(), Some("fml_un_R_hand_middle"));
        assert_eq!(out[0].bone_end.as_deref(), Some("bass3"));
        assert!((out[0].rotation_deg - 30.0).abs() < 1e-3);
        // Circle diameter 124 -> radius 62!
        assert!((out[1].radius - 62.0).abs() < 1e-3);
    }

    #[test]
    fn builds_aimed_spawner_and_play_vfx_notifies() {
        let (sp, act) = build_aimed_spawner_notifies(
            "CustomProjectileA_C",
            0.0,
            0.30,
            0.40,
            (65.0, 90.0),
            1950.0,
            2150.0,
            -50.0,
            50.0,
            540.0,
        );
        assert_eq!(sp.cls, "AnimNotify_Spawner_C");
        assert_eq!(sp.p.get("AimOn").and_then(DataValue::as_bool), Some(true));
        let info = sp.p.get("AimInfo").and_then(DataValue::as_obj).unwrap();
        assert_eq!(info.get("AimAngleMax").and_then(DataValue::as_f64), Some(50.0));
        assert_eq!(act.cls, "AnimNotify_ActivateSpawned_C");
        assert_eq!(act.p.get("SpawnedActorClass").and_then(DataValue::as_str), Some("ProjectileAimer_C"));

        let vfx = build_play_vfx_notify("PS_JakeGroundImpact", "None", 0.5, 0.2, [0.0, 0.0, 15.0], 1.4, false);
        assert_eq!(vfx.cls, "AnimNotify_PlayVFX_C");
        assert_eq!(vfx.p.get("ParticleTeam0").and_then(DataValue::as_str), Some("PS_JakeGroundImpact"));
    }
}
