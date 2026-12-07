//! Generic curve-driven submesh pose hook for opt-in custom / Relaunch-backported characters (`CustomCharMeta` with
//! `base_render: None`). Evaluates animation float curves matching a skin's facial expression or weapon submesh keys
//! (such as `showEyesSlits`, `showFangs`, `showBrowsLarge`, `showGuitar`) so imported UE5 rigs animate their face
//! swaps cleanly without overlapping layers.

use mvs_sim::World;
use mvs_sim::fighter::FighterId;

use super::{CharRender, PoseHook, PoseOf, PreviewStep};
use crate::anim::Clips;
use crate::view::{CharView, PoseRules};

pub(crate) const CUSTOM_GENERIC: CharRender = CharRender { pose: Some(custom_pose), ..CharRender::GENERIC };

#[derive(Debug)]
struct CustomCharPose {
    /// Lowercased alphanumeric-only key for each skin part, in view part order.
    norm_keys: Vec<String>,
    default_eyes: Option<usize>,
    default_brows: Option<usize>,
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

fn strip_vis_affixes(n: &str) -> &str {
    let s = n.strip_prefix("show").or_else(|| n.strip_prefix("hide")).unwrap_or(n);
    s.strip_suffix("visible").or_else(|| s.strip_suffix("vis")).unwrap_or(s)
}

fn custom_pose(_view: &mut CharView, _clips: &Clips, of: &PoseOf<'_>) -> Box<dyn PoseHook> {
    let norm_keys: Vec<String> = of.part_keys.iter().map(|k| norm(k)).collect();
    let default_eyes = norm_keys.iter().position(|k| k == "eyes");
    let default_brows = norm_keys.iter().position(|k| k == "browssmall" || k == "brows");
    Box::new(CustomCharPose { norm_keys, default_eyes, default_brows })
}

impl CustomCharPose {
    fn apply_clip_curves(&self, view: &mut CharView, clips: &Clips, anim_name: &str, time: f64) {
        let Some(c) = clips.get(anim_name) else { return };
        let anim = &clips.clips[c].anim;
        let names = anim.curve_names();
        if names.is_empty() {
            return;
        }
        let mut alt_eyes_on = false;
        let mut alt_brows_on = false;
        for cn in names {
            let n = norm(cn);
            let stripped = strip_vis_affixes(&n);
            if stripped.is_empty() {
                continue;
            }
            let invert = n.starts_with("hide");
            for (k, pk) in self.norm_keys.iter().enumerate() {
                if pk == stripped || pk == &n {
                    let Some(val) = anim.curve(cn, time + 1e-6) else { continue };
                    let on = if invert { val <= 0.5 } else { val > 0.5 };
                    if k < view.part_on.len() {
                        view.part_on[k] = on;
                    }
                    if on && Some(k) != self.default_eyes && pk.contains("eye") {
                        alt_eyes_on = true;
                    }
                    if on && Some(k) != self.default_brows && pk.contains("brow") {
                        alt_brows_on = true;
                    }
                }
            }
        }
        if alt_eyes_on
            && let Some(e) = self.default_eyes
            && e < view.part_on.len()
        {
            view.part_on[e] = false;
        }
        if alt_brows_on
            && let Some(b) = self.default_brows
            && b < view.part_on.len()
        {
            view.part_on[b] = false;
        }
    }
}

impl PoseRules for CustomCharPose {}

impl PoseHook for CustomCharPose {
    fn set(&mut self, w: &World, f: FighterId, view: &mut CharView, clips: &Clips) {
        let fi = w.fighter(f);
        let name = w.names.str(fi.anim.anim);
        if !name.is_empty() {
            self.apply_clip_curves(view, clips, name, f64::from(fi.anim.anim_time));
        }
    }

    fn preview_step(&mut self, view: &mut CharView, clips: &Clips, step: &PreviewStep<'_>) {
        // Reset facial expression layers to default before applying this clip's curves so preview clips
        // without curves never leave stale expression layers stuck on.
        for (k, pk) in self.norm_keys.iter().enumerate() {
            if k >= view.part_on.len() {
                break;
            }
            let is_face = pk.contains("eye") || pk.contains("brow") || pk.contains("teeth") || pk.contains("fang");
            if is_face {
                view.part_on[k] = Some(k) == self.default_eyes || Some(k) == self.default_brows;
            }
        }
        if !step.anim.is_empty() {
            self.apply_clip_curves(view, clips, step.anim, step.time);
        }
    }
}
