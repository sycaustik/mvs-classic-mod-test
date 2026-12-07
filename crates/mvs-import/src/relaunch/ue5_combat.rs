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
        UeValue::Float(f) if f.is_finite() => Some(f64::from(*f)),
        UeValue::Double(d) if d.is_finite() => Some(*d),
        _ => None,
    }
}

/// Decodes a UE5 `FPfgFixedVector2D` (`Struct { X, Y }`) or `FVector` into `(x, y)` floats.
pub fn fixed_vec2(v: Option<&UeValue>) -> Option<(f64, f64)> {
    let s = v?.as_struct()?;
    let x = fixed_point(s.get("X")).unwrap_or(0.0);
    let y = fixed_point(s.get("Y")).unwrap_or(0.0);
    Some((x, y))
}

#[derive(Clone, Debug)]
pub struct Ue5Collider {
    pub bone: Option<String>,
    pub offset: [f64; 3],
    pub radius: f64,
    pub half_height: f64,
    pub capsule: bool,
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
    pub hitpause_frames: i32,
    pub hitstun_mult: f64,
    pub kbi_mult: f64,
    pub attack_decay_tag: Option<String>,
    pub vacuum: Option<Ue5Vacuum>,
    pub colliders: Vec<Ue5Collider>,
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

/// Recursively extracts UE5 `FPfgCollider2D` / `PfgColliderSet` shapes from an inline property or external asset props.
pub fn extract_colliders_from_value(
    v: &UeValue,
    external_sets: &IndexMap<String, Vec<Ue5Collider>>,
    out: &mut Vec<Ue5Collider>,
) {
    if let Some(path) = v.as_object_path() {
        let short = path.rsplit(['.', '/']).next().unwrap_or(&path).to_ascii_lowercase();
        if let Some(list) = external_sets.get(&path.to_ascii_lowercase()).or_else(|| external_sets.get(&short)) {
            out.extend(list.iter().cloned());
        }
        return;
    }
    match v {
        UeValue::Array(arr) => {
            for item in arr {
                extract_colliders_from_value(item, external_sets, out);
            }
        }
        UeValue::Struct(st) => {
            let radius = fixed_point(st.get("Radius"))
                .or_else(|| fixed_point(st.get("SphereRadius")))
                .or_else(|| fixed_point(st.get("CapsuleRadius")));
            let width = fixed_point(st.get("Width")).or_else(|| fixed_point(st.get("ExtentX")));
            let height = fixed_point(st.get("Height"))
                .or_else(|| fixed_point(st.get("HalfHeight")))
                .or_else(|| fixed_point(st.get("CapsuleHalfHeight")))
                .or_else(|| fixed_point(st.get("ExtentY")));

            if radius.is_some() || (width.is_some() && height.is_some()) {
                let r = radius
                    .unwrap_or_else(|| width.unwrap_or(50.0).max(height.unwrap_or(50.0)) * 0.5)
                    .clamp(18.0, 160.0);
                let hh = height.unwrap_or(r).clamp(r, 220.0);
                let capsule = hh > r + 4.0;
                let bone = st
                    .get("BoneName")
                    .or_else(|| st.get("SocketName"))
                    .or_else(|| st.get("AttachBone"))
                    .or_else(|| st.get("AttachSocket"))
                    .and_then(UeValue::as_str)
                    .filter(|s| !s.is_empty() && *s != "None")
                    .map(str::to_owned);
                let off_xy =
                    fixed_vec2(st.get("Offset").or_else(|| st.get("RelativeLocation")).or_else(|| st.get("Center")))
                        .unwrap_or((0.0, 0.0));
                out.push(Ue5Collider {
                    bone,
                    offset: [off_xy.0.clamp(-250.0, 250.0), 0.0, off_xy.1.clamp(-250.0, 250.0)],
                    radius: r,
                    half_height: hh,
                    capsule,
                });
                return;
            }
            for child in st.values() {
                extract_colliders_from_value(child, external_sets, out);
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
            let mut base_kb = 1350.0;
            let mut kb_scale = 14.0;
            let mut kb_dir = (0.85, 0.55);
            let mut hp_frames = 8i32;
            let mut hitstun_mult = 1.0;
            let mut kbi_mult = 1.0;
            let mut decay_tag = None;
            let mut vacuum = None;
            let mut colliders = Vec::new();

            if let Some(ip) = ip {
                if let Some(hd) = ip.get("HitboxData").and_then(UeValue::as_struct) {
                    if let Some(d) = fixed_point(hd.get("Damage"))
                        && (0.5..=60.0).contains(&d)
                    {
                        dmg = d;
                    }
                    if let Some(kb) = fixed_point(hd.get("BaseKnockback"))
                        && (0.0..=10_000.0).contains(&kb)
                    {
                        base_kb = kb;
                    }
                    if let Some(ks) = fixed_point(hd.get("KnockbackScaling"))
                        && (0.0..=120.0).contains(&ks)
                    {
                        kb_scale = ks;
                    }
                    if let Some((kx, ky)) = fixed_vec2(hd.get("KnockbackDirection"))
                        && (kx.abs() + ky.abs() > 0.001)
                    {
                        kb_dir = (kx.clamp(-2.0, 2.0), ky.clamp(-2.0, 2.0));
                    }
                    if let Some(UeValue::Int(f)) =
                        hd.get("DefenderHitpauseFrames").or_else(|| hd.get("AttackerHitpauseFrames"))
                    {
                        hp_frames = (*f as i32).clamp(0, 30);
                    }
                    if let Some(hs) = fixed_point(hd.get("HitstunMultiplier"))
                        && (0.1..=4.0).contains(&hs)
                    {
                        hitstun_mult = hs;
                    }
                    if let Some(kbi) = fixed_point(hd.get("KnockbackDirectionalInfluenceMultiplier"))
                        && (0.0..=3.0).contains(&kbi)
                    {
                        kbi_mult = kbi;
                    }
                    decay_tag = hd
                        .get("AttackDecayTag")
                        .and_then(UeValue::as_str)
                        .filter(|s| !s.is_empty() && *s != "None")
                        .map(str::to_owned);
                    if let Some(vd) = hd.get("VacuumData").and_then(UeValue::as_struct)
                        && vd
                            .get("bUseVauumKnockback")
                            .or_else(|| vd.get("bUseVacuumKnockback"))
                            .and_then(UeValue::as_bool)
                            == Some(true)
                    {
                        let socket =
                            vd.get("VacuumSocket").and_then(UeValue::as_str).unwrap_or("fml_un_R_wrist").to_owned();
                        let offset = fixed_vec2(vd.get("VacuumSocketOffset")).unwrap_or((80.0, 40.0));
                        let vdur = fixed_point(vd.get("VacuumDuration")).unwrap_or(0.18).clamp(0.05, 0.5);
                        let vstr = fixed_point(vd.get("VacuumStrengthAlpha")).unwrap_or(0.85).clamp(0.1, 1.0);
                        vacuum = Some(Ue5Vacuum { socket, offset, duration: vdur, strength: vstr });
                    }
                }
                if let Some(cs) = ip.get("ColliderSet") {
                    extract_colliders_from_value(cs, external_collider_sets, &mut colliders);
                }
            }

            out.hitboxes.push(Ue5HitboxNotify {
                t: t0,
                dur,
                damage: dmg,
                base_kb,
                kb_scaling: kb_scale,
                kb_dir,
                hitpause_frames: hp_frames,
                hitstun_mult,
                kbi_mult,
                attack_decay_tag: decay_tag,
                vacuum,
                colliders,
            });
        } else if cls_low.contains("distanceovertimemovecommand") || cls_low.contains("launchmovecommand") {
            let is_dot = cls_low.contains("distanceovertimemovecommand");
            let mut vec_xy = (0.0, 0.0);
            let mut stop_on_end = is_dot;
            if let Some(ip) = ip {
                if let Some(lp) = ip.get("LaunchParameters").and_then(UeValue::as_struct) {
                    if let Some(v) = fixed_vec2(
                        lp.get("Distance")
                            .or_else(|| lp.get("Velocity"))
                            .or_else(|| lp.get("LaunchVelocity"))
                            .or_else(|| lp.get("MoveVector"))
                            .or_else(|| lp.get("Direction")),
                    ) {
                        vec_xy = v;
                    } else {
                        let speed = fixed_point(lp.get("Speed").or_else(|| lp.get("LaunchSpeed"))).unwrap_or(0.0);
                        if speed.abs() > 1.0 {
                            vec_xy = (speed, 0.0);
                        }
                    }
                }
                if let Some(stop) = ip.get("EndMoveCommandOnNotifyEnd").and_then(UeValue::as_bool) {
                    stop_on_end = stop;
                }
            }
            if vec_xy.0.abs() > 1.0 || vec_xy.1.abs() > 1.0 {
                // Convert DistanceOverTime displacement (cm over `dur`) into cm/s velocity if small, clamp safely.
                let (vx, vy) = if is_dot && vec_xy.0.abs() < 600.0 && vec_xy.1.abs() < 600.0 && dur > 0.03 {
                    ((vec_xy.0 / dur).clamp(-2200.0, 2200.0), (vec_xy.1 / dur).clamp(-2200.0, 2200.0))
                } else {
                    (vec_xy.0.clamp(-2200.0, 2200.0), vec_xy.1.clamp(-2200.0, 2200.0))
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
            let grav = ip.and_then(|p| fixed_point(p.get("GravityOverride"))).unwrap_or(0.15).clamp(0.0, 3.0);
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
            let dmg_m = ip.and_then(|p| fixed_point(p.get("DamageMultiplier"))).unwrap_or(1.4).clamp(1.0, 2.5);
            let kb_m = ip.and_then(|p| fixed_point(p.get("KnockbackMultiplier"))).unwrap_or(1.35).clamp(1.0, 2.5);
            let btn = ip.and_then(|p| p.get("HoldingButton")).and_then(UeValue::as_str).unwrap_or("");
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
                && let Some(sd) = ip.get("SpawnerData").and_then(UeValue::as_struct)
            {
                hint = format!("{sd:?}").chars().take(160).collect();
                if let Some(off) = fixed_vec2(sd.get("Offset").or_else(|| sd.get("SpawnOffset"))) {
                    offset_xy = (off.0.clamp(-200.0, 200.0), off.1.clamp(-100.0, 220.0));
                }
                if let Some(vel) = fixed_vec2(sd.get("Velocity").or_else(|| sd.get("InitialVelocity")))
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

/// Chooses the best bone-tracked hitbox tags for a Marceline move when its `ColliderSet` didn't inline concrete bones.
pub fn choose_fallback_hitbox_tags(montage_name: &str, uses_guitar: bool) -> Vec<String> {
    let l = montage_name.to_ascii_lowercase();
    if uses_guitar {
        if l.contains("_up") || l.contains("air_up") {
            return vec!["GuitarHitBox".into(), "UpSweepHitBox".into()];
        }
        if l.contains("_down") || l.contains("air_down") {
            return vec!["GuitarHitBox".into(), "DownSweepHitBox".into()];
        }
        if l.contains("neutral") || l.contains("spin") {
            return vec!["GuitarHitBox".into(), "WideSpinHitBox".into()];
        }
        return vec!["GuitarHitBox".into(), "FrontSweepHitBox".into()];
    }
    if l.contains("air_neutral") || l.contains("special_up") {
        vec!["WideSpinHitBox".into(), "BodyHitBox".into()]
    } else if l.contains("air_down") || l.contains("special_down") {
        vec!["DownSweepHitBox".into(), "RightFootHitBox".into(), "LeftFootHitBox".into()]
    } else if l.contains("air_up") || l.contains("attack_up") {
        vec!["UpSweepHitBox".into(), "RightHandHitBox".into(), "LeftHandHitBox".into()]
    } else if l.contains("combo") || l.contains("attack_neutral") || l.contains("air_forward") {
        vec!["FrontSweepHitBox".into(), "RightHandHitBox".into(), "LeftHandHitBox".into()]
    } else {
        vec!["FrontSweepHitBox".into(), "BodyHitBox".into()]
    }
}

/// Converts a decoded [`Ue5HitboxNotify`] into a native MVS Classic `AnimNotify_Hitframe_C` notify (and emits any
/// concrete collider shapes into `extra_shapes` so they are baked into Marceline's `BoxIndex`).
pub fn build_hitframe_notify(
    montage_key: &str,
    hit_idx: usize,
    hb: &Ue5HitboxNotify,
    uses_guitar: bool,
    extra_shapes: &mut Vec<BakeShapeDef>,
) -> Notify {
    let mut tags = Vec::new();
    for (ci, c) in hb.colliders.iter().enumerate() {
        let tag = format!("UE5Hit_{montage_key}_{hit_idx}_{ci}");
        let bone_space = c.bone.is_some();
        let bone = c.bone.clone().unwrap_or_else(|| "Root".into());
        extra_shapes.push(BakeShapeDef {
            name: format!("Shape_{tag}"),
            kind: BoxKind::Hit,
            bone,
            tags: vec![tag.clone()],
            loc: c.offset,
            bone_space,
            radius: c.radius,
            half_height: c.half_height,
            capsule: c.capsule,
            abs_scale: true,
        });
        tags.push(tag);
    }
    if tags.is_empty() {
        tags = choose_fallback_hitbox_tags(montage_key, uses_guitar);
    }

    let mut p = DataProps::new();
    p.insert("Damage".into(), DataValue::Num(hb.damage));
    p.insert("BaseKnockBack".into(), DataValue::Num(hb.base_kb));
    p.insert("KnockBackScaling".into(), DataValue::Num(hb.kb_scaling));
    let mut dir_p = DataProps::new();
    dir_p.insert("X".into(), DataValue::Num(hb.kb_dir.0));
    dir_p.insert("Y".into(), DataValue::Num(hb.kb_dir.1));
    p.insert("KnockBackDirection".into(), DataValue::Obj(dir_p));
    p.insert("HitReaction".into(), DataValue::Num(if hb.base_kb >= 1500.0 { 2.0 } else { 1.0 }));
    p.insert("HitPauseTime".into(), DataValue::Num(f64::from(hb.hitpause_frames) / 60.0));
    p.insert("HitStunMult".into(), DataValue::Num(hb.hitstun_mult));
    p.insert("KBI_Multiplier".into(), DataValue::Num(hb.kbi_mult));
    p.insert("HitEachActorOnlyOnce".into(), DataValue::Bool(true));
    p.insert("ApplyHitPauseToDamageDealer".into(), DataValue::Bool(true));
    p.insert("PlayOnHitEffects".into(), DataValue::Bool(true));
    p.insert("HitBoxTags".into(), DataValue::Arr(tags.into_iter().map(DataValue::Str).collect()));
    if let Some(ref decay) = hb.attack_decay_tag {
        p.insert("AttackDecayName".into(), DataValue::Str(decay.clone()));
    }
    if let Some(ref vac) = hb.vacuum {
        p.insert("VacuumKnockback".into(), DataValue::Bool(true));
        let mut vp = DataProps::new();
        vp.insert("UseVacuumKnockBack".into(), DataValue::Bool(true));
        vp.insert("VacuumStrengthAlpha".into(), DataValue::Num(vac.strength));
        vp.insert("VacuumTowardsInstigatingFighter".into(), DataValue::Bool(true));
        vp.insert("VacuumTargetSocket".into(), DataValue::Str(vac.socket.clone()));
        let mut voff = DataProps::new();
        voff.insert("X".into(), DataValue::Num(0.0));
        voff.insert("Y".into(), DataValue::Num(vac.offset.0));
        voff.insert("Z".into(), DataValue::Num(vac.offset.1));
        vp.insert("VacuumSocketOffset".into(), DataValue::Obj(voff));
        vp.insert("VacuumDuration".into(), DataValue::Num(vac.duration));
        p.insert("VacuumInfo".into(), DataValue::Obj(vp));
    }

    Notify {
        cls: "AnimNotify_Hitframe_C".into(),
        inst: None,
        t: hb.t,
        dur: hb.dur,
        state: true,
        tick: NotifyTick::Queued,
        track: 1,
        p,
        seq: None,
        slot: None,
    }
}

/// Builds a fallback Marceline-tagged `AnimNotify_Hitframe_C` when an attack/special montage had no decoded UE5
/// `MvsHitboxSetAnimNotifyState`.
pub fn build_default_hitframe_notify(montage_key: &str, t: f64, dur: f64, uses_guitar: bool) -> Notify {
    let l = montage_key.to_ascii_lowercase();
    let (damage, base_kb, kb_scaling, kb_dir) = if l.contains("air_down") || l.contains("special_down") {
        (7.0, 1550.0, 18.0, (0.25, -0.95))
    } else if l.contains("_up") || l.contains("air_up") {
        (7.0, 1600.0, 18.0, (0.2, 0.95))
    } else if l.contains("special") {
        (8.0, 1650.0, 16.0, (0.95, 0.45))
    } else {
        (6.0, 1350.0, 14.0, (0.9, 0.45))
    };
    let hb = Ue5HitboxNotify {
        t,
        dur,
        damage,
        base_kb,
        kb_scaling,
        kb_dir,
        hitpause_frames: 8,
        hitstun_mult: 1.0,
        kbi_mult: 1.0,
        attack_decay_tag: None,
        vacuum: None,
        colliders: Vec::new(),
    };
    let mut unused = Vec::new();
    build_hitframe_notify(montage_key, 0, &hb, uses_guitar, &mut unused)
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
}
