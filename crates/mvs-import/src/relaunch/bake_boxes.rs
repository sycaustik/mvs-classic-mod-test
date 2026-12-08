//! Bakes a Relaunch character's own `BoxIndex` + float32 frame table (`F32s`) directly from their converted UE5
//! `MVA3` animations and `UeReferenceSkeleton`, and detects per-clip held-weapon (e.g. Axe Bass) active windows by
//! sampling the weapon bone's component-space transform and curves across every frame.

use indexmap::IndexMap;
use mvs_anim::clip::AnimClip;
use mvs_anim::pose::BonePose;
use mvs_data::boxes::{BoxAnim, BoxCom, BoxIndex, BoxKind, BoxShape};
use mvs_iostore::assets::{UeReferenceSkeleton, UeSkeletalMesh};

/// One shape to bake into a Relaunch fighter's `BoxIndex`.
#[derive(Clone, Debug)]
pub struct BakeShapeDef {
    pub name: String,
    pub kind: BoxKind,
    pub bone: String,
    /// Optional second bone/socket (`FPfgCollider2D::SocketEnd`); when `Some`, the shape anchor interpolates linearly
    /// from `bone` (`lerp_t = 0.0`) to `bone2` (`lerp_t = 1.0`) every frame.
    pub bone2: Option<String>,
    pub lerp_t: f64,
    pub tags: Vec<String>,
    /// Offset in UE cm `(X=fwd, Y=depth, Z=up)`. When `bone_space` is `true`, rotated by the bone's world quaternion;
    /// when `false`, added directly in character component space (so `+X` is always forward and `+Z` is always up).
    pub loc: [f64; 3],
    pub bone_space: bool,
    pub radius: f64,
    pub half_height: f64,
    pub capsule: bool,
    pub abs_scale: bool,
}

/// Output of [`bake_relaunch_boxes`].
pub struct BakedBoxes {
    pub index: BoxIndex,
    pub data: Vec<f32>,
    /// Per clip asset name: time intervals `(t_start, t_end)` where the weapon/guitar bone is actively held (driven by
    /// `show_Bass` / `show_Marceline_Bass` curves when present, else bone position).
    pub guitar_windows: IndexMap<String, Vec<(f64, f64)>>,
    /// Per clip asset name: time intervals `(t_start, t_end)` where Demon/Bat Form is active (driven by `showBat` /
    /// `showMarceline` curves when present, else rig stretch).
    pub demon_windows: IndexMap<String, Vec<(f64, f64)>>,
    /// Per clip asset name: time intervals `(t_start, t_end)` where `showWings` is active.
    pub wings_windows: IndexMap<String, Vec<(f64, f64)>>,
    /// Per clip asset name: time intervals `(t_start, t_end)` where held Stake 1 (`show_Marceline_Stake1`) is visible.
    pub stake1_windows: IndexMap<String, Vec<(f64, f64)>>,
    /// Per clip asset name: time intervals `(t_start, t_end)` where held Stake 2 (`show_Marceline_Stake2`) is visible.
    pub stake2_windows: IndexMap<String, Vec<(f64, f64)>>,
    /// Per clip asset name: time intervals `(t_start, t_end)` where Amp Speakers (`show_Marceline_Speakers`) are visible.
    pub speaker_windows: IndexMap<String, Vec<(f64, f64)>>,
    pub guitar_bone: Option<String>,
    pub idle_guitar_pos: [f64; 3],
    pub idle_guitar_scale: f64,
    pub idle_hand_dist: f64,
    pub idle_body_height: f64,
    pub idle_arm_span: f64,
    pub sample_curves: Vec<String>,
}

type Quat = [f64; 4];
type Vec3 = [f64; 3];

const IDENTITY_Q: Quat = [0.0, 0.0, 0.0, 1.0];

fn qmul(a: Quat, b: Quat) -> Quat {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

fn qrot(q: Quat, vx: f64, vy: f64, vz: f64) -> Vec3 {
    let [x, y, z, w] = q;
    let tx = 2.0 * (y * vz - z * vy);
    let ty = 2.0 * (z * vx - x * vz);
    let tz = 2.0 * (x * vy - y * vx);
    [vx + w * tx + y * tz - z * ty, vy + w * ty + z * tx - x * tz, vz + w * tz + x * ty - y * tx]
}

fn qconj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

fn qnorm(q: Quat) -> Quat {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n == 0.0 || !n.is_finite() { IDENTITY_Q } else { [q[0] / n, q[1] / n, q[2] / n, q[3] / n] }
}

/// Finds the non-root bone with the highest total vertex weight on `mesh` (used to locate the exact bone driving a
/// weapon submesh like Marceline's Axe Bass `C031_Bass_SkelMesh`).
pub fn most_weighted_bone(mesh: &UeSkeletalMesh) -> Option<String> {
    let lod = mesh.lods.first()?;
    let nb = mesh.ref_skeleton.bones.len();
    if nb == 0 || lod.position.vertices == 0 {
        return None;
    }
    let mut totals = vec![0u64; nb];
    let w = &lod.weights;
    let isz = if w.use_16bit_bone_index { 2usize } else { 1 };
    let wsz = if w.use_16bit_bone_weight { 2usize } else { 1 };
    let per_fixed = w.max_bone_influences * (isz + wsz);

    for sec in &lod.sections {
        let Ok(base_v) = usize::try_from(sec.base_vertex_index) else { continue };
        let Ok(count_v) = usize::try_from(sec.num_vertices) else { continue };
        for v in base_v..base_v.saturating_add(count_v).min(lod.position.vertices) {
            let (off, cnt) = if let Some(lookup) = &w.lookup {
                let Some(&e) = lookup.get(v) else { continue };
                ((e >> 8) as usize, (e & 0xFF) as usize)
            } else {
                (v * per_fixed, w.max_bone_influences)
            };
            for k in 0..cnt.min(16) {
                let raw_idx = if isz == 2 {
                    let Some(b) = w.data.get(off + 2 * k..off + 2 * k + 2) else { continue };
                    usize::from(u16::from_le_bytes([b[0], b[1]]))
                } else {
                    usize::from(w.data.get(off + k).copied().unwrap_or(0))
                };
                let raw_wt = if wsz == 2 {
                    let Some(wb) = w.data.get(off + cnt * isz + 2 * k..off + cnt * isz + 2 * k + 2) else { continue };
                    u64::from(u16::from_le_bytes([wb[0], wb[1]]))
                } else {
                    u64::from(w.data.get(off + cnt * isz + k).copied().unwrap_or(0)) * 257
                };
                if raw_wt == 0 {
                    continue;
                }
                if let Some(&bone_i) = sec.bone_map.get(raw_idx)
                    && let Ok(bi) = usize::try_from(bone_i)
                    && bi < nb
                {
                    totals[bi] = totals[bi].saturating_add(raw_wt);
                }
            }
        }
    }

    // Prefer a non-root bone (index > 0) when weighted; fall back to bone 0 only if nothing else has weights.
    let best_non_root =
        totals.iter().enumerate().skip(1).filter(|&(_, &wt)| wt > 0).max_by_key(|&(_, &wt)| wt).map(|(i, _)| i);
    let best = best_non_root.or_else(|| (totals[0] > 0).then_some(0))?;
    mesh.ref_skeleton.bones.get(best).cloned()
}

/// Computes two local bone-space offsets `(mid, tip)` along a weapon mesh (such as Marceline's Axe Bass) directly
/// from its LOD0 vertices and its `ref_skeleton` bind pose, so weapon hitboxes sit on the actual blade regardless of
/// bone-axis conventions.
pub fn weapon_bone_local_offsets(mesh: &UeSkeletalMesh, bone_name: &str) -> ([f64; 3], [f64; 3]) {
    let Some(lod) = mesh.lods.first() else { return ([0.0, 0.0, 0.0], [0.0, 0.0, 50.0]) };
    let Some(bi) = find_bone_ci(&mesh.ref_skeleton.bones, bone_name) else {
        return ([0.0, 0.0, 0.0], [0.0, 0.0, 50.0]);
    };
    let n = mesh.ref_skeleton.bones.len();
    let order = ancestor_chain(&mesh.ref_skeleton.parents, [bi]);
    let mut wt = vec![0.0f64; n * 3];
    let mut wr = vec![0.0f64; n * 4];
    let mut ws = vec![1.0f64; n * 3];
    for &b in &order {
        let o = b * 10;
        let (lt, lr, ls) = if o + 10 <= mesh.ref_skeleton.pose.len() {
            let p = &mesh.ref_skeleton.pose[o..o + 10];
            (
                [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])],
                qnorm([f64::from(p[3]), f64::from(p[4]), f64::from(p[5]), f64::from(p[6])]),
                [f64::from(p[7]), f64::from(p[8]), f64::from(p[9])],
            )
        } else {
            ([0.0; 3], IDENTITY_Q, [1.0; 3])
        };
        let par = mesh.ref_skeleton.parents[b];
        if par < 0 {
            wt[b * 3..b * 3 + 3].copy_from_slice(&lt);
            wr[b * 4..b * 4 + 4].copy_from_slice(&lr);
            ws[b * 3..b * 3 + 3].copy_from_slice(&ls);
        } else {
            let p = par as usize;
            let pq = [wr[p * 4], wr[p * 4 + 1], wr[p * 4 + 2], wr[p * 4 + 3]];
            let v = qrot(pq, lt[0] * ws[p * 3], lt[1] * ws[p * 3 + 1], lt[2] * ws[p * 3 + 2]);
            wt[b * 3] = wt[p * 3] + v[0];
            wt[b * 3 + 1] = wt[p * 3 + 1] + v[1];
            wt[b * 3 + 2] = wt[p * 3 + 2] + v[2];
            wr[b * 4..b * 4 + 4].copy_from_slice(&qnorm(qmul(pq, lr)));
            ws[b * 3] = ws[p * 3] * ls[0];
            ws[b * 3 + 1] = ws[p * 3 + 1] * ls[1];
            ws[b * 3 + 2] = ws[p * 3 + 2] * ls[2];
        }
    }
    let bt = [wt[bi * 3], wt[bi * 3 + 1], wt[bi * 3 + 2]];
    let inv_q = qconj([wr[bi * 4], wr[bi * 4 + 1], wr[bi * 4 + 2], wr[bi * 4 + 3]]);

    let mut sum = [0.0f64; 3];
    let mut cnt = 0usize;
    let mut far_pt = [0.0f64; 3];
    let mut far_d2 = -1.0f64;
    let nv = lod.position.vertices.min(lod.position.data.len() / 12);
    for v in 0..nv {
        let base = v * 12;
        let px = f64::from(f32::from_le_bytes(lod.position.data[base..base + 4].try_into().unwrap()));
        let py = f64::from(f32::from_le_bytes(lod.position.data[base + 4..base + 8].try_into().unwrap()));
        let pz = f64::from(f32::from_le_bytes(lod.position.data[base + 8..base + 12].try_into().unwrap()));
        if !(px.is_finite() && py.is_finite() && pz.is_finite()) {
            continue;
        }
        let loc = qrot(inv_q, px - bt[0], py - bt[1], pz - bt[2]);
        sum[0] += loc[0];
        sum[1] += loc[1];
        sum[2] += loc[2];
        cnt += 1;
        let d2 = loc[0] * loc[0] + loc[1] * loc[1] + loc[2] * loc[2];
        if d2 > far_d2 && d2 < 260.0 * 260.0 {
            far_d2 = d2;
            far_pt = loc;
        }
    }
    if cnt == 0 {
        return ([0.0, 0.0, 0.0], [0.0, 0.0, 50.0]);
    }
    let mid = [sum[0] / cnt as f64, sum[1] / cnt as f64, sum[2] / cnt as f64];
    let tip = [mid[0] * 0.35 + far_pt[0] * 0.65, mid[1] * 0.35 + far_pt[1] * 0.65, mid[2] * 0.35 + far_pt[2] * 0.65];
    (mid, tip)
}

fn find_bone_ci(bones: &[String], query: &str) -> Option<usize> {
    bones.iter().position(|b| b == query).or_else(|| bones.iter().position(|b| b.eq_ignore_ascii_case(query)))
}

pub(crate) fn find_bone_fuzzy(bones: &[String], exact: &[&str], contains: &[&str]) -> Option<usize> {
    for e in exact {
        if let Some(i) = find_bone_ci(bones, e) {
            return Some(i);
        }
    }
    for c in contains {
        if let Some(i) = bones.iter().position(|b| b.to_ascii_lowercase().contains(c)) {
            return Some(i);
        }
    }
    None
}

/// Resolves a UE5 collider bone or socket name (such as `"__COM__"`, `"fml_un_R_wristSocket"`, `"L_Hand"`,
/// `"R_Foot"`, `"Guitar"`, or `"Head"`) onto the body skeleton. Never silently drops an unrecognized socket to
/// floor-level `Root` — falls back to `COM` when present.
pub(crate) fn resolve_ue5_bone_or_socket(
    bones: &[String],
    query: &str,
    com_idx: Option<usize>,
    guitar_idx: Option<usize>,
    root_idx: usize,
) -> usize {
    let q = query.trim();
    if q.eq_ignore_ascii_case("root") {
        return root_idx;
    }
    if q == "__COM__" {
        return com_idx.unwrap_or(root_idx);
    }
    if let Some(i) = find_bone_ci(bones, q) {
        return i;
    }
    // Strip common UE5 socket suffixes (`fml_un_R_wristSocket` -> `fml_un_R_wrist`).
    let ql = q.to_ascii_lowercase();
    for suffix in ["_socket", "socket", "_att", "att", "_sock", "sock"] {
        if let Some(stem) = ql.strip_suffix(suffix) {
            let trimmed = stem.trim_end_matches('_');
            if !trimmed.is_empty()
                && let Some(i) = find_bone_ci(bones, trimmed)
            {
                return i;
            }
        }
    }
    if ql.contains("guitar")
        || ql.contains("bass")
        || ql.contains("axe")
        || ql.contains("axhead")
        || ql.contains("ax_head")
        || ql.contains("axprop")
        || ql.contains("weapon")
    {
        if let Some(gi) = guitar_idx {
            return gi;
        }
        if let Some(i) = find_bone_fuzzy(bones, &["fml_un_R_wrist", "hand_r"], &["r_wrist", "r_hand"]) {
            return i;
        }
    }
    if (ql.contains("prop1") || ql.contains("stake1"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_R_wrist", "hand_r"], &["r_wrist", "r_hand"])
    {
        return i;
    }
    if (ql.contains("prop2") || ql.contains("stake2"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_L_wrist", "hand_l"], &["l_wrist", "l_hand"])
    {
        return i;
    }
    if (ql.contains("l_hand") || ql.contains("hand_l") || ql.contains("left_hand") || ql.contains("l_wrist"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_L_wrist", "hand_l"], &["l_wrist", "l_hand"])
    {
        return i;
    }
    if (ql.contains("r_hand") || ql.contains("hand_r") || ql.contains("right_hand") || ql.contains("r_wrist"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_R_wrist", "hand_r"], &["r_wrist", "r_hand"])
    {
        return i;
    }
    if (ql.contains("l_foot") || ql.contains("foot_l") || ql.contains("left_foot") || ql.contains("l_ankle"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_L_ankle", "foot_l"], &["l_ankle", "l_foot"])
    {
        return i;
    }
    if (ql.contains("r_foot") || ql.contains("foot_r") || ql.contains("right_foot") || ql.contains("r_ankle"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_R_ankle", "foot_r"], &["r_ankle", "r_foot"])
    {
        return i;
    }
    if (ql.contains("head") || ql.contains("mouth") || ql.contains("fang") || ql.contains("bite"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_C_head", "head"], &["c_head", "head"])
    {
        return i;
    }
    if (ql.contains("chest") || ql.contains("spine"))
        && let Some(i) = find_bone_fuzzy(bones, &["fml_un_C_spine_c", "fml_un_C_spine_b"], &["spine_c", "spine"])
    {
        return i;
    }
    if ql.contains("pelvis") || ql.contains("hip") || ql.contains("com") || ql.contains("body") || ql.contains("torso")
    {
        if let Some(c) = com_idx {
            return c;
        }
        if let Some(i) = find_bone_fuzzy(bones, &["fml_un_C_pelvis", "pelvis"], &["pelvis", "hips"]) {
            return i;
        }
    }
    com_idx.unwrap_or(root_idx)
}

fn shape_floats(sh: &BoxShape) -> usize {
    if sh.kind == BoxKind::Socket {
        2
    } else if sh.is_box == Some(true) {
        12
    } else if sh.capsule {
        7
    } else {
        4
    }
}

fn ancestor_chain(parents: &[i32], roots: impl IntoIterator<Item = usize>) -> Vec<usize> {
    let mut need = vec![false; parents.len()];
    for mut b in roots {
        while b < parents.len() && !need[b] {
            need[b] = true;
            let p = parents[b];
            if p < 0 {
                break;
            }
            b = p as usize;
        }
    }
    (0..parents.len()).filter(|&b| need[b]).collect()
}

fn build_ref_pose(sk: &UeReferenceSkeleton) -> BonePose {
    let n = sk.bones.len();
    let mut p = BonePose::new(n);
    for b in 0..n {
        let o = b * 10;
        if o + 10 <= sk.pose.len() {
            p.t[b * 3..b * 3 + 3].copy_from_slice(&sk.pose[o..o + 3]);
            p.r[b * 4..b * 4 + 4].copy_from_slice(&sk.pose[o + 3..o + 7]);
            p.s[b * 3..b * 3 + 3].copy_from_slice(&sk.pose[o + 7..o + 10]);
        } else {
            p.r[b * 4 + 3] = 1.0;
            p.s[b * 3..b * 3 + 3].fill(1.0);
        }
    }
    p
}

/// Builds default Marceline/humanoid hurtboxes, limb/axe/sweep hitboxes, and sockets on `body_skel`, merged with any
/// custom UE5 hitbox shapes decoded from `MvsHitboxSetAnimNotifyState`.
pub fn build_default_shapes(
    body_skel: &UeReferenceSkeleton,
    guitar_bone: Option<&str>,
    guitar_offsets: ([f64; 3], [f64; 3]),
    extra_hit_shapes: Vec<BakeShapeDef>,
    extra_sockets: &[String],
) -> Vec<BakeShapeDef> {
    let bones = &body_skel.bones;
    let pick = |exact: &[&str], contains: &[&str]| -> String {
        find_bone_fuzzy(bones, exact, contains)
            .and_then(|i| bones.get(i))
            .cloned()
            .unwrap_or_else(|| bones.first().cloned().unwrap_or_else(|| "Root".into()))
    };

    let pelvis = pick(&["fml_un_C_pelvis", "pelvis"], &["pelvis", "hips"]);
    let spine = pick(&["fml_un_C_spine_c", "fml_un_C_spine_b", "spine_02"], &["spine_c", "spine_b", "spine"]);
    let head = pick(&["fml_un_C_head", "head"], &["c_head", "head"]);
    let r_wrist = pick(&["fml_un_R_wrist", "hand_r"], &["r_wrist", "r_hand"]);
    let l_wrist = pick(&["fml_un_L_wrist", "hand_l"], &["l_wrist", "l_hand"]);
    let r_ankle = pick(&["fml_un_R_ankle", "foot_r"], &["r_ankle", "r_foot"]);
    let l_ankle = pick(&["fml_un_L_ankle", "foot_l"], &["l_ankle", "l_foot"]);
    let com = pick(&["fml_un_COM", "fml_un_C_pelvis"], &["com", "pelvis"]);
    let g_bone =
        guitar_bone.and_then(|g| find_bone_ci(bones, g).map(|i| bones[i].clone())).unwrap_or_else(|| r_wrist.clone());

    let mut out = Vec::new();

    // 1. Real body-tracked Hurtboxes centered cleanly on Marceline's bones (component-space offsets where needed so
    //    spine/limb bone roll never skews hurtboxes off her body).
    let hurt_defs: &[(&str, &str, [f64; 3], f64)] = &[
        ("HurtBox_Pelvis", &pelvis, [0.0, 0.0, 0.0], 34.0),
        ("HurtBox_Chest", &spine, [0.0, 0.0, 8.0], 36.0),
        ("HurtBox_Head", &head, [0.0, 0.0, 12.0], 28.0),
        ("HurtBox_R_Arm", &r_wrist, [0.0, 0.0, 0.0], 20.0),
        ("HurtBox_L_Arm", &l_wrist, [0.0, 0.0, 0.0], 20.0),
        ("HurtBox_R_Leg", &r_ankle, [0.0, 0.0, 14.0], 22.0),
        ("HurtBox_L_Leg", &l_ankle, [0.0, 0.0, 14.0], 22.0),
    ];
    for &(name, bone, loc, radius) in hurt_defs {
        out.push(BakeShapeDef {
            name: name.into(),
            kind: BoxKind::Hurt,
            bone: bone.into(),
            bone2: None,
            lerp_t: 0.0,
            tags: vec!["HurtBox".into()],
            loc,
            bone_space: false,
            radius,
            half_height: radius,
            capsule: false,
            abs_scale: true,
        });
    }

    // 2. Bone-tracked melee, weapon (Axe Bass), and component-space directional sweep Hitboxes.
    //    Directional sweeps use `bone_space = false` relative to `COM` so +X is ALWAYS forward and +Z is ALWAYS up!
    struct HitDef<'a> {
        name: &'a str,
        tag: &'a str,
        bone: &'a str,
        loc: [f64; 3],
        bone_space: bool,
        radius: f64,
    }
    let hit_defs = [
        HitDef {
            name: "Hit_Body",
            tag: "BodyHitBox",
            bone: &com,
            loc: [0.0, 0.0, 10.0],
            bone_space: false,
            radius: 48.0,
        },
        HitDef {
            name: "Hit_FrontSweep",
            tag: "FrontSweepHitBox",
            bone: &com,
            loc: [46.0, 0.0, 8.0],
            bone_space: false,
            radius: 42.0,
        },
        HitDef {
            name: "Hit_UpSweep",
            tag: "UpSweepHitBox",
            bone: &com,
            loc: [10.0, 0.0, 72.0],
            bone_space: false,
            radius: 48.0,
        },
        HitDef {
            name: "Hit_DownSweep",
            tag: "DownSweepHitBox",
            bone: &com,
            loc: [14.0, 0.0, -52.0],
            bone_space: false,
            radius: 48.0,
        },
        HitDef {
            name: "Hit_WideSpin",
            tag: "WideSpinHitBox",
            bone: &com,
            loc: [0.0, 0.0, 8.0],
            bone_space: false,
            radius: 64.0,
        },
        HitDef {
            name: "Hit_RightHand",
            tag: "RightHandHitBox",
            bone: &r_wrist,
            loc: [0.0, 0.0, 0.0],
            bone_space: true,
            radius: 38.0,
        },
        HitDef {
            name: "Hit_LeftHand",
            tag: "LeftHandHitBox",
            bone: &l_wrist,
            loc: [0.0, 0.0, 0.0],
            bone_space: true,
            radius: 38.0,
        },
        HitDef {
            name: "Hit_RightFoot",
            tag: "RightFootHitBox",
            bone: &r_ankle,
            loc: [0.0, 0.0, 0.0],
            bone_space: true,
            radius: 40.0,
        },
        HitDef {
            name: "Hit_LeftFoot",
            tag: "LeftFootHitBox",
            bone: &l_ankle,
            loc: [0.0, 0.0, 0.0],
            bone_space: true,
            radius: 40.0,
        },
        HitDef {
            name: "Hit_GuitarMid",
            tag: "GuitarHitBox",
            bone: &g_bone,
            loc: guitar_offsets.0,
            bone_space: true,
            radius: 48.0,
        },
        HitDef {
            name: "Hit_GuitarBlade",
            tag: "GuitarHitBox",
            bone: &g_bone,
            loc: guitar_offsets.1,
            bone_space: true,
            radius: 64.0,
        },
        HitDef {
            name: "Hit_Head",
            tag: "HeadHitBox",
            bone: &head,
            loc: [0.0, 0.0, 10.0],
            bone_space: false,
            radius: 40.0,
        },
        // Root-anchored Bat/Demon Form hitboxes: human body bones (`fml_un_COM`) can collapse or shift when
        // `showMarceline = 0, showBat = 1`, whereas `Root` always stays locked to the actor's exact world position!
        HitDef {
            name: "Hit_BatBody",
            tag: "BatBodyHitBox",
            bone: "Root",
            loc: [0.0, 0.0, 92.0],
            bone_space: false,
            radius: 62.0,
        },
        HitDef {
            name: "Hit_BatFront",
            tag: "BatFrontHitBox",
            bone: "Root",
            loc: [76.0, 0.0, 92.0],
            bone_space: false,
            radius: 66.0,
        },
        HitDef {
            name: "Hit_BatUp",
            tag: "BatUpHitBox",
            bone: "Root",
            loc: [12.0, 0.0, 148.0],
            bone_space: false,
            radius: 66.0,
        },
        HitDef {
            name: "Hit_BatDown",
            tag: "BatDownHitBox",
            bone: "Root",
            loc: [12.0, 0.0, 38.0],
            bone_space: false,
            radius: 58.0,
        },
        // Wide, low floor-level ground-pound shockwave for Flying Elbow Drop landing (no tall midair bubble!).
        HitDef {
            name: "Hit_BatSlamCenter",
            tag: "BatSlamHitBox",
            bone: "Root",
            loc: [0.0, 0.0, 30.0],
            bone_space: false,
            radius: 74.0,
        },
        HitDef {
            name: "Hit_BatSlamRight",
            tag: "BatSlamHitBox",
            bone: "Root",
            loc: [76.0, 0.0, 26.0],
            bone_space: false,
            radius: 54.0,
        },
        HitDef {
            name: "Hit_BatSlamLeft",
            tag: "BatSlamHitBox",
            bone: "Root",
            loc: [-76.0, 0.0, 26.0],
            bone_space: false,
            radius: 54.0,
        },
    ];
    for d in hit_defs {
        out.push(BakeShapeDef {
            name: d.name.into(),
            kind: BoxKind::Hit,
            bone: d.bone.into(),
            bone2: None,
            lerp_t: 0.0,
            tags: vec![d.tag.into()],
            loc: d.loc,
            bone_space: d.bone_space,
            radius: d.radius,
            half_height: d.radius,
            capsule: false,
            abs_scale: true,
        });
    }

    // 3. Extra UE5 ColliderSet hitbox shapes decoded directly from MvsHitboxSetAnimNotifyState.
    for sh in extra_hit_shapes {
        if !out.iter().any(|existing| existing.name == sh.name) {
            out.push(sh);
        }
    }

    // 4. Sockets (for VacuumKnockback, projectile spawns, and VFX anchors).
    // Include `socket:VacuumFront` (COM) plus Root-anchored `socket:BatVacuum*` for Bat specials!
    for &(sname, sbone, sloc) in &[
        ("socket:VacuumFront", com.as_str(), [62.0, 0.0, 8.0]),
        ("socket:BatVacuumFront", "Root", [78.0, 0.0, 95.0]),
        ("socket:BatVacuumUp", "Root", [12.0, 0.0, 145.0]),
        ("socket:BatVacuumDown", "Root", [18.0, 0.0, 40.0]),
    ] {
        out.push(BakeShapeDef {
            name: sname.into(),
            kind: BoxKind::Socket,
            bone: sbone.into(),
            bone2: None,
            lerp_t: 0.0,
            tags: Vec::new(),
            loc: sloc,
            bone_space: false,
            radius: 0.0,
            half_height: 0.0,
            capsule: false,
            abs_scale: false,
        });
    }
    let root_idx = find_bone_ci(bones, "Root").unwrap_or(0);
    let com_idx = find_bone_ci(bones, &com);
    let g_idx = find_bone_ci(bones, &g_bone);
    let mut socket_bones: Vec<String> = vec![r_wrist, l_wrist, head, com, g_bone];
    for s in extra_sockets {
        if !s.is_empty() && s != "None" && !socket_bones.iter().any(|b| b.eq_ignore_ascii_case(s)) {
            socket_bones.push(s.clone());
        }
    }
    for sb in socket_bones {
        let idx = resolve_ue5_bone_or_socket(bones, &sb, com_idx, g_idx, root_idx);
        if let Some(real_bone) = bones.get(idx).cloned() {
            let sock_name = format!("socket:{sb}");
            if !out.iter().any(|x| x.name.eq_ignore_ascii_case(&sock_name)) {
                out.push(BakeShapeDef {
                    name: sock_name,
                    kind: BoxKind::Socket,
                    bone: real_bone,
                    bone2: None,
                    lerp_t: 0.0,
                    tags: Vec::new(),
                    loc: [0.0; 3],
                    bone_space: true,
                    radius: 0.0,
                    half_height: 0.0,
                    capsule: false,
                    abs_scale: false,
                });
            }
        }
    }

    out
}

/// Bakes `BoxIndex` + float32 frame data (`F32s`) across all converted `MVA3` animations targeting the primary body
/// skeleton, and detects exact active held-guitar windows for each clip.
#[allow(clippy::too_many_arguments)]
pub fn bake_relaunch_boxes(
    body_mesh: &UeSkeletalMesh,
    skeletons_by_path: &IndexMap<String, UeReferenceSkeleton>,
    anim_bytes_by_path: &IndexMap<String, Vec<u8>>,
    anim_clip_paths: &[(String, String)],
    shapes: &[BakeShapeDef],
    mesh_scale: f64,
    mesh_z: f64,
    guitar_bone: Option<&str>,
) -> BakedBoxes {
    let body_sk = &body_mesh.ref_skeleton;
    let nb = body_sk.bones.len();
    let body_ref = build_ref_pose(body_sk);

    let root_idx = find_bone_ci(&body_sk.bones, "Root").unwrap_or(0);
    let com_idx = find_bone_fuzzy(&body_sk.bones, &["fml_un_COM"], &["com"]);
    let pelvis_idx = find_bone_fuzzy(&body_sk.bones, &["fml_un_C_pelvis", "pelvis"], &["pelvis", "hips"]);
    let spine_idx = find_bone_fuzzy(&body_sk.bones, &["fml_un_C_spine_c", "fml_un_C_spine_b"], &["spine_c", "spine"]);
    let head_idx = find_bone_fuzzy(&body_sk.bones, &["fml_un_C_head", "head"], &["c_head", "head"]);
    let r_wrist_idx = find_bone_fuzzy(&body_sk.bones, &["fml_un_R_wrist", "hand_r"], &["r_wrist", "r_hand"]);
    let l_wrist_idx = find_bone_fuzzy(&body_sk.bones, &["fml_un_L_wrist", "hand_l"], &["l_wrist", "l_hand"]);
    let guitar_idx = guitar_bone.and_then(|g| find_bone_ci(&body_sk.bones, g));

    let shape_bones: Vec<usize> = shapes
        .iter()
        .map(|s| resolve_ue5_bone_or_socket(&body_sk.bones, &s.bone, com_idx, guitar_idx, root_idx))
        .collect();
    let shape_bones2: Vec<Option<usize>> = shapes
        .iter()
        .map(|s| {
            s.bone2.as_deref().map(|b2| resolve_ue5_bone_or_socket(&body_sk.bones, b2, com_idx, guitar_idx, root_idx))
        })
        .collect();

    let mut needed = shape_bones.clone();
    needed.extend(shape_bones2.iter().flatten().copied());
    needed.push(root_idx);
    for b in [com_idx, pelvis_idx, spine_idx, head_idx, r_wrist_idx, l_wrist_idx, guitar_idx].into_iter().flatten() {
        needed.push(b);
    }
    let order = ancestor_chain(&body_sk.parents, needed);

    let under = |mut b: usize, top: usize| -> bool {
        loop {
            if b == top {
                return true;
            }
            let p = body_sk.parents[b];
            if p < 0 {
                return false;
            }
            b = p as usize;
        }
    };

    let out_shapes: Vec<BoxShape> = shapes
        .iter()
        .enumerate()
        .map(|(i, s)| {
            // For `abs_scale: true` shapes (`rs = 1.0`), scale the stored radius/half_height by `mesh_scale` so
            // hurtboxes and hitboxes match the fighter's visual scale (e.g. 0.85x).
            let r_scale = if s.abs_scale { mesh_scale } else { 1.0 };
            BoxShape {
                name: s.name.clone(),
                kind: s.kind,
                bone: Some(body_sk.bones[shape_bones[i]].clone()),
                tags: s.tags.clone(),
                order: Some(i as i32),
                is_2d: false,
                // mvs-sim `shape_channels` rejects `BoxKind::Hit` capsules unless `overlaps == ["Pawn"]` (which wouldn't
                // hit hurtboxes), so elongated hit colliders are decomposed into overlapping hit spheres (`capsule: false`).
                capsule: if s.kind == BoxKind::Hit { false } else { s.capsule },
                abs_scale: s.abs_scale.then_some(true),
                radius: s.radius * r_scale,
                half_height: s.half_height * r_scale,
                vbone: None,
                on_capsule: None,
                is_box: None,
                extent: None,
                abs_rot: None,
                missing: None,
                overlaps: None,
                unscaled: None,
                rot: None,
                scale: None,
                com: com_idx.is_some_and(|c| under(shape_bones[i], c)).then_some(true),
                axes: None,
                axes_const: None,
            }
        })
        .collect();

    let mut stride = 2 + out_shapes.iter().map(shape_floats).sum::<usize>();
    let com_offset = if com_idx.is_some() { stride } else { 0 };
    if com_idx.is_some() {
        stride += 2;
    }

    // Precompute per-skeleton bone map -> body_sk bone index & reference pose.
    let mut skel_maps: IndexMap<String, (BonePose, Vec<i32>)> = IndexMap::new();
    for (sp, sk) in skeletons_by_path {
        let mut map = vec![-1i32; nb];
        for (bi, bname) in body_sk.bones.iter().enumerate() {
            if let Some(si) = find_bone_ci(&sk.bones, bname) {
                map[bi] = si as i32;
            }
        }
        skel_maps.insert(sp.to_ascii_lowercase(), (build_ref_pose(sk), map));
    }

    // FK scratch buffers (UE space: X=fwd, Y=depth, Z=up).
    let mut wt = vec![0.0f64; nb * 3];
    let mut wr = vec![0.0f64; nb * 4];
    let mut ws = vec![1.0f64; nb * 3];
    let mut lt = vec![0.0f64; nb * 3];
    let mut lr = vec![0.0f64; nb * 4];
    let mut ls = vec![1.0f64; nb * 3];

    let eval_fk = |lt: &[f64], lr: &[f64], ls: &[f64], wt: &mut [f64], wr: &mut [f64], ws: &mut [f64]| {
        for &b in &order {
            let par = body_sk.parents[b];
            let (b3, b4) = (b * 3, b * 4);
            if par < 0 {
                wt[b3..b3 + 3].copy_from_slice(&lt[b3..b3 + 3]);
                wr[b4..b4 + 4].copy_from_slice(&lr[b4..b4 + 4]);
                ws[b3..b3 + 3].copy_from_slice(&ls[b3..b3 + 3]);
            } else {
                let p = par as usize;
                let (p3, p4) = (p * 3, p * 4);
                let pq = [wr[p4], wr[p4 + 1], wr[p4 + 2], wr[p4 + 3]];
                let v = qrot(pq, lt[b3] * ws[p3], lt[b3 + 1] * ws[p3 + 1], lt[b3 + 2] * ws[p3 + 2]);
                wt[b3] = wt[p3] + v[0];
                wt[b3 + 1] = wt[p3 + 1] + v[1];
                wt[b3 + 2] = wt[p3 + 2] + v[2];
                let lq = [lr[b4], lr[b4 + 1], lr[b4 + 2], lr[b4 + 3]];
                let q = qnorm(qmul(pq, lq));
                wr[b4..b4 + 4].copy_from_slice(&q);
                ws[b3] = ws[p3] * ls[b3];
                ws[b3 + 1] = ws[p3 + 1] * ls[b3 + 1];
                ws[b3 + 2] = ws[p3 + 2] * ls[b3 + 2];
            }
        }
    };

    let sample_clip_pose = |clip: &mut AnimClip<'_>,
                            time: f64,
                            sk_ref: &BonePose,
                            sk_out: &mut BonePose,
                            sk_map: &[i32],
                            lt: &mut [f64],
                            lr: &mut [f64],
                            ls: &mut [f64]| {
        clip.sample(time, sk_ref, sk_out, true, false);
        for (b, &si) in sk_map.iter().enumerate().take(nb) {
            let (b3, b4) = (b * 3, b * 4);
            if si >= 0 && (si as usize) < sk_out.n {
                let s = si as usize;
                let (s3, s4) = (s * 3, s * 4);
                lt[b3] = f64::from(sk_out.t[s3]);
                lt[b3 + 1] = f64::from(sk_out.t[s3 + 1]);
                lt[b3 + 2] = f64::from(sk_out.t[s3 + 2]);
                let q = qnorm([
                    f64::from(sk_out.r[s4]),
                    f64::from(sk_out.r[s4 + 1]),
                    f64::from(sk_out.r[s4 + 2]),
                    f64::from(sk_out.r[s4 + 3]),
                ]);
                lr[b4..b4 + 4].copy_from_slice(&q);
                ls[b3] = f64::from(sk_out.s[s3]);
                ls[b3 + 1] = f64::from(sk_out.s[s3 + 1]);
                ls[b3 + 2] = f64::from(sk_out.s[s3 + 2]);
            } else {
                lt[b3] = f64::from(body_ref.t[b3]);
                lt[b3 + 1] = f64::from(body_ref.t[b3 + 1]);
                lt[b3 + 2] = f64::from(body_ref.t[b3 + 2]);
                lr[b4] = f64::from(body_ref.r[b4]);
                lr[b4 + 1] = f64::from(body_ref.r[b4 + 1]);
                lr[b4 + 2] = f64::from(body_ref.r[b4 + 2]);
                lr[b4 + 3] = f64::from(body_ref.r[b4 + 3]);
                ls[b3] = f64::from(body_ref.s[b3]);
                ls[b3 + 1] = f64::from(body_ref.s[b3 + 1]);
                ls[b3 + 2] = f64::from(body_ref.s[b3 + 2]);
            }
        }
    };

    let bone_dist = |wt: &[f64], a: usize, b: usize| -> f64 {
        let dx = wt[a * 3] - wt[b * 3];
        let dy = wt[a * 3 + 1] - wt[b * 3 + 1];
        let dz = wt[a * 3 + 2] - wt[b * 3 + 2];
        (dx * dx + dy * dy + dz * dz).sqrt()
    };
    let dist_to_hands = |wt: &[f64], gi: usize| -> f64 {
        let mut best = f64::INFINITY;
        for wi in [r_wrist_idx, l_wrist_idx].into_iter().flatten() {
            best = best.min(bone_dist(wt, gi, wi));
        }
        best
    };
    let body_metrics = |wt: &[f64], ws: &[f64]| -> (f64, f64, f64) {
        let height = match (pelvis_idx, head_idx) {
            (Some(p), Some(h)) => bone_dist(wt, p, h),
            _ => 0.0,
        };
        let arm_anchor = spine_idx.or(pelvis_idx);
        let arm_span = match arm_anchor {
            Some(a) => {
                [r_wrist_idx, l_wrist_idx].into_iter().flatten().map(|w| bone_dist(wt, a, w)).fold(0.0_f64, f64::max)
            }
            None => 0.0,
        };
        let max_scale = [pelvis_idx, head_idx]
            .into_iter()
            .flatten()
            .map(|b| ws[b * 3].abs().max(ws[b * 3 + 1].abs()).max(ws[b * 3 + 2].abs()))
            .fold(1.0_f64, f64::max);
        (height, arm_span, max_scale)
    };

    // Determine idle baselines (from `*_Nav_Idle`, else ref pose) so we can tell precisely when the Axe Bass is
    // actively held vs parked AND when an animation stretches the skeleton into Demon/Bat Form proportions!
    let mut idle_guitar_pos = [0.0f64; 3];
    let mut idle_guitar_scale = 1.0f64;
    let mut idle_hand_dist = 0.0f64;
    let mut idle_body_height: f64;
    let mut idle_arm_span: f64;
    {
        for b in 0..nb {
            let (b3, b4) = (b * 3, b * 4);
            for k in 0..3 {
                lt[b3 + k] = f64::from(body_ref.t[b3 + k]);
                ls[b3 + k] = f64::from(body_ref.s[b3 + k]);
            }
            for k in 0..4 {
                lr[b4 + k] = f64::from(body_ref.r[b4 + k]);
            }
        }
        eval_fk(&lt, &lr, &ls, &mut wt, &mut wr, &mut ws);
        let (h0, a0, _) = body_metrics(&wt, &ws);
        idle_body_height = h0;
        idle_arm_span = a0;
        if let Some(gi) = guitar_idx {
            idle_guitar_pos = [wt[gi * 3], wt[gi * 3 + 1], wt[gi * 3 + 2]];
            idle_guitar_scale = ws[gi * 3].abs().min(ws[gi * 3 + 1].abs()).min(ws[gi * 3 + 2].abs());
            idle_hand_dist = dist_to_hands(&wt, gi);
        }

        if let Some((_, idle_path)) =
            anim_clip_paths.iter().find(|(n, _)| n.to_ascii_lowercase().ends_with("_nav_idle"))
            && let Some(bytes) = anim_bytes_by_path.get(idle_path)
            && let Ok(mut clip) = AnimClip::new(bytes, idle_path)
            && let Some((sk_ref, sk_map)) = skel_maps.get(&clip.skeleton.to_ascii_lowercase())
        {
            let mut sk_out = BonePose::new(sk_ref.n.max(clip.bone_end));
            let mut sk_ref_pad = sk_ref.clone();
            if sk_ref_pad.n < sk_out.n {
                sk_ref_pad = pad_pose(sk_ref, sk_out.n);
            }
            sample_clip_pose(&mut clip, 0.0, &sk_ref_pad, &mut sk_out, sk_map, &mut lt, &mut lr, &mut ls);
            eval_fk(&lt, &lr, &ls, &mut wt, &mut wr, &mut ws);
            let (h1, a1, _) = body_metrics(&wt, &ws);
            if h1 > 10.0 {
                idle_body_height = h1;
            }
            if a1 > 10.0 {
                idle_arm_span = a1;
            }
            if let Some(gi) = guitar_idx {
                idle_guitar_pos = [wt[gi * 3], wt[gi * 3 + 1], wt[gi * 3 + 2]];
                idle_guitar_scale = ws[gi * 3].abs().min(ws[gi * 3 + 1].abs()).min(ws[gi * 3 + 2].abs());
                idle_hand_dist = dist_to_hands(&wt, gi);
            }
        }
    }

    let mut anims: IndexMap<String, BoxAnim> = IndexMap::new();
    let mut data: Vec<f32> = Vec::new();
    let mut guitar_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut demon_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut wings_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut stake1_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut stake2_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut speaker_windows: IndexMap<String, Vec<(f64, f64)>> = IndexMap::new();
    let mut sample_curves: Vec<String> = Vec::new();

    // Bake a clean single-frame rest fallback once in case any animation belongs to a different skeleton (e.g. Bat).
    let rest_offset = data.len() as u32;
    {
        for b in 0..nb {
            let (b3, b4) = (b * 3, b * 4);
            for k in 0..3 {
                lt[b3 + k] = f64::from(body_ref.t[b3 + k]);
                ls[b3 + k] = f64::from(body_ref.s[b3 + k]);
            }
            for k in 0..4 {
                lr[b4 + k] = f64::from(body_ref.r[b4 + k]);
            }
        }
        eval_fk(&lt, &lr, &ls, &mut wt, &mut wr, &mut ws);
        let mut row = vec![0f32; stride];
        pack_frame(
            &wt,
            &wr,
            &ws,
            root_idx,
            com_idx,
            com_offset,
            shapes,
            &shape_bones,
            &shape_bones2,
            mesh_scale,
            mesh_z,
            &mut row,
        );
        data.extend_from_slice(&row);
    }

    for (clip_name, clip_path) in anim_clip_paths {
        if anims.contains_key(clip_name) {
            continue;
        }
        let Some(bytes) = anim_bytes_by_path.get(clip_path) else { continue };
        let Ok(mut clip) = AnimClip::new(bytes, clip_path) else { continue };
        let length = clip.length.max(0.05);
        let rate_scale = clip.rate_scale;
        // Relaunch moves are driven by MoveCommand / LaunchSelf notifies rather than baked root-bone translation;
        // enabling root_motion on clips with a zero root track zeroes body.vx every tick and cancels air lunges.
        let root_motion = false;

        // Only run full FK baking for clips whose skeleton matches the primary body skeleton (>= 80% bone match).
        let Some((sk_ref, sk_map)) = skel_maps.get(&clip.skeleton.to_ascii_lowercase()) else {
            anims.insert(
                clip_name.clone(),
                BoxAnim { num_frames: 1, length, rate_scale, root_motion, offset: rest_offset, step: None },
            );
            continue;
        };
        let mapped_count = sk_map.iter().filter(|&&i| i >= 0).count();
        if mapped_count * 5 < nb * 4 {
            // Alternate skeleton (e.g. 440-bone Bat skeleton): keep valid rest-pose box entry.
            anims.insert(
                clip_name.clone(),
                BoxAnim { num_frames: 1, length, rate_scale, root_motion, offset: rest_offset, step: None },
            );
            continue;
        }

        let sk_n = sk_ref.n.max(clip.bone_end);
        let sk_ref_pad = if sk_ref.n < sk_n { pad_pose(sk_ref, sk_n) } else { sk_ref.clone() };
        let mut sk_out = BonePose::new(sk_n);

        // Sample at ~30 fps (capped at 120 frames per clip) for crisp bone tracking with compact store size.
        let nf = ((length * 30.0).ceil() as usize).clamp(2, 120);
        let offset = data.len() as u32;
        data.reserve(nf * stride);

        for cn in clip.curve_names() {
            if sample_curves.len() < 24 && !sample_curves.iter().any(|x| x == cn) {
                sample_curves.push(cn.clone());
            }
        }

        // Match exact UE5 visibility curves (`show_Bass`, `show_Marceline_Bass`, `showBat`, `showMarceline`,
        // `showWings`, `show_Marceline_Stake1`, `show_Marceline_Stake2`, `show_Marceline_Speakers`).
        // Never match bare `"bat"` (matches `"combat"`!) or `"axpropbackprop"`.
        let curves = clip.curve_names().to_vec();
        let guitar_curves: Vec<String> = curves
            .iter()
            .filter(|c| {
                let l = c.to_ascii_lowercase();
                !l.contains("backprop")
                    && (l == "show_bass"
                        || l == "show_marceline_bass"
                        || l == "showbass"
                        || l == "showguitar"
                        || l == "show_guitar"
                        || (l.contains("show") && (l.contains("bass") || l.contains("guitar"))))
            })
            .cloned()
            .collect();
        let bat_curves: Vec<String> = curves
            .iter()
            .filter(|c| {
                let l = c.to_ascii_lowercase();
                l == "showbat"
                    || l == "show_bat"
                    || l.contains("bat_form")
                    || l.contains("batform")
                    || l.contains("demon_form")
                    || l.contains("demonform")
                    || l.contains("monster_form")
                    || l.contains("monsterform")
                    || l.contains("bat_vis")
                    || l.contains("demon_vis")
            })
            .cloned()
            .collect();
        let human_curve: Option<String> = curves
            .iter()
            .find(|c| {
                let l = c.to_ascii_lowercase();
                l == "showmarceline" || l == "show_marceline"
            })
            .cloned();
        let wings_curves: Vec<String> = curves
            .iter()
            .filter(|c| {
                let l = c.to_ascii_lowercase();
                l == "showwings" || l == "show_wings" || l.contains("wings_vis")
            })
            .cloned()
            .collect();
        let stake1_curves: Vec<String> = curves
            .iter()
            .filter(|c| {
                let l = c.to_ascii_lowercase();
                l.contains("show") && l.contains("stake1")
            })
            .cloned()
            .collect();
        let stake2_curves: Vec<String> = curves
            .iter()
            .filter(|c| {
                let l = c.to_ascii_lowercase();
                l.contains("show") && l.contains("stake2")
            })
            .cloned()
            .collect();
        let speaker_curves: Vec<String> = curves
            .iter()
            .filter(|c| {
                let l = c.to_ascii_lowercase();
                l.contains("show") && (l.contains("speaker") || l.contains("amp"))
            })
            .cloned()
            .collect();

        let has_exact_demon_curve = !bat_curves.is_empty() || human_curve.is_some();

        let mut active_frames = Vec::with_capacity(nf);
        let mut demon_frames = Vec::with_capacity(nf);
        let mut wings_frames = Vec::with_capacity(nf);
        let mut stake1_frames = Vec::with_capacity(nf);
        let mut stake2_frames = Vec::with_capacity(nf);
        let mut speaker_frames = Vec::with_capacity(nf);
        let mut row = vec![0f32; stride];
        for f in 0..nf {
            let t = if nf > 1 { (f as f64 / (nf - 1) as f64) * length } else { 0.0 };
            sample_clip_pose(&mut clip, t, &sk_ref_pad, &mut sk_out, sk_map, &mut lt, &mut lr, &mut ls);
            eval_fk(&lt, &lr, &ls, &mut wt, &mut wr, &mut ws);
            pack_frame(
                &wt,
                &wr,
                &ws,
                root_idx,
                com_idx,
                com_offset,
                shapes,
                &shape_bones,
                &shape_bones2,
                mesh_scale,
                mesh_z,
                &mut row,
            );
            data.extend_from_slice(&row);

            let any_on =
                |list: &[String]| -> bool { list.iter().any(|cn| clip.curve(cn, t + 1e-6).unwrap_or(0.0) > 0.5) };

            let is_guitar_active = if !guitar_curves.is_empty() {
                any_on(&guitar_curves)
            } else if let Some(gi) = guitar_idx {
                let g3 = gi * 3;
                let gx = wt[g3];
                let gy = wt[g3 + 1];
                let gz = wt[g3 + 2];
                let gscale = ws[g3].abs().min(ws[g3 + 1].abs()).min(ws[g3 + 2].abs());
                let dx = gx - idle_guitar_pos[0];
                let dy = gy - idle_guitar_pos[1];
                let dz = gz - idle_guitar_pos[2];
                let dist_from_idle = (dx * dx + dy * dy + dz * dz).sqrt();
                let hand_dist = dist_to_hands(&wt, gi);
                is_weapon_held(idle_guitar_scale, idle_hand_dist, gscale, gz, dist_from_idle, hand_dist)
            } else {
                false
            };
            active_frames.push((t, is_guitar_active));

            let is_demon = if has_exact_demon_curve {
                let bat_on = any_on(&bat_curves);
                let human_hidden =
                    human_curve.as_deref().is_some_and(|hc| clip.curve(hc, t + 1e-6).is_some_and(|v| v < 0.5));
                bat_on || human_hidden
            } else {
                let (fh, fa, _fscale) = body_metrics(&wt, &ws);
                is_demon_frame(idle_body_height, idle_arm_span, fh, fa)
            };
            demon_frames.push((t, is_demon));

            if !wings_curves.is_empty() {
                wings_frames.push((t, any_on(&wings_curves)));
            }
            if !stake1_curves.is_empty() {
                stake1_frames.push((t, any_on(&stake1_curves)));
            }
            if !stake2_curves.is_empty() {
                stake2_frames.push((t, any_on(&stake2_curves)));
            }
            if !speaker_curves.is_empty() {
                speaker_frames.push((t, any_on(&speaker_curves)));
            }
        }

        let g_spans = collapse_spans(&active_frames, length, 0.03);
        if !g_spans.is_empty() {
            guitar_windows.insert(clip_name.clone(), g_spans);
        }
        let d_spans = collapse_spans(&demon_frames, length, if has_exact_demon_curve { 0.03 } else { 0.10 });
        if !d_spans.is_empty() {
            demon_windows.insert(clip_name.clone(), d_spans);
        }
        if !wings_frames.is_empty() {
            let spans = collapse_spans(&wings_frames, length, 0.03);
            if !spans.is_empty() {
                wings_windows.insert(clip_name.clone(), spans);
            }
        }
        if !stake1_frames.is_empty() {
            let spans = collapse_spans(&stake1_frames, length, 0.03);
            if !spans.is_empty() {
                stake1_windows.insert(clip_name.clone(), spans);
            }
        }
        if !stake2_frames.is_empty() {
            let spans = collapse_spans(&stake2_frames, length, 0.03);
            if !spans.is_empty() {
                stake2_windows.insert(clip_name.clone(), spans);
            }
        }
        if !speaker_frames.is_empty() {
            let spans = collapse_spans(&speaker_frames, length, 0.03);
            if !spans.is_empty() {
                speaker_windows.insert(clip_name.clone(), spans);
            }
        }

        anims.insert(
            clip_name.clone(),
            BoxAnim { num_frames: nf as u32, length, rate_scale, root_motion, offset, step: None },
        );
    }

    let index = BoxIndex {
        mesh_scale,
        mesh_z,
        stride: stride as u32,
        com: Some(com_idx.map(|c| BoxCom { bone: body_sk.bones[c].clone(), offset: com_offset as u32 })),
        shapes: out_shapes,
        anims,
        skel: None,
        socket_axes: None,
        actors: None,
        bone_boxes: None,
    };

    BakedBoxes {
        index,
        data,
        guitar_windows,
        demon_windows,
        wings_windows,
        stake1_windows,
        stake2_windows,
        speaker_windows,
        guitar_bone: guitar_idx.map(|i| body_sk.bones[i].clone()),
        idle_guitar_pos,
        idle_guitar_scale,
        idle_hand_dist,
        idle_body_height,
        idle_arm_span,
        sample_curves,
    }
}

fn pad_pose(src: &BonePose, n: usize) -> BonePose {
    let mut p = BonePose::new(n);
    p.t[..src.t.len()].copy_from_slice(&src.t);
    p.r[..src.r.len()].copy_from_slice(&src.r);
    p.s[..src.s.len()].copy_from_slice(&src.s);
    for b in src.n..n {
        p.r[b * 4 + 3] = 1.0;
        p.s[b * 3..b * 3 + 3].fill(1.0);
    }
    p
}

#[allow(clippy::too_many_arguments)]
fn pack_frame(
    wt: &[f64],
    wr: &[f64],
    ws: &[f64],
    root_idx: usize,
    com_idx: Option<usize>,
    com_offset: usize,
    shapes: &[BakeShapeDef],
    shape_bones: &[usize],
    shape_bones2: &[Option<usize>],
    m_scale: f64,
    m_z: f64,
    out: &mut [f32],
) {
    out.fill(0.0);
    // Root pair: (fwd = X, up = Z)
    out[0] = (wt[root_idx * 3] * m_scale) as f32;
    out[1] = (wt[root_idx * 3 + 2] * m_scale) as f32;

    let mut o = 2usize;
    for (i, sh) in shapes.iter().enumerate() {
        let b = shape_bones[i];
        let (b3, b4) = (b * 3, b * 4);
        let q = [wr[b4], wr[b4 + 1], wr[b4 + 2], wr[b4 + 3]];
        let (sx, sy, sz) = if sh.abs_scale { (1.0, 1.0, 1.0) } else { (ws[b3], ws[b3 + 1], ws[b3 + 2]) };
        let v = if sh.bone_space { qrot(q, sh.loc[0] * sx, sh.loc[1] * sy, sh.loc[2] * sz) } else { sh.loc };
        let (bx, by, bz) = if let Some(b2) = shape_bones2[i] {
            let t = sh.lerp_t.clamp(0.0, 1.0);
            let b2_3 = b2 * 3;
            (
                wt[b3] + (wt[b2_3] - wt[b3]) * t,
                wt[b3 + 1] + (wt[b2_3 + 1] - wt[b3 + 1]) * t,
                wt[b3 + 2] + (wt[b2_3 + 2] - wt[b3 + 2]) * t,
            )
        } else {
            (wt[b3], wt[b3 + 1], wt[b3 + 2])
        };
        let cx = bx + v[0];
        let cy = by + v[1];
        let cz = bz + v[2];
        let cf = cx * m_scale;
        let cu = cz * m_scale + m_z;
        let cd = cy * m_scale;

        let is_capsule = sh.kind != BoxKind::Hit && sh.capsule;
        if sh.kind == BoxKind::Socket {
            out[o] = cf as f32;
            out[o + 1] = cu as f32;
            o += 2;
        } else if is_capsule {
            let axis = if sh.bone_space { qrot(q, 0.0, 0.0, 1.0) } else { [0.0, 0.0, 1.0] };
            let rs = sx.abs().min(sy.abs()) * if sh.abs_scale { 1.0 } else { m_scale };
            let h = (sh.half_height * sz.abs() * if sh.abs_scale { 1.0 } else { m_scale } - sh.radius * rs).max(0.0);
            out[o] = (cf - axis[0] * h) as f32;
            out[o + 1] = (cu - axis[2] * h) as f32;
            out[o + 2] = (cd - axis[1] * h) as f32;
            out[o + 3] = (cf + axis[0] * h) as f32;
            out[o + 4] = (cu + axis[2] * h) as f32;
            out[o + 5] = (cd + axis[1] * h) as f32;
            out[o + 6] = rs as f32;
            o += 7;
        } else {
            let rs = if sh.abs_scale { 1.0 } else { sx.abs().min(sy.abs()).min(sz.abs()) * m_scale };
            out[o] = cf as f32;
            out[o + 1] = cu as f32;
            out[o + 2] = cd as f32;
            out[o + 3] = rs as f32;
            o += 4;
        }
    }

    if let Some(c) = com_idx {
        out[com_offset] = (wt[c * 3] * m_scale) as f32;
        out[com_offset + 1] = (wt[c * 3 + 2] * m_scale + m_z) as f32;
    }
}

fn collapse_spans(frames: &[(f64, bool)], length: f64, min_dur: f64) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let mut cur_start: Option<f64> = None;
    for (i, &(t, on)) in frames.iter().enumerate() {
        match (cur_start, on) {
            (None, true) => cur_start = Some(t),
            (Some(s), false) => {
                let end = frames.get(i.saturating_sub(1)).map_or(t, |&(pt, _)| pt);
                if end - s >= min_dur {
                    spans.push((s, end));
                }
                cur_start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = cur_start
        && length - s >= min_dur
    {
        spans.push((s, length));
    }
    spans
}

fn is_demon_frame(idle_height: f64, idle_arm_span: f64, height: f64, arm_span: f64) -> bool {
    let height_stretched = idle_height > 20.0 && height > idle_height * 1.55;
    let arms_stretched = idle_arm_span > 20.0 && arm_span > idle_arm_span * 1.60;
    height_stretched || arms_stretched
}

fn is_weapon_held(
    idle_scale: f64,
    idle_hand_dist: f64,
    scale: f64,
    z: f64,
    dist_from_idle: f64,
    hand_dist: f64,
) -> bool {
    if idle_scale < 0.15 {
        scale > 0.15
    } else if idle_hand_dist.is_finite() && idle_hand_dist > 65.0 {
        // Weapon bone parks away from her hands at idle (e.g. Marceline's `bass3` at z=286 cm, 94.3 cm from wrists):
        // show it ONLY when pulled into her hands!
        scale > 0.15 && hand_dist < (idle_hand_dist * 0.62).min(60.0)
    } else {
        scale > 0.15 && z > 20.0 && dist_from_idle > 12.0
    }
}

#[cfg(test)]
mod tests {
    use mvs_iostore::assets::{
        UeBoxSphereBounds, UeIndexBuffer, UePositionBuffer, UeSkelMeshLod, UeSkelMeshSection, UeSkinWeightBuffer,
        UeStaticVertexBuffer,
    };

    use super::*;

    #[test]
    fn demon_frame_detects_stretched_proportions_without_smear_false_positives() {
        assert!(!is_demon_frame(150.9, 123.9, 195.0, 165.0));
        assert!(is_demon_frame(150.9, 123.9, 250.0, 130.0));
        assert!(is_demon_frame(150.9, 123.9, 155.0, 210.0));
    }

    #[test]
    fn weapon_held_detects_sky_parked_and_scaled_modes() {
        // Marceline's `bass3`: parked at z=286 cm, 94.3 cm from wrists at idle!
        assert!(!is_weapon_held(1.0, 94.3, 1.0, 286.0, 40.0, 92.0));
        assert!(!is_weapon_held(1.0, 94.3, 1.0, 240.0, 50.0, 72.0));
        assert!(is_weapon_held(1.0, 94.3, 1.0, 120.0, 165.0, 38.0));
        assert!(!is_weapon_held(1.0, 94.3, 0.0, 120.0, 165.0, 38.0));
        // Scale-hidden weapon bone at idle:
        assert!(!is_weapon_held(0.0, 10.0, 0.01, 100.0, 50.0, 20.0));
        assert!(is_weapon_held(0.0, 10.0, 1.0, 100.0, 50.0, 20.0));
    }

    #[test]
    fn finds_most_weighted_non_root_bone() {
        let mut wdata = Vec::new();
        // 2 verts weighted 100% to local bone 1 (ref bone 2 = "guitar_root")
        for _ in 0..2 {
            wdata.push(1);
            wdata.push(255);
        }
        let mesh = UeSkeletalMesh {
            path: "/Character_C031/C031_Bass_SkelMesh.C031_Bass_SkelMesh".into(),
            bounds: UeBoxSphereBounds::default(),
            materials: Vec::new(),
            ref_skeleton: UeReferenceSkeleton {
                bones: vec!["Root".into(), "fml_un_COM".into(), "guitar_root".into()],
                parents: vec![-1, 0, 1],
                pose: vec![0.0; 30],
            },
            lods: vec![UeSkelMeshLod {
                screen_size: 1.0,
                required_bones: vec![0, 1, 2],
                active_bone_indices: vec![0, 1, 2],
                sections: vec![UeSkelMeshSection {
                    material_index: 0,
                    base_index: 0,
                    num_triangles: 1,
                    recompute_tangent: false,
                    cast_shadow: true,
                    base_vertex_index: 0,
                    bone_map: vec![0, 2],
                    num_vertices: 2,
                    max_bone_influences: 1,
                    cloth: false,
                    disabled: false,
                }],
                index: UeIndexBuffer::default(),
                position: UePositionBuffer { vertices: 2, data: vec![0u8; 24] },
                vertex: UeStaticVertexBuffer::default(),
                weights: UeSkinWeightBuffer {
                    variable_bones_per_vertex: false,
                    max_bone_influences: 1,
                    num_bones: 2,
                    vertices: 2,
                    use_16bit_bone_index: false,
                    use_16bit_bone_weight: false,
                    data: wdata,
                    lookup: None,
                },
                color: None,
            }],
        };
        assert_eq!(most_weighted_bone(&mesh).as_deref(), Some("guitar_root"));
    }

    #[test]
    fn builds_consistent_box_index_stride() {
        let sk = UeReferenceSkeleton {
            bones: vec!["Root".into(), "fml_un_COM".into(), "fml_un_C_pelvis".into(), "fml_un_C_head".into()],
            parents: vec![-1, 0, 1, 2],
            pose: vec![
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, // Root
                0.0, 0.0, 80.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, // COM
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, // pelvis
                0.0, 0.0, 60.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, // head
            ],
        };
        let mesh = UeSkeletalMesh {
            path: "/Character_C031/C031_SkelMesh.C031_SkelMesh".into(),
            ref_skeleton: sk.clone(),
            ..Default::default()
        };
        let extra = vec![BakeShapeDef {
            name: "Shape_UE5Hit_CapsuleGuard".into(),
            kind: BoxKind::Hit,
            bone: "Root".into(),
            bone2: None,
            lerp_t: 0.0,
            tags: vec!["UE5Hit_Test".into()],
            loc: [40.0, 0.0, 90.0],
            bone_space: false,
            radius: 30.0,
            half_height: 80.0,
            capsule: true,
            abs_scale: true,
        }];
        let shapes = build_default_shapes(&sk, None, ([0.0; 3], [0.0, 0.0, 50.0]), extra, &[]);
        let baked = bake_relaunch_boxes(&mesh, &IndexMap::new(), &IndexMap::new(), &[], &shapes, 1.0, -90.0, None);
        assert_eq!(baked.data.len(), baked.index.stride as usize);
        assert!(baked.index.shapes.iter().any(|s| s.kind == BoxKind::Hurt));
        assert!(baked.index.shapes.iter().any(|s| s.kind == BoxKind::Hit));
        assert!(baked.index.shapes.iter().any(|s| s.kind == BoxKind::Socket));
        assert!(baked.index.shapes.iter().filter(|s| s.kind == BoxKind::Hit).all(|s| !s.capsule));
    }

    #[test]
    fn interpolates_two_bone_segment_and_scales_abs_radii_by_mesh_scale() {
        let sk = UeReferenceSkeleton {
            bones: vec!["Root".into(), "fml_un_R_wrist".into(), "bass3".into()],
            parents: vec![-1, 0, 0],
            pose: vec![
                0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, // Root at (0,0,0)
                20.0, 0.0, 100.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, // R_wrist at (20,0,100)
                120.0, 0.0, 140.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, // bass3 at (120,0,140)
            ],
        };
        let mesh = UeSkeletalMesh {
            path: "/Character_C031/C031_SkelMesh.C031_SkelMesh".into(),
            ref_skeleton: sk,
            ..Default::default()
        };
        let shapes = vec![BakeShapeDef {
            name: "MidBlade".into(),
            kind: BoxKind::Hit,
            bone: "fml_un_R_wrist".into(),
            bone2: Some("bass3".into()),
            lerp_t: 0.5,
            tags: vec!["UE5Hit_Blade".into()],
            loc: [0.0; 3],
            bone_space: false,
            radius: 40.0,
            half_height: 40.0,
            capsule: false,
            abs_scale: true,
        }];
        let baked = bake_relaunch_boxes(&mesh, &IndexMap::new(), &IndexMap::new(), &[], &shapes, 0.85, -90.0, None);
        // Midpoint of (20,0,100) and (120,0,140) is (70,0,120). Scaled by 0.85 with mesh_z=-90:
        // cf = 70 * 0.85 = 59.5, cu = 120 * 0.85 - 90 = 12.0, radius = 40 * 0.85 = 34.0.
        assert!((baked.index.shapes[0].radius - 34.0).abs() < 1e-6);
        assert!((f64::from(baked.data[2]) - 59.5).abs() < 1e-4);
        assert!((f64::from(baked.data[3]) - 12.0).abs() < 1e-4);
    }

    #[test]
    fn resolves_ue5_socket_names_to_body_bones() {
        let bones: Vec<String> = [
            "Root",
            "fml_un_COM",
            "fml_un_C_head",
            "fml_un_R_wrist",
            "fml_un_L_wrist",
            "fml_un_R_ankle",
            "fml_un_L_ankle",
            "bass3",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "fml_un_R_wristSocket", Some(1), Some(7), 0), 3);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "L_Hand", Some(1), Some(7), 0), 4);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "R_Foot", Some(1), Some(7), 0), 5);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "Guitar", Some(1), Some(7), 0), 7);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "fml_un_C_axHead", Some(1), Some(7), 0), 7);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "fml_un_C_prop1", Some(1), Some(7), 0), 3);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "fml_un_C_prop2", Some(1), Some(7), 0), 4);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "__COM__", Some(1), Some(7), 0), 1);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "UnknownSocket", Some(1), Some(7), 0), 1);
        assert_eq!(resolve_ue5_bone_or_socket(&bones, "Root", Some(1), Some(7), 0), 0);
    }
}
