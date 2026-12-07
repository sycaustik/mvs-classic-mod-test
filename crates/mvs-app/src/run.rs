//! The match loop: the fixed 60 Hz steps from the frame's
//! time, per step the devices read, the World stepped, the views placed, the effects, the HUD and the camera ticked;
//! per frame the views and camera at the step's alpha, the renderer's picture, the HUD and the UI on the back
//! buffer, presented. It runs on the shell's window, renderer, devices, sound and UI (app.rs).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use mvs_audio::tape::post::Line;
use mvs_data::GameData;
use mvs_render::fx::Fx;
use mvs_render::fx::surfaces::{level_surfaces, stage_surfaces};
use mvs_render::scenery::layout::PieceBounds;
use mvs_render::scenery::{SceneryMatch, level_emitters};
use mvs_render::warm::WarmLists;
use mvs_sim::ai::bt::{BtBot, LAB_BOTS};
use mvs_sim::ai::expert::{EXPERT_LEVEL, Workers};
use mvs_sim::events::EndPhase;
use mvs_sim::input::NO_INPUT;
use mvs_sim::setup::{MatchPlayer, Rules, TeamStyle};
use mvs_sim::world::flow::podium_data;
use mvs_sim::{Event, InputState, MatchSetup, World};
use mvs_sim_trace::Book;
use mvs_trace::record::InputRecord;
use mvs_trace::{Trace, TraceWriter};
use mvs_ui::element::{BoxEl, DrawEffects, Element, ElementList, PaintGeometry};
use mvs_ui::hud::away::AwayOverlay;
use mvs_ui::hud::world_widget::WorldWidgets;
use mvs_ui::hud::{Anchor, Hud, HudArcade, HudFrame, HudPlayer, HudSetup, LABEL_ACTIONS, LabelInput, Slots};
use mvs_ui::results::{EndOfGame, EogPlayer};
use mvs_ui::text::Fonts;
use mvs_view::{ActorPose, Camera, FighterPose, FrameInput, FrameTime, HudPoint, MatchCamera, ViewPoser};

use crate::app::{Frame, MatchEnd, MatchKind, MatchStart, Shell, UiShared};
use crate::audio::scopes::Index;
use crate::audio::{BeginOpts, MatchAudio, TapeWriter, play};
use crate::input::{DeviceKind, Devices};
use crate::lab_host::{LabHost, Taken};
use crate::lab_setup::{LabCarry, LabRoll};
use crate::lab_tools::LabTools;
use crate::match_chat::{BoxKey, MatchChat, Overlay as ChatOverlay, Submit};
use crate::match_lab::LabEffect;
use crate::pause::{PauseHost, has_pause_menu};
use crate::prepare::{Pending, PrepKey, PrepareJob, Prepared};
use crate::rumble::MatchRumble;
use crate::script::Gate;
use crate::spectator::SpectatorHost;
use crate::tutorial::{MatchParts, TutorialHost};
use crate::waves::{EndBeat, EndStep};
use crate::{Error, Result};
use mvs_ui::bindings::Bindings;
use mvs_ui::menu::MenuInput;
use mvs_ui::menu::training_config::{LAB_EXPERT, LabConfig};
use unicode_segmentation::UnicodeSegmentation;

/// The sim's step, s.
pub const STEP: f64 = 1.0 / 60.0;
/// A frame's real time at most, s (a long stall is not caught up).
const MAX_DT: f64 = 0.25;
/// PreTravel's fade to black, s (opacity over 0.3 s linear, the menus' type 0 transition).
const FADE: f64 = 0.3;
/// (the port's own, dev) The least damage of `--play-shot`'s moments (bot matches' combos are short).
const PLAY_SHOT_LEAST: f64 = 10.0;
/// The UI layer of the fade and of the perf line: over every HUD widget.
const TOP_LAYER: i32 = 1 << 20;
/// A match runs on an open store.
const NO_STORE: &str = "a match runs on an open store";

/// How a match runs beside what it is (the command line's capture and timing options).
#[derive(Debug)]
pub struct MatchOptions {
    /// `--shot`: the ticks whose frame is written as a PNG to `out`; the clock held at one step a frame.
    pub shots: Vec<u32>,
    /// Where the shots and the results' shot are written.
    pub out: PathBuf,
    /// `--trace-out`: the file a replay's own trace (the Rust World's record of the match) is written to; none
    /// without it.
    pub trace_out: Option<PathBuf>,
    /// `--real-pace`: a replay stepped by real time (the 60 Hz accumulator, presented synced to the display) instead of
    /// one step a frame, for frame-cost runs of a known match; its `--shot` pictures are of the first frame drawn at
    /// or past each tick, on that clock (the HUD and views between two ticks, as a played match draws them).
    pub real_pace: bool,
    /// `--throttle`: the frame's CPU time stretched this many times by a spin before the present (1: none), as a
    /// CPU throttle slows its main thread.
    pub throttle: f64,
    /// `--shot-results`: the results screen's frame this many seconds after it opens written as
    /// `<out>/results.png`, then the match left.
    pub results_shot: Option<f64>,
    /// (the port's own, dev) `--swim-test`: the players' inputs scripted (`crate::swim_test`).
    pub swim_test: bool,
    /// (the port's own, dev) `--ko-cam-shot <n>`: the KO cam's frame at its re-run's tick n after the ring-out's
    /// written as `<out>/ko-cam.png`, then the run left.
    pub ko_cam_shot: Option<i32>,
    /// (the port's own, dev) `--play-shot <n>`: the play of the match's frame at its re-run's tick n after its last
    /// hit's written as `<out>/play.png`, then the run left.
    pub play_shot: Option<i32>,
}

impl Default for MatchOptions {
    fn default() -> MatchOptions {
        MatchOptions {
            shots: Vec::new(),
            out: PathBuf::from("."),
            trace_out: None,
            real_pace: false,
            throttle: 1.0,
            results_shot: None,
            swim_test: false,
            ko_cam_shot: None,
            play_shot: None,
        }
    }
}

/// The match's set-up when no trace gives one: 1v1, Shaggy against Shaggy, two ring-outs or 60 s, its flow on (the
/// trace match m4-flow's).
// Deviation: no menus pick the match; the second player has no bot (no AI is ported), so it stands.
/// The port's own Rising Lava as drawn this frame: its surface between the last two ticks, None while it is off or
/// at rest on the blast box's bottom.
fn lava_at(w: &World, alpha: f32, time: f32) -> Option<mvs_render::lava::LavaAt> {
    let level = mvs_sim::world::own_rules::lava_level_at(w, alpha - 1.0)?;
    let b = &w.stage.blast;
    (level > b.bottom + 1.0).then(|| mvs_render::lava::LavaAt {
        level: f64::from(level),
        // (sim x is UE -Y)
        middle: -f64::from(b.left + b.right) / 2.0,
        time,
    })
}

/// The port's own Wind as drawn this frame: its gust between the last two ticks, None between gusts.
fn wind_at(w: &World, alpha: f32, time: f32) -> Option<mvs_render::wind::WindAt> {
    use mvs_sim::world::own_rules::{WIND_WARN, gust_at};
    let g = gust_at(w, alpha - 1.0)?;
    let s = mvs_sim::consts::DT;
    #[allow(clippy::cast_precision_loss)]
    Some(mvs_render::wind::WindAt { age: g.age * s, blow: g.blow, dir: g.dir, warn: WIND_WARN as f32 * s, time })
}

/// The port's own Black Hole as drawn this frame: between the last two ticks, None while it is off.
fn hole_at(w: &World, alpha: f32, time: f32) -> Option<mvs_render::hole::HoleAt> {
    use mvs_sim::world::own_rules::{HOLE_CORE, hole_at};
    let h = hole_at(w, alpha - 1.0).filter(|h| h.open > 0.0)?;
    // (sim x is UE -Y; the fighters' plane is UE X 0)
    Some(mvs_render::hole::HoleAt { at: [0.0, -f64::from(h.x), f64::from(h.y)], core: HOLE_CORE, open: h.open, time })
}

/// The port's own Flood or Storm Flood as drawn this frame: the water between the last two ticks and the fighters
/// whose middle crossed its surface in the last tick (their splashes), None while no flood is on or it is down at
/// the blast box's bottom. A stage's own sea is the same water, always risen, with its tide's turn and wet line and
/// its geyser.
fn flood_at(w: &World, alpha: f32, time: f32) -> Option<mvs_render::flood::FloodAt> {
    use mvs_render::flood::{Crossing, FloodAt, FloodStyle};
    use mvs_sim::world::own_rules::{WATER_RISE_TICKS, WaterStyle, geyser_at, water_at};
    let wa = water_at(w, alpha - 1.0).filter(|wa| wa.risen > 0.0)?;
    let s = mvs_sim::consts::DT;
    let b = &w.stage.blast;
    let mut crossings = [None; 8];
    if let (Some(now), Some(was)) = (water_at(w, 0.0), water_at(w, -1.0)) {
        let mut k = 0;
        for (i, &f) in w.players.iter().enumerate() {
            let fi = w.fighter(f);
            let (y, py) = (fi.body.y, fi.body.prev_y);
            // (a fighter the water rose past, standing, makes no splash)
            let crossed = (py - was.level) * (y - now.level) < 0.0 && (y - py).abs() > 4.0;
            // (only where the water is: a stage's sea with banks has none past them)
            if fi.life.dead != 0.0 || !crossed || !now.covers(fi.body.x) || k == crossings.len() {
                continue;
            }
            crossings[k] = Some(Crossing {
                key: u32::try_from(i).unwrap_or(u32::MAX),
                tick: w.flow.tick,
                // (sim x is UE -Y)
                y: -fi.body.x,
                speed: (y - py).abs() / s,
            });
            k += 1;
        }
    }
    let ice = mvs_sim::world::winter::pond_ice_at(w, alpha - 1.0);
    // (the pond's ice breaking: a splash out of each crack it broke at, the tick it broke, read at the tick's own
    // time so the key holds from frame to frame; kept apart from the fighters' keys)
    if let Some(p) = ice.filter(|p| p.refreeze.is_some() && p.crack_age * s < BREAK_SPLASH_S) {
        #[allow(clippy::cast_possible_truncation)]
        let tick =
            w.flow.tick - mvs_sim::world::winter::pond_ice_at(w, 0.0).map_or(0.0, |q| q.crack_age).round() as i32;
        let free = crossings.iter_mut().filter(|c| c.is_none());
        for (n, (c, &x)) in free.zip(&p.crack_x).enumerate() {
            *c = Some(Crossing { key: BREAK_KEY + u32::try_from(n).unwrap_or(0), tick, y: -x, speed: BREAK_SPEED });
        }
    }
    #[allow(clippy::cast_precision_loss)]
    Some(FloodAt {
        style: match wa.style {
            WaterStyle::Tropical => FloodStyle::Tropical,
            WaterStyle::Storm => FloodStyle::Storm,
            WaterStyle::Ice => FloodStyle::Ice,
        },
        level: f64::from(wa.level),
        middle: -f64::from(b.left + b.right) / 2.0,
        risen: wa.risen,
        age: wa.age * s,
        rise: WATER_RISE_TICKS as f32 * s,
        time,
        crossings,
        sea: w.data.stage.sea.as_ref().map(|sea| sea_at(w, sea, alpha, wa.age)),
        // (sim x is UE -Y)
        geyser: geyser_at(w, alpha - 1.0).map(|g| mvs_render::flood::GeyserAt { y: -g.x, age: g.age * s }),
        across: across(wa.left, wa.right),
        ice_break: ice.map(|p| ice_break(&p)),
        top: ice_top(&w.data.stage).or(ice.map(|p| f64::from(p.top))),
    })
}

/// (the port's own) The pond's ice breaking's splashes: their keys (past any fighter's), how long after the break
/// they are made (s) and the crossing speed each is drawn as (cm/s).
const BREAK_KEY: u32 = 100;
const BREAK_SPLASH_S: f32 = 0.25;
const BREAK_SPEED: f32 = 1100.0;

/// The pond's ice as the look takes it (sim x = -UE Y; ticks to seconds): open water across the pond once it
/// broke, closing as it refreezes, and its cracks.
fn ice_break(p: &mvs_sim::world::winter::PondIce) -> mvs_render::flood::IceBreak {
    let crack = |k: usize| (k < usize::from(p.cracks)).then(|| -p.crack_x[k]);
    mvs_render::flood::IceBreak {
        share: p.refreeze.map_or(0.0, |r| 1.0 - r.clamp(0.0, 1.0)),
        middle: -(p.left + p.right) / 2.0,
        width: p.right - p.left,
        cracks: [crack(0), crack(1)],
        age: p.crack_age * mvs_sim::consts::DT,
        broken: p.refreeze.is_some(),
    }
}

/// The top (UE Z, cm) of a stage's pond's ice, its `winter.ice` solid's: the sheet the fighters stand on.
pub(crate) fn ice_top(data: &mvs_data::stage::StageData) -> Option<f64> {
    let name = data.winter.as_ref()?.ice.as_ref()?;
    let s = data.solids.iter().flatten().find(|s| &s.name == name)?;
    Some(s.center.get(2)? + s.half_extent.get(2)?)
}

/// (the port's own) A stage's winter hazards as drawn this frame (`mvs_sim::world::winter`'s views between the
/// last two ticks; sim x = -UE Y, sim y = UE Z, ticks to seconds); None on a stage without them.
fn winter_at(w: &World, alpha: f32, time: f32) -> Option<mvs_render::winter::WinterAt> {
    use mvs_render::winter::{BlizzardAt, IcicleAt, IcicleLook, PresentAt, SleighAt, WinterAt};
    use mvs_sim::world::winter::{IcicleState, blizzard_at, icicles_at, present_at, sleigh_at};
    w.data.stage.winter.as_ref()?;
    let s = mvs_sim::consts::DT;
    let part = alpha - 1.0;
    let icicles = icicles_at(w, part)
        .into_iter()
        .map(|ic| IcicleAt {
            y: -ic.x,
            root: ic.root,
            look: match ic.state {
                IcicleState::Hanging { grown } => IcicleLook::Hanging { grown },
                IcicleState::Shaking { age } => IcicleLook::Shaking { age: age * s },
                IcicleState::Falling { tip } => IcicleLook::Falling { tip },
                IcicleState::Shattered { y, age } => IcicleLook::Shattered { z: y, age: age * s },
            },
        })
        .collect();
    Some(WinterAt {
        time,
        icicles,
        blizzard: blizzard_at(w, part).map(|b| BlizzardAt {
            dir: -b.dir,
            strength: b.strength,
            age: b.age * s,
            tell: b.tell,
        }),
        // (its bells ring before it comes in sight)
        sleigh: sleigh_at(w, part).filter(|sl| sl.age >= 0.0).map(|sl| SleighAt {
            y: -sl.x,
            z: sl.y,
            dir: -sl.dir,
            age: sl.age * s,
        }),
        present: present_at(w, part).map(|(x, y, age)| PresentAt { y: -x, z: y, age: age * s }),
    })
}

/// The water's extent across as the look takes it (UE Y, the lower, then the upper) from the sim's `Water` `left`
/// and `right` (sim x = -UE Y); None when it spans everything (a Flood's water, a sea with no `across`).
fn across(left: mvs_sim::Real, right: mvs_sim::Real) -> Option<[f32; 2]> {
    let far = mvs_sim::Real::MAX / 2.0;
    (left > -far && right < far).then_some([-right, -left])
}

/// How long before and after a turn of the tide its foam line shimmers (s), and how far back the faces it left stay
/// wet: WET_SAMPLES looks back, WET_STEP ticks apart (4 s).
const TURN_S: f64 = 1.6;
const WET_SAMPLES: u16 = 12;
const WET_STEP: u16 = 20;

/// (the port's own) A stage's sea's tide as drawn: how near a turn it is (its high and its low, from the sim's
/// `own_rules::water_at` tide: `sea.period` seconds from low back to low, from the match's start), none at the
/// match's first low or with no tide; and the highest its surface was over the last few seconds.
fn sea_at(w: &World, sea: &mvs_data::stage::StageSea, alpha: f32, age: f32) -> mvs_render::flood::SeaAt {
    use mvs_sim::consts::{DT, TICK_HZ};
    use mvs_sim::world::own_rules::water_at;
    // (the sim's whole ticks of a period)
    let half = (sea.period * f64::from(TICK_HZ) + 0.5).trunc() / 2.0;
    let age = f64::from(age);
    let turn = if !w.setup.allow_hazards || half < 1.0 || age < half / 2.0 {
        0.0
    } else {
        let x = age.rem_euclid(half);
        let d = x.min(half - x) * f64::from(DT);
        let k = (1.0 - d / TURN_S).clamp(0.0, 1.0);
        k * k * (3.0 - 2.0 * k)
    };
    // (the wet line keeps the tide's highest of the last seconds, sampled every WET_STEP ticks)
    let wet = (0..=WET_SAMPLES)
        .filter_map(|k| water_at(w, alpha - 1.0 - f32::from(k * WET_STEP)))
        .map(|wa| f64::from(wa.level))
        .fold(f64::MIN, f64::max);
    #[allow(clippy::cast_possible_truncation)]
    mvs_render::flood::SeaAt { turn: turn as f32, wet }
}

/// Whether the rule `r` can be on in the match `w`: in the set-up's mutators or the wheel's pool.
fn may_have(w: &World, r: mvs_sim::world::own_rules::Rule) -> bool {
    let key = r.key();
    w.setup.mutators.iter().any(|m| m == key) || w.setup.wheel.as_ref().is_some_and(|x| x.pool.iter().any(|m| m == key))
}

pub fn default_setup() -> MatchSetup {
    let p = || MatchPlayer { character: Some("shaggy".to_owned()), ..MatchPlayer::default() };
    MatchSetup {
        team_style: TeamStyle::OneVsOne,
        players: vec![p(), p()],
        rules: Some(Rules { knockouts_to_win: 2.0, duration: 60.0, stocks: false }),
        flow: true,
        ..MatchSetup::default()
    }
}

/// (the port's own, dev) The 3D feel test's keyboard strafe: E toward the camera (+1), Q away from it (-1). Neither
/// key has an action in the build's default bindings.
fn strafe_keys(devices: &Devices) -> f64 {
    let on = |k: &str| if devices.key_held(k) { 1.0 } else { 0.0 };
    on("E") - on("Q")
}

/// (the port's own, dev) The 3D feel test's pad strafe: with L3 (Gamepad_LeftThumbstick, no action in the build's
/// default bindings) held the left stick's up and down strafe (up away from the camera) and are taken from the
/// fighter: no jump, crouch or fast fall.
fn pad_strafe(d: &mut crate::input::InputDevice) -> f64 {
    const L3: u16 = 1 << 10;
    let Some(p) = d.pad.as_mut().filter(|p| p.buttons & L3 != 0) else { return 0.0 };
    let strafe = -p.ly;
    p.ly = 0.0;
    p.stick_up = false;
    strafe
}

/// (the port's own, dev) The 3D feel test's strafe axis of player `slot` for the coming step.
fn set_strafe(w: &mut World, slot: usize, strafe: f64) {
    let Some(s) = &mut w.depth3d else { return };
    if s.strafe.len() <= slot {
        s.strafe.resize(slot + 1, 0.0);
    }
    s.strafe[slot] = mvs_sim::math::narrow(strafe.clamp(-1.0, 1.0));
}

/// (the port's own, dev) The 3D feel test's drawing of the spawned actors: each on the turned plane, a projectile
/// off it by its depth, a minion by its own. A held item rides its holder's bones (already turned); the stage's
/// actors and the buffs' are left where the 2D plane has them.
fn turn_actors(w: &World, actors: &mut [ActorPose]) {
    use mvs_sim::actors::ActorRef;
    for a in actors {
        let d = match a.actor {
            Some(ActorRef::Projectile(pr)) => mvs_sim::world::depth3d::shot_depth(w, pr).unwrap_or(0.0),
            Some(ActorRef::Fighter(f)) => w.fighters.get(f).map_or(0.0, |fi| fi.body.d),
            Some(ActorRef::Item(i)) if w.actors.items.get(i).is_some_and(|it| it.held) => continue,
            Some(ActorRef::Stage(_) | ActorRef::Buff(_)) | None => continue,
            Some(_) => 0.0,
        };
        let Some(t) = mvs_view::depth_view::plane_turn(w, d) else { return };
        for m in &mut a.meshes {
            t.rows(&mut m.to_world);
        }
    }
}

/// The match's own parts drawn by the UI crate (the shared ones are the shell's).
struct MatchUi {
    hud: Hud,
    hud_fonts: Fonts,
    /// The scenery's world-space widgets (the Court's scoreboard), painted with the HUD's fonts.
    widgets: WorldWidgets,
}

/// What `MatchLoop::load_world` gives: the World, the replay when the match is one, the seed, the parts a loader
/// thread built.
struct Loaded {
    world: World,
    replay: Option<Replay>,
    seed: i32,
    ready: Option<(ViewPoser, Box<crate::prepare::Parts>)>,
}

/// A trace's inputs driving the loop and the frames it writes.
struct Replay {
    trace: Trace,
    book: Book,
    next: usize,
    /// `--trace-out`: the file the match's own frames are written to at the leave, and its writer.
    out: Option<(PathBuf, TraceWriter)>,
}

/// Where a match's ticks come from.
enum Ticks {
    /// The devices and the bots, one World step a 60 Hz tick.
    Local,
    /// A trace's inputs driving every player.
    Replay(Box<Replay>),
    /// An online session: a frame steps the World as its rollback needs (back to the confirmed line, several ticks
    /// again, the predicted ones) and the views present once.
    Online(Box<crate::online::Online>),
    /// (the port's own) A replay file's inputs driving the match, its hashes checking it (`--play-replay`).
    File(Box<crate::replay::play::Playback>),
}

/// Where the match is between its load and its end.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Playing,
    /// (the port's own) The KO cam's re-run, after Travel and before the results (`crate::highlight`).
    Highlight,
    Over,
}

/// (the port's own) Which highlight a re-run shows.
#[derive(Clone, Debug, PartialEq)]
enum Shown {
    KoCam,
    /// The play of the match, with its card.
    Play(Box<mvs_ui::hud::highlight::PlayCard>),
}

impl Shown {
    /// Its name in the `mvs:` lines.
    fn what(&self) -> &'static str {
        match self {
            Shown::KoCam => "ko cam",
            Shown::Play { .. } => "play of the match",
        }
    }
}

/// (the port's own) The KO cam or the play of the match under way: the re-run on the loop's World and bots, the
/// live ones set aside.
struct Highlight {
    shown: Shown,
    playback: crate::replay::play::Playback,
    director: mvs_view::director::Director,
    /// The ticks stepped at the key step's end (the winning ring-out's, the moment's last hit's) and at the
    /// re-run's end.
    ko: u32,
    end: u32,
    live_world: World,
    live_bots: Vec<Option<BtBot>>,
    /// The match's real clock at its start, and at its fade out's (the end, or a skip).
    began: f64,
    out: Option<f64>,
    /// Each pad's buttons as the last frame saw them (a skip is a button that goes down).
    pads: Vec<Option<u32>>,
    /// `--ko-cam-shot`'s (`--play-shot`'s) picture is still to be taken.
    shot: bool,
}

/// What the Lab's frame leaves for the loop.
enum LabStep {
    Stay,
    Leave,
    Restart(Box<LabCarry>),
}

/// A Lab restart's match loading on the loader (`crate::prepare`).
struct LabNext {
    config: LabConfig,
    rolled: LabRoll,
    map_load: bool,
    pending: Pending,
    /// The control asked for the restart: the match ends into it once the load is ready.
    asked: bool,
}

/// A match from its load to its results.
pub struct MatchLoop {
    world: World,
    /// The stage key the renderer draws (the World's own: its scenery reads the World while they agree).
    stage_key: String,
    poser: ViewPoser,
    cam: MatchCamera,
    fx: Fx,
    rumble: MatchRumble,
    ui: Option<Box<MatchUi>>,
    ticks: Ticks,
    /// What the match is (its end's way back).
    kind: MatchKind,
    usernames: Vec<String>,
    real_pace: bool,
    /// A scripted run plays the match: one tick a frame, as the script's stepped clock (script.rs).
    scripted: bool,
    /// (the port's own, dev) `--swim-test`'s script of the players' inputs.
    swim_test: Option<crate::swim_test::SwimTest>,
    throttle: f64,
    results_shot: Option<f64>,
    shots: Vec<u32>,
    out: PathBuf,
    /// The local player.
    me: usize,
    /// The program's bindings' revision the devices and the HUD's input labels read (`follow_bindings`).
    bindings_seen: u64,
    /// Each player's "Attached UI v3 Bottom" / "Top" RelativeLocation.Z.
    ui_z: Vec<(f64, f64)>,
    acc: f64,
    hud_time: f64,
    /// The match's real clock, s (from the first drawn frame).
    real: f64,
    started: bool,
    load_start: Instant,
    /// The load's steps (`mvs: load`).
    pub load_laps: crate::perf::LoadLaps,
    fade_start: Option<f64>,
    phase: Phase,
    /// Travel came with the UI up: the match ends in the results screen.
    to_results: bool,
    inputs: Vec<InputState>,
    /// Each player's bot controller (None: a human's slot); empty in a replay, whose trace drives every player.
    bots: Vec<Option<BtBot>>,
    /// The EBotBehavior each Lab bot's controller was made of (0 none): a slot's new behaviour in the Lab's config
    /// makes it a new controller at the next Spawn All Players (`lab_reset`).
    lab_bot_behaviors: Vec<u8>,
    fighters: Vec<FighterPose>,
    actors: Vec<ActorPose>,
    /// The frame's ticks' events.
    events: Vec<Event>,
    /// The match's glue to the shell's sound engine (None with `--no-audio`).
    match_audio: Option<MatchAudio>,
    /// The glue's calls not yet handed to the sound engine.
    calls: Vec<Line>,
    /// The pause menu over a match that has one (Custom, Local Play).
    pause: Option<PauseHost>,
    /// A spectator's match (`me` past the players: no fighter, no input): its leave label's screen, when the UI runs.
    spectator: Option<SpectatorHost>,
    /// The match is a spectator's, and its GameEnd came (the leave label goes).
    spectating: bool,
    spectator_over: bool,
    /// The Lab's menu and control (a Lab match).
    lab: Option<LabHost>,
    /// (the port's own) The stage select's live backdrop over the Lab's paused menu (made at its first frame).
    lab_backdrop: Option<crate::lab_backdrop::LabBackdrop>,
    /// A spawn the control ended that changes the roster or the map: the match ends with it.
    lab_effect: Option<LabEffect>,
    /// TrainGameMode Destroy All Players, run at the next tick (its events are the tick's).
    abduct_pending: bool,
    /// The Lab's next match loading on the loader: ahead of its restart, or asked for and waited on.
    lab_next: Option<LabNext>,
    /// Live `.tune.json` watcher for custom characters in The Lab (`(custom_keys, last_stamp, last_check)`).
    lab_tune: Option<(Vec<String>, u64, Instant)>,
    /// The level goes on into a Lab restart: its ambience stays.
    keep_level: bool,
    /// The pause menu's elements of the frame, drawn over the match's UI with the menus' fonts.
    menu_list: ElementList,
    /// (the port's own) The match's text chat: an online match's from its go, a local online lobby match's from its
    /// first frame; None in every other match.
    chat: Option<MatchChat>,
    /// Enter was held at the last frame (a key repeat opens no box).
    chat_enter: bool,
    /// (the port's own, dev) The free camera's keys are on (F8): the keyboard drives it, not the fighter.
    free_keys: bool,
    /// The pointer as the free camera last saw it.
    free_ptr: Option<(f32, f32)>,
    /// The tick an input script's `win` ends the match at (120 ticks stepped, then the harness's
    /// podium: HandleWinLoss for team 0, the match run on to its end).
    win_at: Option<i32>,
    /// A tutorial match's widgets over it and its program side; None in any other match.
    tutorial: Option<TutorialHost>,
    /// (the port's own) A Waves run's end beat; None in any other match and in a replay.
    waves_end: Option<EndBeat>,
    /// (the port's own) A Gauntlet run's screens held over the World (the draft, the shop's stand-in, the end text);
    /// None in any other match and in a replay.
    gauntlet: Option<crate::gauntlet::Host>,
    /// The screen held now: while it is not None the World is not stepped.
    gauntlet_screen: crate::gauntlet::Screen,
    /// Play Again chosen on the end text: the next run, which `over` hands to the program.
    gauntlet_next: Option<Box<MatchStart>>,
    /// (the port's own) The weather's look the match draws (None: the stage as the build draws it).
    weather: Option<crate::weather::MatchWeather>,
    /// (the port's own) The match's replay being recorded; None in a match never recorded.
    recorder: Option<crate::replay::record::Recorder>,
    /// (the port's own) A replay's controls and bar, while a replay file plays with the UI up; None in any other match.
    controls: Option<crate::replay::controls::Controls>,
    /// (the port's own) A replay's seek ended what was shown: it is made again once the seek lands and the seeks
    /// have settled (`reshow`).
    reshow: bool,
    /// (the port's own) The ms the seek under way has stepped so far.
    seek_ms: f64,
    /// (the port's own) Where the last drawn frame's UI list holds a replay's bar: a seek's held frames draw the bar
    /// anew in its place.
    held_bar: std::ops::Range<usize>,
    /// (the port's own) The real time (s) since a replay's control last asked for a seek: what was shown is made
    /// again once it reaches SEEK_SETTLE.
    seek_quiet: f64,
    /// (the port's own) The highlights' kept states, while the match runs with one on; None: off, or taken at Travel.
    keep: Option<Box<crate::highlight::keep::Keep>>,
    /// (the port's own) The highlights the match shows at its end.
    shown: mvs_protocol::online::Highlights,
    /// (the port's own) The play of the match, made ready while the KO cam plays: shown after it.
    next_highlight: Option<Box<(crate::highlight::show::Rerun, Shown)>>,
    /// (the port's own) Travel came (the match's own end, not a leave).
    travelled: bool,
    /// (the port's own) The KO cam or the play of the match under way (`Phase::Highlight`).
    highlight: Option<Box<Highlight>>,
    /// (the port's own, dev) `--ko-cam-shot`: the re-run's tick (from the ring-out's) whose frame is written as
    /// `<out>/ko-cam.png`, the run then left; `--play-shot` the play of the match's (from its last hit's), as
    /// `<out>/play.png`.
    ko_cam_shot: Option<i32>,
    play_shot: Option<i32>,
}

impl std::fmt::Debug for MatchLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MatchLoop").field("tick", &self.world.flow.tick).field("phase", &self.phase).finish()
    }
}

/// What a match's HUD set-up reads besides its World, taken from the shell (a loader thread's job takes a copy).
#[derive(Clone, Debug)]
pub(crate) struct HudInputs {
    pub lab: bool,
    pub arcade: Option<HudArcade>,
    pub ui: mvs_settings::UiSettings,
}

/// The HUD inputs of a match of `kind` on the shell.
pub(crate) fn hud_inputs(sh: &Shell, kind: &MatchKind) -> HudInputs {
    // An arcade round's stage (AXFunctions GetArcadeInfo: the round played; GetNumArcadeLevels).
    let arcade = matches!(kind, MatchKind::Arcade)
        .then(|| sh.session.arcade.info())
        .flatten()
        .map(|r| HudArcade { round: r.round, levels: mvs_ui::menu::arcade::num_arcade_levels(r.difficulty) });
    HudInputs { lab: matches!(kind, MatchKind::Lab { .. }), arcade, ui: sh.settings.ui.clone() }
}

/// A HUD a loader thread made, with the set-up it was made for (`MatchLoop::ui_parts` takes it when the match's is
/// the same).
pub struct HudMade {
    pub bundle: mvs_ui::bundle::Bundle,
    pub setup: HudSetup,
    pub hud: Hud,
    /// The bundle's pictures and UI materials the loader warmed for the match's fighters (None: not warmed there).
    pub warmed: Option<mvs_ui::element::HudWarmed>,
}

/// The match's HUD set-up.
pub(crate) fn hud_setup(inputs: &HudInputs, world: &World, me: usize, online: bool, usernames: &[String]) -> HudSetup {
    let setup = &world.setup;
    let arcade = inputs.arcade;
    if crate::waves::is_waves(world) {
        return crate::waves::hud_setup(world, me, usernames, &inputs.ui);
    }
    if crate::gauntlet::is_gauntlet(world) {
        return crate::gauntlet::hud_setup(world, me, usernames, &inputs.ui);
    }
    // A mode's match has no fighters at the start: its HUD players are the set-up's, the
    // pawns bound to their slots later.
    if setup.mode.is_some() {
        let players = setup
            .players
            .iter()
            .enumerate()
            .map(|(i, p)| HudPlayer {
                team: p.team.unwrap_or(0),
                bot: p.bot,
                username: usernames.get(i).cloned().unwrap_or_default(),
                character: p.character.clone(),
            })
            .collect();
        return HudSetup {
            mode: 5,
            me,
            players,
            #[allow(clippy::cast_possible_truncation)]
            max_score: setup.rules.map_or(-1, |r| r.knockouts_to_win as i32),
            stocks: setup.rules.is_some_and(|r| r.stocks),
            local_play: setup.local_play,
            online,
            arcade,
            ui: inputs.ui.clone(),
            wheel: crate::wheel::hud_pool(setup),
        };
    }
    let players = world
        .players
        .iter()
        .enumerate()
        .map(|(i, &f)| {
            let fi = world.fighter(f);
            let p = setup.players.get(i);
            HudPlayer {
                team: u8::try_from(fi.team.team).unwrap_or(0),
                bot: p.is_some_and(|p| p.bot),
                // (a dev match's: '', no accounts give them; the Lab's own player: '')
                username: if inputs.lab && i == me {
                    String::new()
                } else {
                    usernames.get(i).cloned().unwrap_or_default()
                },
                character: Some(world.names.str(fi.ch).to_owned()),
            }
        })
        .collect();
    HudSetup {
        // UI context mode: 1 1v1, 2 2v2, 3 free for all, 4 the Lab (no versus card, no score), 5 a
        // tutorial (TutorialGameMode SetUIContextMode(5) @61 / @5356).
        mode: if inputs.lab {
            4
        } else if matches!(setup.mode, Some(mvs_sim::setup::MatchMode::Tutorial { .. })) {
            5
        } else {
            setup.team_style as u8 + 1
        },
        me,
        players,
        #[allow(clippy::cast_possible_truncation)]
        max_score: if inputs.lab { -1 } else { setup.rules.map_or(-1, |r| r.knockouts_to_win as i32) },
        stocks: setup.rules.is_some_and(|r| r.stocks),
        local_play: setup.local_play,
        online,
        arcade,
        ui: inputs.ui.clone(),
        wheel: crate::wheel::hud_pool(setup),
    }
}

/// The UI preferences the match's views read at its start: the team skins, the outline gate, and the
/// colour bindings of the HUD palette and ColorMe).
pub(crate) fn view_prefs(u: &mvs_settings::UiSettings) -> mvs_view::skins::ViewPrefs {
    mvs_view::skins::ViewPrefs {
        team_skins: u.world_use_team_colored_skins,
        outlines: mvs_view::skins::OutlinePrefs {
            ally: u.world_show_ally_outlines,
            enemy: u.world_show_enemy_outlines,
            me: u.world_show_my_outline,
        },
        colors: mvs_ui::menu::prefs::color_rows(u).map(str::to_owned),
    }
}

/// An Expert bot's decisions put on the program's Expert workers: made at the first Expert bot, sized to the PC
/// (`Workers::for_this_pc`; none on one core, where they run inline) and kept for the program's life. The bot gives
/// the same inputs either way; the frame's thread only waits where a decision is due and its worker is not done.
fn with_workers(bot: &mut BtBot) {
    static WORKERS: std::sync::OnceLock<Option<Arc<Workers>>> = std::sync::OnceLock::new();
    if bot.expert.is_some() {
        bot.set_workers(WORKERS.get_or_init(|| Workers::for_this_pc().map(Arc::new)).as_ref());
    }
}

/// The keyboard's held keys and presses let go (the chat box's keys reach no match input): each
/// keyboard device reset as at a match's start.
// Deviation: a device of the keyboard and the main pad (kbm+pad0) loses its pad's presses of the frame as well.
fn release_keyboard(devices: &mut Devices) {
    let slots: Vec<usize> = devices.slots().collect();
    for i in slots {
        if let Some(d) = devices.device(i)
            && matches!(d.kind, DeviceKind::Kbm | DeviceKind::KbmPad0)
        {
            d.reset();
        }
    }
}

/// "Attached UI v3 Bottom" / "Top"_GEN_VARIABLE's RelativeLocation.Z: the pawn's own component, else BaseFighter's.
fn widget_z(data: &GameData, key: &str, which: &str) -> f64 {
    let name = format!("Attached UI v3 {which}_GEN_VARIABLE");
    let Some(c) = data.chars.get(key) else { return 0.0 };
    let comps = &c.fighter.components;
    let z = |m: &mvs_data::fighter::Component| m.p.as_obj()?.get("RelativeLocation")?.as_obj()?.get("Z")?.as_f64();
    comps.pawn.get(&name).and_then(z).or_else(|| comps.base.get(&name).and_then(z)).unwrap_or(0.0)
}

/// The top widget's relative Z while a Polymorph is on fighter `f`, `None`
/// with none. Buff_PolymorphParent BeginPlay step 7 (PP@4156-4454) BPI_SetUIRelativeLocationTop(UITopOffset /
/// Mesh.RelativeScale3D / CapsuleComponent.RelativeScale3D) on the victim; EndPlay puts the saved one back (PP@460).
/// UITopOffset.Z over the pawn mesh's origin in world units, as the relative Z `anchor` takes on the
/// victim's own view (its mesh Z and scale, the capsule's Z scale on the mesh offset).
fn polymorph_top(w: &World, f: mvs_sim::fighter::FighterId, p: &HudPoint) -> Option<f64> {
    let fi = w.fighter(f);
    let poly = fi.shapes.polymorph.as_ref()?;
    let d = mvs_sim::fighter::common::buff_def(w, mvs_sim::actors::ActorRef::Fighter(f), poly.cls);
    let off = d.and_then(|d| d.get("UITopOffset")?.as_obj()?.get("Z")?.as_f64()).unwrap_or(0.0);
    let zs = f64::from(fi.body.actor_scale.map_or(fi.body.size_scale, |a| a[1]));
    Some((p.mesh_z * (zs - 1.0) + off) / p.mesh_scale)
}

/// The local player only watches the match: `me` is past the set-up's players (the HUD's and the colours' test). Not
/// the World's fighters: a mode's World (Tutorial, Waves) starts with none and spawns its own.
fn watches(me: usize, w: &World) -> bool {
    me >= w.setup.players.len()
}

/// What the input labels of player index `p` read: the binding set of its
/// device (the keyboard's set 0) and its LastInteractionType; a player index with no device the set of its own index
/// and type 0.
fn label_input(devices: &Devices, bindings: &Bindings, p: usize, me: usize, local_play: bool) -> LabelInput {
    let d = devices.label_device(p, me, local_play);
    let set = d.map_or(p, |d| if d.kind == DeviceKind::Kbm { 0 } else { d.set });
    LabelInput {
        kind: d.map_or(0, |d| d.last_interaction),
        slots: LABEL_ACTIONS.map(|a| Slots::break_apart(bindings.action_mapping(a, set))),
    }
}

/// The match's EndOfGameData (Init New EOG UI's, from AddPlayerPodiumData per player); `peers`
/// each slot's online id (match.go's, for the podium's toasts; '' past its end).
fn end_of_game(w: &World, me: usize, usernames: &[String], peers: &[String]) -> EndOfGame {
    let players = podium_data(w);
    let info = (0..players.len())
        .map(|i| {
            let p = w.setup.players.get(i);
            EogPlayer {
                character: w.players.get(i).map_or_else(String::new, |&f| w.names.str(w.fighter(f).ch).to_owned()),
                skin: p.and_then(|p| p.skin.clone()).unwrap_or_default(),
                banner: p.and_then(|p| p.banner.clone()),
                id: peers.get(i).cloned().unwrap_or_default(),
                bot: p.is_some_and(|p| p.bot),
                local_name: None,
            }
        })
        .collect();
    EndOfGame {
        team_style: w.setup.team_style as u8,
        local_play: w.setup.local_play,
        stocks: w.setup.rules.is_some_and(|r| r.stocks),
        me,
        spectator: me >= w.setup.players.len(),
        // (a command-line match has no names: your own record takes the dev harness's name)
        names: (0..players.len())
            .map(|i| match usernames.get(i) {
                Some(n) => n.clone(),
                None if i == me => mvs_ui::menu::custom_text::LOCAL_PLAYER_NAME.to_owned(),
                None => String::new(),
            })
            .collect(),
        info,
        arcade: None,
        players,
    }
}

/// A HUD anchor: the fighter's point with the widget component's Z (mesh scale applied) and the
/// playerIndex depth offset, projected and rounded to whole pixels (SWorldWidgetScreenLayer's Tick 142617ff0
/// RoundToInt); its distance to the view origin in cm as a float32 (the slot's ZOrder is its negative).
pub fn anchor(cam: &Camera, size: [u32; 2], p: &HudPoint, z: f64) -> Anchor {
    let ue = [p.d, -p.x, p.y + p.mesh_z + z * p.mesh_scale];
    let rel = [ue[0] - cam.origin[0], ue[1] - cam.origin[1], ue[2] - cam.origin[2]];
    let dist = (rel[0] * rel[0] + rel[1] * rel[1] + rel[2] * rel[2]).sqrt() as f32;
    let row = |v: [f64; 4], m: &mvs_view::M4| {
        let mut o = [0.0; 4];
        for (j, oj) in o.iter_mut().enumerate() {
            *oj = v[0] * m[0][j] + v[1] * m[1][j] + v[2] * m[2][j] + v[3] * m[3][j];
        }
        o
    };
    let view = row([rel[0], rel[1], rel[2], 1.0], &cam.translated_world_to_view);
    let clip = row(view, &cam.view_to_clip);
    let (nx, ny) = (clip[0] / clip[3], clip[1] / clip[3]);
    let [w, h] = size.map(f64::from);
    Anchor { x: (((nx + 1.0) / 2.0) * w + 0.5).floor() as i32, y: (((1.0 - ny) / 2.0) * h + 0.5).floor() as i32, dist }
}

/// The stage a MapData opens: its first level's stage by the menu bundle's table.
/// `default` where the menu data has no such map or the build has no stage of its level (it warns once and
/// opens its default stage), or no menu is loaded (`--no-ui`).
pub(crate) fn stage_of_map(sh: &Shell, map: &str, default: String) -> String {
    let Some(ui) = &sh.ui else { return default };
    match map_stage(&ui.menu, map) {
        Ok(k) => k,
        Err(why) => {
            eprintln!("mvs: map {map}: {why}, the default stage opens");
            default
        }
    }
}

/// The stage a MapData opens on the menu bundle `menu` (`stage_of_map`'s rule, with no warning); Err says why there
/// is none.
pub(crate) fn map_stage(menu: &mvs_ui::bundle::Bundle, map: &str) -> std::result::Result<String, String> {
    let Some(data) = menu.menu.as_ref().and_then(|m| m.maps.get(map)) else {
        return Err("not in the menu data".to_owned());
    };
    let level = data.levels.first().map_or("", String::as_str);
    menu.stage_of_level(level).map(str::to_owned).ok_or_else(|| format!("level {level} is no stage of the build"))
}

/// (the port's own) The stage key a menu's match on `map` (else the trace stage) loads, its weather pick's key.
pub(crate) fn start_stage_key(menu: &mvs_ui::bundle::Bundle, map: Option<&str>) -> String {
    let stage = map.and_then(|m| map_stage(menu, m).ok()).unwrap_or_else(|| mvs_sim_trace::TRACE_STAGE.to_owned());
    mvs_render::stage::stage_key(&stage)
}
/// The match's World (and its replay or the parts a loader thread prepared): its own function, so the debug
/// build's frame of `new` does not hold a copy of each of these large values.
#[allow(clippy::too_many_arguments)]
fn load_world(
    sh: &Shell,
    kind: &MatchKind,
    o: &MatchOptions,
    stage: &mut String,
    map: Option<&str>,
    setup: &MatchSetup,
    seed: i32,
    me: usize,
    playing_online: bool,
    prefs: &mvs_view::skins::ViewPrefs,
    level_kept: bool,
    prepared: Option<Box<Prepared>>,
    layout: Option<&mvs_stage::Layout>,
    laps: &mut crate::perf::LoadLaps,
) -> Result<Loaded> {
    let store = sh.store().ok_or_else(|| Error::Match(NO_STORE.into()))?;
    match kind {
        MatchKind::Replay { name } => {
            let path = mvs_sim_trace::run::default_traces().join(format!("{name}.trace"));
            let mut trace = Trace::read(&path).map_err(|e| Error::Match(format!("{}: {e}", path.display())))?;
            mvs_sim_trace::drawn_with_cast(&mut trace.header.setup);
            // (the trace's own stage: world_for loads the header's, so the picture draws it too)
            *stage = trace.header.stage.clone().unwrap_or_else(|| mvs_sim_trace::TRACE_STAGE.to_owned());
            let (w, book) = mvs_sim_trace::world_for(&trace.header, store).map_err(Error::Match)?;
            #[allow(clippy::cast_possible_truncation)]
            let seed = trace.header.world_seed as i32;
            Ok(Loaded {
                world: w,
                replay: Some(Replay {
                    trace,
                    book,
                    next: 0,
                    out: o.trace_out.clone().map(|p| (p, TraceWriter::new())),
                }),
                seed,
                ready: None,
            })
        }
        _ => {
            if let Some(m) = map {
                *stage = stage_of_map(sh, m, std::mem::take(stage));
            }
            // The parts a loader thread built for this match (`crate::prepare`), when they are this start's.
            let key = PrepKey {
                setup: setup.clone(),
                seed,
                stage: stage.clone(),
                me,
                online: playing_online,
                prefs: prefs.clone(),
                level_kept,
            };
            match prepared {
                Some(p) if p.key == key => {
                    let Prepared { world, poser, parts, laps: steps, .. } = *p;
                    let steps: Vec<String> = steps.iter().map(|(n, ms)| format!("{n} {ms:.0}")).collect();
                    laps.notes.push(format!("off the frame: {}", steps.join(", ")));
                    Ok(Loaded { world, replay: None, seed, ready: Some((poser, Box::new(parts))) })
                }
                other => {
                    if other.is_some() {
                        eprintln!("mvs: the match prepared off the frame was for another start: loaded here");
                    }
                    let keys = mvs_sim_trace::keys_of(setup);
                    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                    let mut data = GameData::load(store, &refs, stage)?;
                    if let Some(l) = layout {
                        // (the port's own) a custom stage's play shapes over its base's, from the beta's own meshes:
                        // a mod's mesh draws but never moves a floor (the store's base, with no mod layer)
                        let what = |e: String| Error::Match(format!("the layout {}: {e}", l.key));
                        let b = PieceBounds::read(&store.base(), l).map_err(|e| what(e.to_string()))?;
                        mvs_stage::apply(&mut data, l, &|p| b.get(l, p)).map_err(|e| what(e.to_string()))?;
                    }
                    laps.lap("data");
                    let w = World::new(Arc::new(data), seed, setup)
                        .map_err(|e| Error::Match(format!("the bind: {e:?}")))?;
                    Ok(Loaded { world: w, replay: None, seed, ready: None })
                }
            }
        }
    }
}

impl MatchLoop {
    /// The match loaded on the shell: its World, the stage on the renderer, the views, the camera, the effects, the
    /// match's sound, the humans' devices, the HUD.
    pub fn new(sh: &mut Shell, start: MatchStart, o: &MatchOptions) -> Result<MatchLoop> {
        // (the custom maps' picture maker does not run beside a match: the menus start it again)
        sh.map_pictures.pause();
        let load_start = Instant::now();
        let mut laps = crate::perf::LoadLaps::new();
        let MatchStart {
            mut setup,
            mut kind,
            seed,
            mut stage,
            map,
            me,
            usernames,
            humans,
            mut prepared,
            lab_ahead,
            layout,
            weather,
            highlights,
        } = start;
        // (the port's own) a shipped custom map plays its layout; a custom stage's match is loaded here, its parts
        // with the layout (`--stage-layout`'s, which no replay holds)
        let own_layout = layout.is_some();
        let layout = layout.or_else(|| map.as_deref().and_then(mvs_stage::layout_of_map).map(Arc::new));
        if layout.is_some() {
            prepared = None;
        }
        // (the port's own, dev) `--wheel`: the rule added to the set-up the menus made; parts prepared off the frame
        // were built for the set-up without it.
        if let Some(rule) = &sh.wheel
            && crate::wheel::switched(&kind)
            && setup.wheel.is_none()
        {
            setup.wheel = Some(rule.clone());
            eprintln!("mvs: --wheel: {} mutators, {} second windows", rule.pool.len(), rule.seconds);
            prepared = None;
        }
        // (a match prepared off the frame began its load at its job: `PrepareJob::of`)
        if prepared.is_none() {
            sh.begin_load();
        }
        let size = sh.swap.size;
        let kept_level = sh.kept_level.take();
        // (a Lab fighter change keeps the level: its scenery and the particle player with the level's systems go on)
        let kept =
            kept_level.filter(|_| sh.scenery_open && matches!(&kind, MatchKind::Lab { carry: Some(c) } if !c.map_load));
        let level_kept = kept.is_some();
        // (PlayingOnline: a relay match)
        let playing_online = matches!(kind, MatchKind::Online { .. });
        let prefs = view_prefs(&sh.settings.ui);
        let store = sh.store().ok_or_else(|| Error::Match(NO_STORE.into()))?;
        let Loaded { mut world, replay, seed, ready } = load_world(
            sh,
            &kind,
            o,
            &mut stage,
            map.as_deref(),
            &setup,
            seed,
            me,
            playing_online,
            &prefs,
            level_kept,
            prepared,
            layout.as_deref(),
            &mut laps,
        )?;
        laps.lap("world");
        // (the port's own) the weather's look on the stage as loaded (`--weather` over the start's pick; a custom
        // map's own time and sky for a Default part)
        let map_own = layout
            .as_ref()
            .map_or_else(Default::default, |l| mvs_ui::menu::weather::map_own(l.time.as_deref(), l.sky.as_deref()));
        let weather_pick = weather;
        let mut weather = crate::weather::MatchWeather::resolve(
            mvs_ui::menu::weather::with_map_default(sh.weather.unwrap_or(weather), map_own),
            &mvs_render::stage::stage_key(&stage),
            seed,
            sh.rave_tier,
        );
        // (the port's own, dev) `--test-3d`: a local match's fight plane turns and its fighters strafe
        if sh.test_3d && !playing_online && replay.is_none() && !matches!(kind, MatchKind::Playback { .. }) {
            mvs_sim::world::depth3d::enable(&mut world);
        }
        let (poser, mut parts) = match ready {
            Some((poser, parts)) => (poser, Some(parts)),
            None => (ViewPoser::new_local(store, &world, me, playing_online, &prefs)?, None),
        };
        laps.lap("poser");
        let mut cam = MatchCamera::new(&world, f64::from(size[0]) / f64::from(size[1]));
        // (a prepared match's effects are made, their level begun: `PrepareJob::run`)
        let made_fx = parts.as_mut().and_then(|p| p.fx.take());
        let fx_made = made_fx.is_some();
        #[allow(clippy::cast_sign_loss)]
        let mut fx = match (kept, made_fx) {
            (Some(k), _) => Fx::resume_level(store, seed as u32, k)?,
            (None, Some(f)) => f,
            (None, None) => Fx::new(store, seed as u32)?,
        };
        if !fx_made {
            fx.set_local(me, playing_online);
            fx.team_skins = sh.settings.ui.world_use_team_colored_skins;
        }
        fx.snowy = layout.as_ref().is_some_and(|l| l.snowy);
        laps.lap("fx");
        // The level's Emitter actors on the particle player, before the first step.
        if !level_kept && !fx_made {
            match &layout {
                // (a custom stage: the base's emitters but the hidden ones, the surfaces of the composed data)
                Some(l) => {
                    let mut emitters = level_emitters(store, &stage)?;
                    emitters.retain(|e| !l.hide.contains(&e.name));
                    fx.begin_level(&emitters, stage_surfaces(&world.data.stage))?;
                }
                None => fx.begin_level(&level_emitters(store, &stage)?, level_surfaces(store, &stage)?)?,
            }
            laps.lap("level");
        }
        // The Lab's menu: a restart's takes over the one before it, with its camera and music (the new map's begin anew).
        // (the program's bindings, the one set every menu's Controls screen edits; a run with no UI has no menu:
        // LoadInputBindings on the World's defaults)
        let bindings = match &sh.ui {
            Some(u) => u.bindings.clone(),
            None => Bindings::load(world.data.input_defaults(), sh.settings.input.bindings.as_ref()),
        };
        let mut online = match &mut kind {
            MatchKind::Online { net } => net.take(),
            _ => None,
        };
        let playback = match &mut kind {
            MatchKind::Playback { file } => file.take(),
            _ => None,
        };
        // (a trace or a replay file drives every player: no device, no menu over the match)
        let driven = replay.is_some() || playback.is_some();
        if let Some(o) = &mut online {
            o.set_stage_key(&world.data.stage_key);
        }
        let carry = match &mut kind {
            MatchKind::Lab { carry } => carry.take().map(|b| *b),
            _ => None,
        };
        // The match the level's actors read: this machine's player, GetAllPlayers'
        // order and the seed of what the authority draws for every peer, set for every match, a kept level's too
        // Unverified: GetAllPlayers (PlayerDataManager, native) is taken in the players' slot order (the Lab's config
        // slots, a lobby's players).
        // Deviation: the seed the level's blocks draw from is the World's, where an offline page draws one at random.
        let matched = {
            let n = world.players.len();
            let slot_of = carry.as_ref().map_or_else(|| (0..n).collect(), |c| crate::lab_setup::lab_slots(&c.config));
            let mut players: Vec<usize> = (0..n).collect();
            players.sort_by_key(|&i| slot_of.get(i).copied().unwrap_or(usize::MAX));
            #[allow(clippy::cast_sign_loss)]
            SceneryMatch { me, players, seed: seed as u32 }
        };
        let (bots, lab_bot_behaviors) = if replay.is_some() {
            (Vec::new(), Vec::new())
        } else {
            Self::bots_of(&mut world, carry.as_ref(), matches!(kind, MatchKind::Lab { .. }))
        };
        let (lab, taken) = if matches!(kind, MatchKind::Lab { .. }) && replay.is_none() && sh.ui.is_some() {
            let name = usernames.first().cloned().unwrap_or_else(|| "Player".to_owned());
            let same = world.flow.same_attack_penalty;
            let (h, t) = LabHost::new(sh, &world.setup, &name, carry, lab_ahead, same)?;
            // A restart's new World starts with the penalty on and no instant cooldowns: the kept config's flags
            // are put back (the config the switches show).
            crate::match_lab::config_to_world(&mut world, h.config());
            (Some(h), t)
        } else {
            (None, Taken::default())
        };
        laps.lap("lab");
        if let Some(c) = taken.camera {
            cam = c;
            cam.rig.resize(f64::from(size[0]) / f64::from(size[1]));
        }
        cam.free = sh.free_cam.map(|[y, p, z]| mvs_view::free_cam::FreeCam::new(y, p, z));
        let hud_bundle = parts.as_mut().and_then(|p| p.hud.take());
        let ui_parts = match &sh.ui {
            Some(s) => Some(Self::ui_parts(sh, s, &world, me, playing_online, &usernames, &kind, hud_bundle)?),
            None => None,
        };
        laps.lap("hud");
        let renderer = sh.renderer.as_mut().ok_or_else(|| Error::Match(NO_STORE.into()))?;
        if !level_kept {
            // (a scenery the last match left open, one that left no finish, ends before the stage changes)
            if std::mem::take(&mut sh.scenery_open) {
                renderer.scenery_end(None);
            }
            match parts.as_mut().and_then(|p| p.stage.take()) {
                Some(p) => renderer.set_stage_prepared(p)?,
                None => renderer.set_stage_with(&stage, layout.as_deref())?,
            }
            // The scenery's begin, after the level's emitters spawn:
            // the match, the camera's centre before its first tick.
            renderer.scenery_begin(Some(&mut fx.player), Some(&matched), Some(cam.rig.center));
            sh.scenery_open = true;
        } else {
            renderer.scenery_set_match(Some(&matched));
        }
        // The warm-up (the characters' mesh and actor warm-up, one empty draw): what the match may draw made
        // before its first frame, so no first spawn makes it in play.
        laps.lap("stage");
        // (the port's own Rising Lava, Wind, Black Hole and floods: their looks compiled before the match, not as they
        // start)
        {
            use mvs_sim::world::own_rules::Rule;
            if may_have(&world, Rule::LavaFloor) {
                renderer.load_lava()?;
            }
            if may_have(&world, Rule::Wind) {
                renderer.load_wind()?;
            }
            if may_have(&world, Rule::BlackHole) {
                renderer.load_hole()?;
            }
            if may_have(&world, Rule::Flood) {
                renderer.load_flood(mvs_render::flood::FloodStyle::Tropical)?;
            }
            if may_have(&world, Rule::StormFlood) {
                renderer.load_flood(mvs_render::flood::FloodStyle::Storm)?;
            }
            if let Some(sea) = &world.data.stage.sea {
                renderer.load_flood(mvs_render::flood::FloodStyle::of_sea(sea))?;
            }
            if world.data.stage.winter.is_some() {
                renderer.load_winter()?;
            }
            // (the port's own weather: with the player's switch off it loads when the switch is turned on)
            if let Some(w) = &mut weather
                && sh.settings.weather.effects
            {
                w.load(renderer);
            }
        }
        match parts.as_mut().and_then(|p| p.warm.take()) {
            Some((lists, made)) => {
                // (a level that goes on: the lists of the player it resumed, which the job's could not read)
                let lists = if level_kept { WarmLists::of(&world, &poser, &mut fx) } else { lists };
                laps.notes.push(format!("warmed off the frame in {:.0} ms", made.ms));
                renderer.install_warm(&lists, made)?;
            }
            None => {
                renderer.prewarm_match(&world, &poser, &mut fx)?;
            }
        }
        laps.lap("warm");
        // The match's sound: its scopes, the stage's ambience, the music, the scenery's sink (after the
        // scenery's begin).
        let mut calls = Vec::new();
        // (locally controlled: in a net match only this machine's player is)
        let net_me = if playing_online {
            Some(i32::try_from(me).map_err(|_| Error::Match("player index".into()))?)
        } else {
            None
        };
        // (the glue a loader thread began, when the scenery's events and the kept music it assumed hold)
        let scenery_events = renderer.scenery_sound_events();
        let begun = parts
            .as_mut()
            .and_then(|p| p.audio.take())
            .filter(|(m, _)| m.scenery_events() == scenery_events.as_slice() && taken.music.is_some() == level_kept);
        let match_audio = match (&sh.audio, begun) {
            (Some(audio), Some((mut m, begin))) => {
                if let Some(k) = &taken.music {
                    m.resume_music(k);
                }
                calls.extend(begin);
                m.attach(renderer, Some(audio.rtpc_mirror()));
                Some(m)
            }
            (Some(audio), None) => {
                // (the InitBank's index and the announcer pack a prepared match read)
                let known = parts.as_mut().and_then(|p| p.known.take().map(|k| (k, p.announcer.take())));
                let (known, announcer) = match known {
                    Some(k) => k,
                    None => {
                        // (the game state's ReceiveBeginPlay: this machine's announcer pack)
                        let pack = &sh.settings.hydra.announcer_pack.path;
                        let announcer = match mvs_data::stored_announcer_pack(renderer.assets().store(), pack) {
                            Ok(p) => Some(p),
                            Err(e) => {
                                eprintln!("mvs: the announcer pack {pack}: {e}");
                                None
                            }
                        };
                        (Index::new(audio.init().events.keys().cloned()), announcer)
                    }
                };
                let opts = BeginOpts { kept: taken.music.clone(), net_me, me, announcer, ..BeginOpts::default() };
                let rtpc = Some(audio.rtpc_mirror());
                Some(MatchAudio::begin_known(&world, renderer, known, rtpc, opts, &mut calls)?)
            }
            (None, _) => None,
        };
        // The first input (the first input, after the audio's resume): the music clock starts (the begin's)
        // and PandaGameInstance StartMusic, which a match opened without the title screen has not had yet.
        if match_audio.is_some() && taken.music.is_none() {
            let tick = u32::try_from(world.flow.tick).unwrap_or(0);
            calls.extend(sh.music.start_calls().into_iter().map(|call| Line { tick, call }));
        }
        laps.lap("audio");
        // (the scopes a loader thread prepared: the begin's scope calls install them)
        if let (Some(a), Some(p)) = (&mut sh.audio, parts.as_mut()) {
            a.offer_scopes(std::mem::take(&mut p.scopes), std::mem::take(&mut p.music));
        }
        play(&mut sh.audio, &mut calls);
        laps.lap("scopes");
        if let Some(a) = &mut sh.audio {
            laps.notes.extend(a.scope_stats.drain(..).map(|s| s.line()));
            let left = a.take_offers();
            if !left.is_empty() {
                laps.notes.push(format!("prepared scopes no call took: {}", left.join(", ")));
            }
        }
        let mut ui_parts = ui_parts;
        // (the scenery's world-space widgets: their targets and glyphs, painted once)
        if let (Some(u), Some(s)) = (&mut ui_parts, sh.ui.as_mut()) {
            u.widgets.warm(renderer, &mut s.ui, &mut u.hud_fonts)?;
        }
        // A replay's trace drives every player: no human has a device.
        let seated_pairs = humans.as_ref().map(|h| h.iter().map(|&(slot, _, set)| (slot, set)).collect::<Vec<_>>());
        // (a spectator sits no device: it plays no fighter)
        let spectating = watches(me, &world);
        let seated = humans.unwrap_or_else(|| if spectating { Vec::new() } else { vec![(me, DeviceKind::KbmPad0, 0)] });
        sh.devices.seat(bindings.clone(), if driven { &[] } else { &seated });
        let bindings_seen = bindings.revision();
        if let Some(d) = sh.devices.device(me) {
            d.reset();
        }
        // The HUD's input labels read each player index's device and bindings; a
        // replay's labels stay the keyboard form with the default keys, as the recorded tapes have them.
        if let (Some(u), Some(s), false) = (&mut ui_parts, &sh.ui, driven) {
            let lp = world.setup.local_play;
            let players = (0..world.players.len()).map(|p| label_input(&sh.devices, &bindings, p, me, lp)).collect();
            u.hud.set_label_input(&s.menu, players);
        }
        // (a tutorial's widgets, made before the pause menu's and under it)
        let tutorial = if matches!(kind, MatchKind::Tutorial) && replay.is_none() && sh.ui.is_some() {
            Some(TutorialHost::new(sh)?)
        } else {
            None
        };
        let mut pause = if has_pause_menu(&kind) && !driven && sh.ui.is_some() {
            Some(PauseHost::new(sh, &world.setup, me, seated_pairs.as_deref())?)
        } else {
            None
        };
        if let Some(p) = &mut pause {
            p.pause.tutorial = matches!(kind, MatchKind::Tutorial);
        }
        let spectator = if spectating && !driven && sh.ui.is_some() { Some(SpectatorHost::new(sh)?) } else { None };
        let waves_end = matches!(kind, MatchKind::Waves { .. }) && replay.is_none();
        let gauntlet = matches!(kind, MatchKind::Gauntlet) && replay.is_none() && !driven;
        let rumble = MatchRumble::new(&sh.devices);
        let ui_z = world
            .players
            .iter()
            .map(|&f| {
                let key = world.names.str(world.fighter(f).ch);
                (widget_z(&world.data, key, "Bottom"), widget_z(&world.data, key, "Top"))
            })
            .collect();
        // (the port's own) the match recorded: one the replay holds whole (no dev rule that writes the World between
        // ticks, no custom stage's layout)
        let recorder = match crate::replay::record::kind_of(&kind, spectating) {
            Some(rk) if !own_layout && !o.swim_test && world.depth3d.is_none() => {
                let content = sh.store().map(|s| crate::online::glue::replay_id(s.manifest())).unwrap_or_default();
                let begin = crate::replay::record::Begin {
                    kind: rk,
                    setup: setup.clone(),
                    seed,
                    stage: stage.clone(),
                    map: map.clone(),
                    weather: sh.weather.unwrap_or(weather_pick),
                    me,
                    names: usernames.clone(),
                    content,
                    data: sh.data.clone(),
                };
                crate::replay::record::Recorder::new(begin, &world)
            }
            _ => None,
        };
        // (the port's own) the KO cam and the play of the match re-run the recorder's inputs, so a match recorded
        // alone. Online the keep is the session's confirmed line's (`highlight::net`).
        let dev = mvs_protocol::online::Highlights { ko_cam: sh.ko_cam, play: sh.play_of_match };
        let shown = highlights_shown(&kind, highlights, dev);
        let kept = (shown.ko_cam || shown.play) && recorder.is_some() && replay.is_none() && playback.is_none();
        if kept && let Some(o) = &mut online {
            o.keep_on(shown.play);
        }
        // (a kept match's Expert bots keep each decision as sent, so that a save does not wait for a worker)
        let mut bots = bots;
        if kept {
            bots.iter_mut().flatten().for_each(|b| b.set_keepable(true));
        }
        let keep = (kept && online.is_none()).then(|| {
            // (`--play-shot`: bots' combos are short, so its pick takes moments of PLAY_SHOT_LEAST damage)
            let mut keep = match o.play_shot {
                Some(_) => crate::highlight::keep::Keep::with_least(PLAY_SHOT_LEAST),
                None => crate::highlight::keep::Keep::default(),
            };
            keep.play = shown.play;
            Box::new(keep)
        });
        let shots = {
            let mut s = o.shots.clone();
            s.sort_unstable();
            s
        };
        if !shots.is_empty() || replay.is_some() || o.results_shot.is_some() {
            std::fs::create_dir_all(&o.out).map_err(|e| Error::Match(format!("{}: {e}", o.out.display())))?;
        }
        laps.lap("rest");
        laps.notes.push(sh.trim_unused());
        eprintln!("mvs: load {}", laps.line());
        let lab_tune = if lab.is_some() {
            let custom_keys: Vec<String> =
                world.data.chars.iter().filter(|(_, cd)| cd.custom.is_some()).map(|(k, _)| k.clone()).collect();
            if custom_keys.is_empty() {
                None
            } else {
                let refs: Vec<&str> = custom_keys.iter().map(String::as_str).collect();
                let stamp = sh.store().map_or(0, |s| mvs_data::tune::stamp_for_chars(s, &refs));
                Some((custom_keys, stamp, Instant::now()))
            }
        } else {
            None
        };
        Ok(MatchLoop {
            stage_key: mvs_render::stage::stage_key(&stage),
            world,
            poser,
            cam,
            fx,
            rumble,
            ui: ui_parts,
            reshow: false,
            held_bar: 0..0,
            seek_ms: 0.0,
            seek_quiet: 0.0,
            keep,
            shown,
            next_highlight: None,
            travelled: false,
            highlight: None,
            ko_cam_shot: o.ko_cam_shot,
            play_shot: o.play_shot,
            controls: (playback.is_some() && sh.ui.is_some()).then(crate::replay::controls::Controls::default),
            ticks: match (replay, online, playback) {
                (Some(r), _, _) => Ticks::Replay(Box::new(r)),
                (None, Some(o), _) => Ticks::Online(o),
                (None, None, Some(f)) => Ticks::File(Box::new(crate::replay::play::Playback::new(*f))),
                (None, None, None) => Ticks::Local,
            },
            kind,
            usernames,
            real_pace: o.real_pace,
            scripted: sh.script.is_some(),
            swim_test: o.swim_test.then(crate::swim_test::SwimTest::default),
            throttle: o.throttle.max(1.0),
            results_shot: o.results_shot,
            shots,
            out: o.out.clone(),
            me,
            bindings_seen,
            ui_z,
            acc: 0.0,
            hud_time: 0.0,
            real: 0.0,
            started: false,
            load_start,
            load_laps: laps,
            fade_start: None,
            phase: Phase::Playing,
            to_results: false,
            inputs: Vec::new(),
            bots,
            lab_bot_behaviors,
            fighters: Vec::new(),
            actors: Vec::new(),
            events: Vec::new(),
            match_audio,
            calls,
            pause,
            spectator,
            spectating,
            spectator_over: false,
            lab,
            lab_backdrop: None,
            lab_effect: None,
            abduct_pending: false,
            lab_next: None,
            lab_tune,
            keep_level: false,
            menu_list: ElementList::default(),
            chat: None,
            chat_enter: false,
            free_keys: false,
            free_ptr: None,
            win_at: None,
            tutorial,
            waves_end: waves_end.then(EndBeat::default),
            gauntlet: gauntlet.then(crate::gauntlet::Host::default),
            gauntlet_screen: crate::gauntlet::Screen::None,
            gauntlet_next: None,
            weather,
            recorder,
        })
    }

    /// The skill shot indicators shown (the chars' `skillshots`): the actors' places in the
    /// drawn frame between two ticks, by actor id. `seated`: the slots with a local seated device.
    /// AimPunch and the Superman marker: a seated owner's. Rick's portal aimer: the
    /// locally controlled ones, a seated owner's only when the match is online.
    // Deviation: Rick's portal aimer is placed at its tick's position, not interpolated from the step before (the
    // render's `px`).
    fn skillshots(world: &World, seated: &[bool], online: bool, alpha: f32) -> Vec<(i32, [f64; 3])> {
        use mvs_sim::actors::world_actor::WorldActorState;
        let a = f64::from(alpha);
        let human = |f: mvs_sim::fighter::FighterId| {
            let slot = usize::try_from(world.fighter(f).id).unwrap_or(usize::MAX);
            seated.get(slot).copied().unwrap_or(false)
        };
        let mut out = Vec::new();
        for (_, ap) in world.actors.aim_punches.iter() {
            if !ap.dead && human(ap.owner) {
                out.push((
                    ap.seq,
                    [
                        0.0,
                        -(f64::from(ap.prev_x) + f64::from(ap.x - ap.prev_x) * a),
                        f64::from(ap.prev_y) + f64::from(ap.y - ap.prev_y) * a,
                    ],
                ));
            }
        }
        for (_, act) in world.actors.actors.iter() {
            if act.dead {
                continue;
            }
            match &act.state {
                WorldActorState::AimMarker(m) if human(act.owner) => {
                    out.push((
                        act.seq,
                        [
                            0.0,
                            -(f64::from(m.prev_x) + f64::from(m.x - m.prev_x) * a),
                            f64::from(m.prev_y) + f64::from(m.y - m.prev_y) * a,
                        ],
                    ));
                }
                WorldActorState::PortalAimer(m) if m.locally_controlled && (!online || human(act.owner)) => {
                    out.push((act.seq, [0.0, f64::from(-m.x), f64::from(m.y)]));
                }
                _ => {}
            }
        }
        out
    }

    /// The match's player bots: a Lab slot's controller is its bot entry of the Lab's menu (`lab_bot_of` the config's
    /// difficulty, recovery before the menu has set one); a match bot is `matchBot(12345 + slot, level)`. The trees
    /// go on the World in every match, a match with no player bot too: a minion's controller runs its tree from them
    /// (Pawn_StevenUniverse SpawnAIFromClass @3572 with the Watermelon's tree, Velma's police car), as do a mode's
    /// pawns' controllers (a tutorial's bags, a Waves run's enemies). With them, the EBotBehavior each Lab bot was
    /// made of (0 a human's slot or a match bot).
    fn bots_of(world: &mut World, carry: Option<&LabCarry>, lab: bool) -> (Vec<Option<BtBot>>, Vec<u8>) {
        let n = world.setup.players.len();
        let trees = Arc::new(world.data.bot_trees.clone());
        world.bot_trees = Some(trees.clone());
        // (a Waves run's bot in the player's seat is the sim's own, as its enemies are)
        if !world.setup.players.iter().any(|p| p.bot) || crate::waves::is_crowd(world) {
            return (vec![None; n], vec![0; n]);
        }
        let mut behaviors = vec![0; n];
        let lab_slots = carry.map(|c| crate::lab_setup::lab_slots(&c.config));
        let bots = world
            .setup
            .players
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if !p.bot {
                    return None;
                }
                let mut bot = match (&lab_slots, carry) {
                    (Some(slots), Some(c)) => {
                        let b = c.config.players[slots[i]].bot_difficulty.max(1);
                        behaviors[i] = b;
                        Self::lab_bot_of(&trees, b)
                    }
                    _ if lab => {
                        behaviors[i] = 1;
                        Self::lab_bot_of(&trees, 1)
                    }
                    _ => {
                        #[allow(clippy::cast_possible_truncation)]
                        let level = p.difficulty.unwrap_or(0.0) as i32;
                        BtBot::match_bot(12345 + i32::try_from(i).expect("a few players"), &trees, level)
                    }
                };
                bot.idle = carry.is_some_and(|c| c.bot_idle);
                with_workers(&mut bot);
                Some(bot)
            })
            .collect();
        (bots, behaviors)
    }

    /// The Lab's bot of an EBotBehavior n (1 and up): LAB_BOTS[n - 1], seed 12345; LAB_EXPERT, the port's own, the
    /// Expert bot (the Hard entry with the Expert layer, `matchBot` at the Expert level).
    fn lab_bot_of(trees: &Arc<mvs_data::BotTrees>, behavior: u8) -> BtBot {
        if behavior == LAB_EXPERT {
            return BtBot::match_bot(12345, trees, EXPERT_LEVEL);
        }
        BtBot::lab_bot(12345, trees, &LAB_BOTS[usize::from(behavior.saturating_sub(1))])
    }

    #[allow(clippy::too_many_arguments)] // the HUD's inputs, with the HUD a loader made from them
    fn ui_parts(
        sh: &Shell,
        s: &UiShared,
        world: &World,
        me: usize,
        online: bool,
        usernames: &[String],
        kind: &MatchKind,
        made: Option<HudMade>,
    ) -> Result<Box<MatchUi>> {
        let store = sh.store().ok_or_else(|| Error::Match(NO_STORE.into()))?;
        let hud_setup = hud_setup(&hud_inputs(sh, kind), world, me, online, usernames);
        // (the loader's warm read the same bundle and the same World's fighters: it holds for a HUD made again)
        let warmed = made.as_ref().and_then(|m| m.warmed);
        let (hud_bundle, hud) = match made {
            Some(m) if m.setup == hud_setup => (m.bundle, m.hud),
            other => {
                let bundle = match other {
                    Some(m) => m.bundle,
                    None => mvs_ui::bundle::Bundle::load(store, "hud")?,
                };
                let hud = Hud::new(&bundle, &s.text, world, &hud_setup)?;
                (bundle, hud)
            }
        };
        let hud_fonts = Fonts::new(store, &hud_bundle)?;
        // (the HUD's pictures and UI materials made with the load, so its first frames draw them)
        if let Some(w) = warmed {
            eprintln!("mvs: hud warmed off the frame: {} textures, {} materials", w.textures, w.materials);
        } else if let Some(r) = &sh.renderer {
            let chars = crate::waves::hud_chars(world);
            let (t, w) = (Instant::now(), mvs_ui::element::warm_hud(r.assets(), &hud_bundle, &chars)?);
            eprintln!(
                "mvs: hud warm {} textures, {} materials, {:.0} ms",
                w.textures,
                w.materials,
                ms(t, Instant::now())
            );
        }
        let widgets = WorldWidgets::new(&hud_bundle);
        Ok(Box::new(MatchUi { hud, hud_fonts, widgets }))
    }

    /// The clock is held at one step a frame (`--shot`, `--replay`, each without `--real-pace`).
    fn fixed(&self) -> bool {
        self.scripted || (self.replaying() && !self.real_pace) || (!self.shots.is_empty() && !self.real_pace)
    }

    /// A trace drives the match.
    fn replaying(&self) -> bool {
        matches!(self.ticks, Ticks::Replay(_))
    }

    /// A trace or a replay file drives the match: no pad of the room feels it, no results follow it.
    fn driven(&self) -> bool {
        matches!(self.ticks, Ticks::Replay(_) | Ticks::File(_))
    }

    /// The Lab Tools of a Lab match.
    fn lab_tools(&self) -> Option<&LabTools> {
        self.lab.as_ref().and_then(|l| l.menu.tools.as_ref())
    }

    /// The match left early (the window closed, a timed run's end).
    pub fn end(&mut self, sh: &mut Shell) -> Result<()> {
        self.finish(sh)
    }

    /// One 60 Hz tick: [`MatchLoop::step`], then [`MatchLoop::present_tick`].
    fn tick(&mut self, sh: &mut Shell) -> Result<()> {
        let t0 = Instant::now();
        let Some(recorded) = self.step(sh)? else { return Ok(()) };
        let t1 = Instant::now();
        sh.perf.section("sim:step", ms(t0, t1));
        if let (Ticks::Replay(r), Some(rec)) = (&mut self.ticks, recorded)
            && let Some((_, out)) = &mut r.out
        {
            let mut ours = mvs_sim_trace::frame_of(&self.world, &r.book, &self.inputs, &self.world.events);
            // (the inputs are the trace's own: written as recorded)
            ours.frame.inputs = rec;
            out.push(&ours.frame);
        }
        self.present_tick(sh)?;
        sh.perf.section("sim:show", ms(t1, Instant::now()));
        Ok(())
    }

    /// The step part of a tick: the inputs read (the devices, or the trace's), the bots' thinking, the
    /// World stepped, the Lab's tick. The step's events are left in the World for the present. `None` when a replay's
    /// trace is over (the match with it); else a replay's recorded inputs of the tick.
    fn step(&mut self, sh: &mut Shell) -> Result<Option<Option<Vec<InputRecord>>>> {
        if let Ticks::File(p) = &mut self.ticks {
            // (its end and where it stopped being the World recorded are said as the match leaves: `finish`)
            if p.ticks() < p.file.header.ticks
                && p.tick(&mut self.world, &mut self.bots, &mut self.inputs) == crate::replay::play::Played::Stepped
            {
                return Ok(Some(None));
            }
            // (with its controls a replay played to its end holds there, to be seeked back or left)
            match &mut self.controls {
                Some(c) => c.ended = true,
                None => self.phase = Phase::Over,
            }
            return Ok(None);
        }
        let n = self.world.players.len();
        self.inputs.clear();
        self.inputs.resize(n, NO_INPUT);
        let mut recorded = None;
        match &mut self.ticks {
            Ticks::Replay(r) => {
                if r.next >= r.trace.len() {
                    self.phase = Phase::Over;
                    return Ok(None);
                }
                let fr = r.trace.frame(r.next).map_err(|e| Error::Match(e.to_string()))?;
                self.inputs.clear();
                self.inputs.extend(fr.inputs.iter().map(|i| mvs_sim_trace::input_of(i, &self.world, &r.book)));
                // (a tutorial trace's page calls ahead of the frame's step: IntroComplete, Advance, the end screen's)
                mvs_sim_trace::page_calls(&mut self.world, &r.trace.header, r.next);
                r.next += 1;
                recorded = Some(fr.inputs);
            }
            Ticks::Local => {
                sh.devices.read_prefs(&sh.settings.input);
                sh.devices.poll();
                // (the Lab Tools' panel has the pads while it is open, and until their buttons are up after a close)
                if self.lab.as_ref().and_then(|l| l.menu.tools.as_ref()).is_some_and(LabTools::pad_claimed) {
                    for slot in 0..n {
                        if let Some(d) = sh.devices.device(slot) {
                            d.pad = None;
                        }
                    }
                }
                // (the port's own 3D feel test's strafe: Q / E, or L3 held with the left stick's up and down)
                let test_3d = self.world.depth3d.is_some();
                let keys = if test_3d { strafe_keys(&sh.devices) } else { 0.0 };
                for slot in 0..n {
                    let mut strafe = 0.0;
                    if self.bots.get(slot).is_some_and(Option::is_some) {
                        set_strafe(&mut self.world, slot, strafe);
                        continue;
                    }
                    if let Some(d) = sh.devices.device(slot) {
                        if test_3d {
                            strafe = pad_strafe(d) + if d.keyboard() { keys } else { 0.0 };
                        }
                        self.inputs[slot] = d.read();
                    }
                    set_strafe(&mut self.world, slot, strafe);
                }
                // A mode's match has no fighters at the start: its one input is the local player's, which a 'player'
                // pawn controller reads. Game input off (a tutorial widget holding the UI's): what the
                // device took is dropped.
                // Deviation: the gate is the input itself (NO_INPUT while off); the build's
                // BPI_DisableGameInput sets the PlayerController's input mode to UI only.
                if self.world.setup.mode.is_some() {
                    let on = self.tutorial.as_ref().is_none_or(TutorialHost::game_input);
                    let read = sh.devices.device(self.me).map_or(NO_INPUT, |d| d.read());
                    self.inputs.clear();
                    self.inputs.push(if on { read } else { NO_INPUT });
                }
            }
            Ticks::Online(_) => unreachable!("an online match ticks through online_ticks"),
            Ticks::File(_) => unreachable!("a replay file's tick is its own"),
        }
        self.world.events.clear();
        // (the events the tutorial's calls made since the last tick go with this tick's, ahead of them: the World keeps
        // them for its next splice)
        if let Some(t) = &mut self.tutorial {
            self.world.events.extend(t.take_carried());
        }
        if std::mem::take(&mut self.abduct_pending) {
            mvs_sim::world::flow::abduct_all(&mut self.world);
        }
        // (the Lab Tools' writes, between ticks)
        let tools_on = sh.settings.lab.tools_on;
        if let Some(t) = self.lab.as_ref().and_then(|l| l.menu.tools.as_ref()) {
            t.apply_pins(&mut self.world, tools_on);
        }
        // (a bot's slot is the controller's; it thinks before the step, on the fighter the slot's input drives)
        crate::replay::play::think(&mut self.world, &mut self.bots, &mut self.inputs, false);
        if let Some(s) = &mut self.swim_test {
            for slot in 0..self.inputs.len() {
                self.inputs[slot] = s.input(&self.world, slot);
            }
        }
        self.world.step(&self.inputs);
        if let Some(r) = &mut self.recorder {
            r.push(&self.inputs, &self.world);
            // (the port's own) the KO cam's keep, at the recorder's tick count
            if let Some(k) = &mut self.keep {
                k.after_step(r.ticks(), &self.world, &self.bots);
            }
        }
        if let Some(t) = self.lab.as_ref().and_then(|l| l.menu.tools.as_ref()) {
            t.apply_pins(&mut self.world, tools_on);
        }
        if let Some(e) = self.lab.as_mut().and_then(|l| l.tick(sh)) {
            match e {
                LabEffect::Reset { starting_damage } => self.lab_reset(sh, &starting_damage),
                e => self.lab_effect = Some(e),
            }
        }
        Ok(Some(recorded))
    }

    /// The present part of a tick, on the World as stepped and the events in `world.events`:
    /// the views placed, the effects stepped (their ring-out anchors to the camera), the HUD's observe, the camera's
    /// step, the sound; then the events go to the app's part and the frame's list (the World's left empty). An online
    /// frame that stepped several ticks presents once, with its session's events there.
    fn present_tick(&mut self, sh: &mut Shell) -> Result<()> {
        self.poser.place(&self.world);
        // (the skins' own intros' sounds by the views' clocks, read once a tick whether the sound runs or not)
        let mut intro_sounds = Vec::new();
        self.poser.intro_sounds(&mut intro_sounds);
        // (the effects ride the poses at the latest tick; a ring-out's anchor is the camera's before its step; the
        // camera as the last frame placed it)
        self.poser.set_camera(self.cam.rig.root, self.cam.rig.pov.up);
        self.poser.present(&self.world, 1.0, &mut self.fighters, &mut self.actors);
        if self.world.depth3d.is_some() {
            turn_actors(&self.world, &mut self.actors);
        }
        // (the scenery's tick before the particles': what a block spawns first ticks with them)
        let renderer = sh.renderer.as_mut().expect(NO_STORE);
        // (the World goes to the scenery when its stage is the one drawn: the match's stage is loaded from
        // the World's own key, so they agree unless a stage change is added that leaves a World running)
        let shown = self.world.data.stage_key == self.stage_key;
        // (once the Lab's stage select backdrop has taken the level the scenery is its stage's, ticked by the
        // backdrop: the match leaves it alone until its map load)
        let taken = self.lab_backdrop.as_ref().is_some_and(crate::lab_backdrop::LabBackdrop::taken);
        if !taken {
            renderer.scenery_tick(STEP, Some(&mut self.fx.player), shown.then_some(&self.world));
            if shown {
                renderer.scenery_platforms(&self.world);
            }
        }
        // (each DI_Visual reads the World's showDI)
        self.fx.show_di = sh.settings.ui.world_show_di;
        self.fx.camera = Some(mvs_render::fx::CameraRoot::of(&self.cam.rig));
        self.fx.step(&self.world, &self.fighters, &self.actors)?;
        for a in self.fx.ko_anchors.drain(..) {
            self.cam.ko_anchor(a.y, a.z, a.hold);
        }
        self.hud_time += STEP;
        self.label_types(&sh.devices);
        // (the scenery's tick, after the HUD's observe, pops at the HUD's time + STEP: MatchHost.pop)
        let pops = if taken { Vec::new() } else { renderer.scenery_pops() };
        if let Some(u) = &mut self.ui {
            // (the Lab's combo texts, behind the Lab menu's toggles)
            u.hud.set_lab_combos(self.lab.as_ref().map(LabHost::combos));
            // (the port's own) a Waves run's counter and clock (a replay's too)
            u.hud.set_waves(mvs_sim::modes::waves::status(&self.world).map(|s| crate::waves::hud_of(&s)));
            u.hud.set_gauntlet(
                mvs_sim::modes::gauntlet::status(&self.world).map(|s| crate::gauntlet::hud_of(&s, &self.world)),
            );
            u.hud.set_wheel(crate::wheel::hud(&self.world));
            u.hud.observe(&self.world, &self.world.events, self.hud_time, self.real);
            for p in pops {
                u.hud.scenery_pop(p, self.hud_time + STEP);
            }
        }
        self.cam.step(&self.world);
        if let Some(m) = &mut self.match_audio {
            m.tick_with(&self.world, &self.world.events, &intro_sounds, &mut self.fx, &mut self.calls);
            play(&mut sh.audio, &mut self.calls);
        }
        self.fx.ko_picks.clear();
        let events = std::mem::take(&mut self.world.events);
        for e in &events {
            self.event(e, &mut sh.devices);
        }
        self.tutorial_tick(sh, &events);
        self.events.extend(events);
        Ok(())
    }

    /// (the port's own) A watcher's frame catching up on an online match (the ticks since `before`, in one call):
    /// the HUD observes their events at its clock moved on by them, so what it keeps from them (stocks, scores, the
    /// fighters' bars) is the match's; the match's own end goes on. Nothing is heard or drawn of them: no sound, no
    /// effect, no pose or camera step (the next shown tick places them from the World); the music's clock goes on.
    /// Deviation: the scenery's and the camera's clocks start when the cover lifts (a stage's moving parts and the
    /// camera's settle start from there; the World's own state is the match's).
    /// Deviation: the HUD's timed pieces of those ticks (a KO banner, a pop text) start at the catch-up's clock, so
    /// one of its last ticks can still show as the cover lifts.
    fn catch_up_tick(&mut self, sh: &mut Shell, before: i32) {
        let ran = self.world.flow.tick.saturating_sub(before).max(0);
        self.hud_time += STEP * f64::from(ran);
        // (the music's clock goes on through them: no map intro once the cover lifts)
        if let Some(m) = &mut self.match_audio {
            m.catch_up(&self.world, ran.unsigned_abs(), &mut self.calls);
            play(&mut sh.audio, &mut self.calls);
        }
        if let Some(u) = &mut self.ui {
            u.hud.set_waves(mvs_sim::modes::waves::status(&self.world).map(|s| crate::waves::hud_of(&s)));
            u.hud.set_gauntlet(
                mvs_sim::modes::gauntlet::status(&self.world).map(|s| crate::gauntlet::hud_of(&s, &self.world)),
            );
            u.hud.set_wheel(crate::wheel::hud(&self.world));
            u.hud.observe(&self.world, &self.world.events, self.hud_time, self.real);
            // (its posts are of ticks long past: not heard)
            let _ = u.hud.take_sounds();
        }
        let events = std::mem::take(&mut self.world.events);
        for e in &events {
            self.event(e, &mut sh.devices);
        }
    }

    /// A tutorial's part of a tick's events: the step machine's calls to its
    /// widgets in order, the finish's save, then what follows the run's state (the PlayerController's CanPause and
    /// game input, the RTPC tutorial_controlled_pawn).
    fn tutorial_tick(&mut self, sh: &mut Shell, events: &[Event]) {
        let Some(t) = &mut self.tutorial else { return };
        // (the tick's pops at the HUD time before this tick's step: the events are handled before
        // the HUD time advances)
        let mut m = MatchParts {
            world: &mut self.world,
            hud: self.ui.as_mut().map(|u| &mut u.hud),
            hud_time: self.hud_time - STEP,
            paused: false,
        };
        t.tick_events(sh, &mut m, events);
        if let Some((pawn, value)) = t.after_tick(&self.world, self.me)
            && let Some(a) = &mut self.match_audio
        {
            a.tutorial_rtpc(self.world.flow.tick, pawn, value, &mut self.calls);
            play(&mut sh.audio, &mut self.calls);
        }
        if t.take_reset_inputs() {
            sh.devices.drop_queued();
        }
    }

    /// The tutorial widgets' frame (their screen under the pause menu's): the calls their buttons make, the
    /// step machine's calls those raise, the end screen's way back to the main menu (UI_TutorialEndScreen
    /// BackToMainMenu: the pause screen's transition, its AdvTutShortcut first).
    fn tutorial_frame(&mut self, sh: &mut Shell) {
        let paused = self.pause.as_ref().is_some_and(|p| p.pause.paused);
        let Some(t) = &mut self.tutorial else { return };
        // (the port's own) a scripted run's keys of the match's frames reach the widgets while they are up and the
        // chat, which takes them first, is not open (no chat in an offline match): a script presses the cards' buttons
        if t.screen.active()
            && let Some(s) = sh.script.as_mut()
        {
            t.input.append(&mut s.match_input);
        }
        let mut m = MatchParts {
            world: &mut self.world,
            hud: self.ui.as_mut().map(|u| &mut u.hud),
            hud_time: self.hud_time,
            paused,
        };
        let out = t.frame(sh, &mut m, self.real);
        if out.reset_inputs {
            sh.devices.drop_queued();
        }
        if let Some(adv) = out.exit {
            if adv {
                sh.session.adv_tut_shortcut = true;
            }
            match &mut self.pause {
                Some(p) => p.to_main_menu(sh),
                None => self.phase = Phase::Over,
            }
        }
    }

    /// Whether a Gauntlet screen is up now: the draft or shop the sim holds the World for, or the end text.
    fn gauntlet_holds(&self) -> bool {
        self.gauntlet.is_some() && crate::gauntlet::Host::screen(&self.world) != crate::gauntlet::Screen::None
    }

    /// (the port's own) A Gauntlet run's held screens: which is up (the World is not stepped while one is), the
    /// frame's input read by it, the choices it makes sent through `gauntlet::choose` and recorded as a tick event
    /// (applied before the next tick's step, as a replay applies it), and the end text's Back and Play Again. The
    /// pause menu, when it is up, has the input instead.
    fn gauntlet_frame(&mut self, sh: &mut Shell) {
        use crate::gauntlet::{Host, Screen, Step};
        let Some(host) = &mut self.gauntlet else { return };
        let before = self.gauntlet_screen;
        let screen = Host::screen(&self.world);
        self.gauntlet_screen = screen;
        if screen == Screen::None {
            host.begin(Screen::None);
            if before != Screen::None {
                // (what was pressed on the screen is no game press: the keys let go, the queued presses dropped)
                sh.devices.resume_all();
            }
            return;
        }
        if before == Screen::None {
            sh.devices.drop_queued();
        }
        // (the match's pointer is hidden: the screens take the OS cursor)
        sh.window.set_cursor_hidden(false);
        sh.devices.drop_queued();
        if self.pause.as_ref().is_some_and(|p| p.pause.paused) {
            return;
        }
        let mut input = crate::pause::menu_input(sh, true);
        if let Some(s) = sh.script.as_mut() {
            input.append(&mut s.match_input);
        }
        let Some(status) = mvs_sim::modes::gauntlet::status(&self.world) else { return };
        if screen == Screen::End && host.outcome.is_none() {
            // (the run's end: its record written once, and the end page told whether it beat the best)
            let world = &self.world;
            let character = world.setup.players.first().and_then(|p| p.character.as_deref());
            let character = character.unwrap_or(&world.data.default_character).to_owned();
            host.outcome = Some(crate::gauntlet::record(&mut sh.session.stats, &character, &status));
        }
        let world = &mut self.world;
        let mut send = |c| mvs_sim::modes::gauntlet::choose(world, c);
        match host.frame(screen, &input, &status, sh.swap.size, &mut send) {
            Step::Stay => {}
            Step::Back => self.phase = Phase::Over,
            Step::Change => {
                sh.session.waves.change = true;
                self.phase = Phase::Over;
            }
            Step::Again => {
                let seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| (d.as_nanos() & 0x7fff_ffff) as i32);
                let stage = self.world.data.stage_key.to_string();
                self.gauntlet_next = Some(Box::new(crate::gauntlet::again(&self.world, seed, &stage, &self.usernames)));
                self.phase = Phase::Over;
            }
        }
    }

    /// (the port's own) A Waves run's end: a beat once the sim says the run is over, the fade at its last moment,
    /// then the run's record saved and the match over, to the main menu (`over`: no results screen). Run after
    /// each tick. A run left from the pause menu before the sim settled it saves nothing.
    fn waves_frame(&mut self, sh: &mut Shell) {
        let Some(e) = &mut self.waves_end else { return };
        #[allow(clippy::cast_possible_truncation)] // (0.3 s: 18 ticks)
        let fade = (FADE / STEP).round() as i32;
        match e.frame(mvs_sim::modes::waves::status(&self.world), self.world.flow.tick, fade) {
            EndStep::None => {}
            EndStep::Fade => self.fade_start = Some(self.real),
            EndStep::Finish(s) => {
                crate::waves::finish(&mut sh.session, &self.world, &s);
                self.phase = Phase::Over;
            }
        }
    }

    /// A rebind made on a Controls screen of the match's menus (the pause menu's, the Lab menu's) reaches the match:
    /// the devices and the HUD's input labels read the program's bindings as they are now. A label drawn before
    /// keeps its keys until its input type changes (UI_InputLabel Refresh).
    fn follow_bindings(&mut self, sh: &mut Shell) {
        let Shell { ui, devices, .. } = sh;
        let Some(s) = ui else { return };
        if s.bindings.revision() == self.bindings_seen {
            return;
        }
        self.bindings_seen = s.bindings.revision();
        // Unverified: UI_InputBinding passes bForceRebuildKeymaps true to AddActionMapping and RemoveActionMapping
        // (@931, @462). That this rebuilds every player's key maps at once is the 4.26 source's ForceRebuildKeymaps,
        // not read in the build, and neither is what a key held through it does: the port lets it go.
        devices.rebind(&s.bindings);
        if let Some(u) = &mut self.ui {
            let (me, lp) = (self.me, self.world.setup.local_play);
            let players = (0..self.world.players.len()).map(|p| label_input(devices, &s.bindings, p, me, lp)).collect();
            u.hud.set_label_input(&s.menu, players);
        }
    }

    /// Each player index's LastInteractionType given to the HUD's input labels (they read the device's at each
    /// refresh).
    fn label_types(&mut self, devices: &Devices) {
        let Some(u) = &mut self.ui else { return };
        let lp = self.world.setup.local_play;
        for p in 0..self.world.players.len() {
            let kind = devices.label_device(p, self.me, lp).map_or(0, |d| d.last_interaction);
            u.hud.set_input_type(p, kind);
        }
    }

    /// The app's part of a step's events: the end's phases and the rumble.
    fn event(&mut self, e: &Event, devices: &mut Devices) {
        match *e {
            // GameEnd: UI_Game's MatchEnded (the victory card) comes through the HUD's observe.
            Event::MatchEnd { phase: EndPhase::GameEnd, .. } => self.spectator_over = self.spectating,
            Event::MatchEnd { phase: EndPhase::PreTravel, .. } => self.fade_start = Some(self.real),
            // (the port's own) a replay with its controls holds at its match's end, to be seeked back or left
            Event::MatchEnd { phase: EndPhase::Travel, .. } if self.controls.is_some() => {
                if let Some(c) = &mut self.controls {
                    c.ended = true;
                }
            }
            // Unverified: what the build shows after a match with no lobby is not read; this one opens the results as
            // a custom match's.
            Event::MatchEnd { phase: EndPhase::Travel, .. } => {
                self.phase = Phase::Over;
                self.travelled = true;
                self.to_results = self.ui.is_some() && !self.driven();
                if let Ticks::Online(o) = &mut self.ticks {
                    o.ended();
                }
                // (the match's fade ends with it: the results screen fades in by its own fader)
                self.fade_start = None;
            }
            Event::Rumble { .. } | Event::RumbleStop { .. } if !self.driven() => {
                self.rumble.event(e, &self.world.data, &self.world.names, devices);
            }
            _ => {}
        }
    }

    /// A scripted run's device input fed since the last take, to the match's devices.
    fn script_devices(sh: &mut Shell) {
        if let Some(s) = sh.script.as_mut() {
            let input = std::mem::take(&mut s.device_input);
            sh.devices.script_input(input);
        }
    }

    /// One frame: the steps due by the frame's real time, then the draw and the present; the match's end once it
    /// and its results are over.
    pub fn frame(&mut self, sh: &mut Shell, f: &Frame) -> Result<Option<MatchEnd>> {
        // BPI_EnableGameInput (PFGPlayerController 137366): game-only input and bShowMouseCursor false. The OS cursor
        // is not shown over the window for as long as the match runs; the pause menu, the Lab's
        // menu, the Move List and the Lab Tools' panel draw the game's own cursor while they are open.
        sh.window.set_cursor_hidden(true);
        // (a scripted run's keys, buttons and pad reach the match's devices as the window's would: before the chat's
        // box, which takes the keyboard while it is open, and taken every frame, so none is left for the next match)
        Self::script_devices(sh);
        self.follow_bindings(sh);
        // (the port's own) the KO cam's frame: none of the match's own input reaches it
        if self.phase == Phase::Highlight {
            return self.highlight_frame(sh, f);
        }
        // (the port's own) the match chat's box first: while it is open its keys are its own, none reaches the match,
        // the pause menu or Escape's end
        self.chat_frame(sh);
        self.script_win(sh);
        self.free_cam_frame(sh, f.dt.clamp(0.0, MAX_DT));
        // (the port's own) a replay's controls: their keys, the seek under way, the leave
        if self.controls.is_some() && self.replay_frame(sh, f.dt.clamp(0.0, MAX_DT))? {
            return self.over(sh);
        }
        // Escape: the pause menu's key where the match has one. A match with none (online, a server's, a replay) takes
        // no Escape, as in the build: UI_Game makes no UI_PauseMenu there and Can Pause is false (UG @3679, @500).
        // (the port's own) a run with no menus at all (no UI loaded) ends on Escape: it has no other way out.
        if self.pause.is_none() && self.lab.is_none() && sh.ui.is_none() && sh.window.pressed("Escape") {
            if matches!(self.ticks, Ticks::Online(_)) {
                // (an online match's end tells the other player)
                self.finish(sh)?;
            }
            self.write_replay();
            return Ok(Some(MatchEnd::Quit));
        }
        // (the port's own) a Gauntlet run's held screens read the window's input before the pause menu drains it
        self.gauntlet_frame(sh);
        if self.pause.is_some() && self.pause_frame(sh, f) {
            return self.over(sh);
        }
        if self.spectator.is_some() && self.spectator_frame(sh) {
            return self.over(sh);
        }
        if self.lab.is_some() {
            match self.lab_frame(sh)? {
                LabStep::Stay => {}
                LabStep::Leave => return self.over(sh),
                LabStep::Restart(carry) => return Ok(Some(MatchEnd::LabRestart(carry))),
            }
        }
        // (the Lab's own scripted frames: their input, fed in lab_frame)
        Self::script_devices(sh);
        // (a key pressed in the match is not the menus' press)
        sh.window.take_menu_keys();
        if sh.window.take_blur() {
            // every pad's effects stopped and its motors off when the window loses the keyboard
            self.rumble.stop_all(&mut sh.devices);
        }
        if let Some(size) = f.resized {
            self.cam.rig.resize(f64::from(size[0]) / f64::from(size[1]));
        }
        let dt = if self.fixed() { STEP } else { f.dt.clamp(0.0, MAX_DT) };
        if self.started {
            self.real += dt;
        }
        self.events.clear();
        let paused = self.pause.as_ref().is_some_and(|p| p.pause.paused)
            || self.gauntlet_screen != crate::gauntlet::Screen::None
            || self.lab.as_ref().is_some_and(|l| l.control.paused)
            || self.controls.as_ref().is_some_and(|c| c.paused || c.ended)
            || self.seeking().is_some();
        if self.phase == Phase::Playing && self.started && !paused && matches!(self.ticks, Ticks::Online(_)) {
            self.online_ticks(sh, dt)?;
        } else if self.phase == Phase::Playing && self.started && !paused {
            // (the Lab Tools' clock, slower or faster)
            let scale = self.lab_tools().map_or(1.0, |t| t.time_scale(sh.settings.lab.tools_on))
                * self.controls.as_ref().map_or(1.0, crate::replay::controls::Controls::speed);
            let one_a_frame = self.fixed() && scale == 1.0;
            if one_a_frame {
                // (exactly one step a frame)
                self.acc = STEP;
            } else {
                self.acc += dt * scale;
            }
            while self.acc >= STEP && self.phase == Phase::Playing && self.lab_effect.is_none() {
                // (dev) `MVS_GAUNTLET_FROM=wave,level,gold`: a Gauntlet run started at a later wave, to look at it
                if self.gauntlet.is_some()
                    && self.world.flow.tick == 0
                    && let Some(from) = crate::gauntlet::dev_from()
                {
                    crate::gauntlet::dev_start_at(&mut self.world, from);
                }
                self.tick(sh)?;
                self.acc -= STEP;
                // (dev) `MVS_GAUNTLET_DRAFT`: a Gauntlet run's first draft opened at its tick 10, to look at it
                if self.gauntlet.is_some()
                    && self.world.flow.tick == 10
                    && std::env::var_os("MVS_GAUNTLET_DRAFT").is_some()
                {
                    if std::env::var("MVS_GAUNTLET_DRAFT").is_ok_and(|v| v == "shop") {
                        crate::gauntlet::dev_open_shop(&mut self.world);
                    } else {
                        crate::gauntlet::dev_open_draft(&mut self.world);
                    }
                }
                // (each tick's: a catch-up frame of many ticks skips no part of the beat)
                self.waves_frame(sh);
                // (a draft opened by this tick holds the World: the ticks left of the frame are not run)
                if self.gauntlet_holds() {
                    self.acc = 0.0;
                    break;
                }
            }
            if one_a_frame {
                self.acc = 0.0;
            }
        }
        if let Ticks::Online(o) = &mut self.ticks
            && let Some(why) = o.note()
        {
            eprintln!("mvs: online: {why}");
            self.phase = Phase::Over;
        }
        self.rumble.frame(dt, &mut sh.devices);
        // (the port's own) the highlights at the match's own end, before the results; online their keep is the
        // session's, and the match is left first (`Online::take_keep`)
        if self.phase == Phase::Over
            && self.travelled
            && let Ticks::Online(o) = &mut self.ticks
        {
            self.keep = o.take_keep().map(Box::new);
        }
        if self.phase == Phase::Over && std::mem::take(&mut self.travelled) && self.keep.is_some() {
            self.highlight_begin(sh)?;
            if self.phase == Phase::Highlight {
                self.draw(sh, 0.0)?;
                sh.swap.present(!self.fixed())?;
                return Ok(None);
            }
            // (`--ko-cam-shot` / `--play-shot` with no highlight to take it of: said above; the run ends)
            if self.ko_cam_shot.is_some() || self.play_shot.is_some() {
                self.finish(sh)?;
                return Ok(Some(MatchEnd::Quit));
            }
        }
        if self.phase == Phase::Over {
            return self.over(sh);
        }
        self.tutorial_frame(sh);
        self.draw(sh, dt)?;
        // (a Gauntlet screen up holds the clock: its picture is taken while it is drawn, as the tick is not reached)
        let held = self.gauntlet_screen != crate::gauntlet::Screen::None;
        let shot = self.shots.first().is_some_and(|&t| held || i64::from(self.world.flow.tick) >= i64::from(t));
        if shot {
            self.shot(sh)?;
        }
        sh.script_frame(self.started)?;
        if self.throttle > 1.0 {
            // The frame's CPU work so far taken (throttle - 1) more times, spun on this thread.
            let cpu = f.cpu_start.elapsed().mul_f64(self.throttle - 1.0);
            let spin = Instant::now();
            while spin.elapsed() < cpu {
                std::hint::spin_loop();
            }
        }
        // Presented synced to the display (no frame cap, no setting); a held clock (shots, replay) does not wait.
        sh.swap.present(!self.fixed())?;
        if !self.started && self.online_gate()? {
            // The countdown card's clock starts at the first drawn frame.
            self.started = true;
            if let Some(l) = &mut self.lab {
                // (the port's own) a map load's match: the music back in under the cover
                if l.map_load_active {
                    MatchAudio::map_cover_end(self.world.flow.tick, sh.settings.audio.music, &mut self.calls);
                    play(&mut sh.audio, &mut self.calls);
                }
                l.reveal(sh);
            }
            eprintln!("mvs: start to first frame {:.0} ms", self.load_start.elapsed().as_secs_f64() * 1e3);
            self.chat = self.chat_of(sh);
            if let Some(u) = &mut self.ui {
                u.hud.start_card(self.real);
            }
        }
        // A replay that writes a trace or a sound tape runs to its end; one taken for pictures ends at its last.
        let writes = TapeWriter::open_now() || matches!(&self.ticks, Ticks::Replay(r) if r.out.is_some());
        if shot && self.shots.is_empty() && !(self.replaying() && writes) {
            return self.over(sh);
        }
        Ok(None)
    }

    /// The match's chat at its first frame: an online match's peers from its go, a local
    /// online lobby match's this player alone ('me' at its slot, the bots ''); None in any other match.
    fn chat_of(&self, sh: &Shell) -> Option<MatchChat> {
        let setup = &self.world.setup;
        let teams: Vec<u32> =
            (0..setup.players.len()).map(|i| u32::from(mvs_sim::setup::player_team(setup, i))).collect();
        let now = self.real * 1e3;
        match &self.ticks {
            Ticks::Online(o) => {
                let (me, mut peers, names) = o.chat_table()?;
                // (match.go's peers end at the last human's slot: the slots past it are bots, '' as the table has them)
                peers.resize(peers.len().max(teams.len()), String::new());
                Some(MatchChat::new(me, peers, names, teams, now))
            }
            _ if sh.online.as_ref().is_some_and(|h| h.borrow().local.is_some()) => {
                let peers = (0..setup.players.len())
                    .map(|i| if i == self.me { "me".to_owned() } else { String::new() })
                    .collect();
                Some(MatchChat::new(self.me, peers, self.usernames.clone(), teams, now))
            }
            _ => None,
        }
    }

    /// The chat's frame: the others' messages in, the box closed by the pause menu or the setting off, Enter
    /// / Shift+Enter (not a repeat) opening it with the held keys let go; while it is open the window's typed
    /// characters are its text and its Escape, Tab and Enter its keys, and nothing of the keyboard reaches the match.
    fn chat_frame(&mut self, sh: &mut Shell) {
        let Some(chat) = &mut self.chat else { return };
        let enabled = sh.settings.ui.chat_in_match;
        let paused = self.pause.as_ref().is_some_and(|p| p.pause.paused);
        let now = self.real * 1e3;
        // Deviation: the pause menu and the setting are read every frame (the chat polls the pause every 250 ms and
        // hears the setting's change).
        chat.settings_changed(enabled, paused);
        if let Ticks::Online(o) = &mut self.ticks {
            for (from, to, text) in o.take_chats() {
                let watcher = o.watcher_name(&from);
                chat.received(&from, to, &text, watcher.as_deref(), enabled, now);
            }
        }
        // (a scripted run's keys and characters of the match's frames)
        let scripted = sh.script.as_mut().map(|s| std::mem::take(&mut s.match_input)).unwrap_or_default();
        let script_enter = scripted.iter().any(|i| matches!(i, MenuInput::Key { key: "Enter", down: true, .. }));
        let enter = sh.window.held("Enter");
        let opened = !chat.is_open() && (sh.window.pressed("Enter") || script_enter) && !self.chat_enter;
        self.chat_enter = enter;
        if opened {
            let shift = sh.window.held("LeftShift") || sh.window.held("RightShift");
            if chat.open_box(shift, enabled, paused) {
                // (the opener's Enter and its character are the box's)
                sh.window.take_menu_input();
                sh.window.take_menu_keys();
                sh.devices.take_chars();
                release_keyboard(&mut sh.devices);
            }
            return;
        }
        if !chat.is_open() {
            return;
        }
        // Deviation: the box's text is typed at its end only: Backspace takes the last character back; no caret
        // movement, selection or paste (a text field has them).
        let mut text = chat.input.clone();
        for i in sh.window.take_menu_input().into_iter().chain(scripted) {
            match i {
                MenuInput::Char('\u{8}') => {
                    if let Some((at, _)) = text.grapheme_indices(true).next_back() {
                        text.truncate(at);
                    }
                }
                MenuInput::Char(c) if c.is_control() => {}
                MenuInput::Char(c) => text.push(c),
                MenuInput::Key { key, down: true, .. } => {
                    let k = match key {
                        "Escape" => BoxKey::Escape,
                        "Tab" => BoxKey::Tab,
                        "Enter" => BoxKey::Enter,
                        _ => continue,
                    };
                    chat.set_input(&text);
                    if let Some(Submit::Send { text, all }) = chat.key(k, enabled, now)
                        && let Ticks::Online(o) = &mut self.ticks
                    {
                        o.send_chat(&text, all);
                    }
                    if !chat.is_open() {
                        break;
                    }
                    text = chat.input.clone();
                }
                _ => {}
            }
        }
        if chat.is_open() {
            chat.set_input(&text);
        }
        sh.window.take_menu_keys();
        sh.devices.take_chars();
        release_keyboard(&mut sh.devices);
    }

    /// (the port's own, dev) `--free-cam`: the mouse (right-drag orbits, middle-drag or Shift + right-drag pans, the
    /// wheel zooms) and, after F8, the keyboard (WASD / arrows orbit and tilt, Q / E zoom, R the game's view, F follows
    /// the fighters or holds the pivot), which then reaches no fighter.
    fn free_cam_frame(&mut self, sh: &mut Shell, dt: f64) {
        if self.cam.free.is_none() {
            return;
        }
        let paused =
            self.pause.as_ref().is_some_and(|p| p.pause.paused) || self.lab.as_ref().is_some_and(|l| l.control.paused);
        let chat = self.chat.as_ref().is_some_and(MatchChat::is_open);
        let ptr = sh.devices.pointer;
        let moved = match (ptr, self.free_ptr) {
            (Some(a), Some(b)) => (f64::from(a.0 - b.0), f64::from(a.1 - b.1)),
            _ => (0.0, 0.0),
        };
        self.free_ptr = ptr;
        if paused || chat {
            return;
        }
        let pov = self.cam.game_pov;
        let w = &sh.window;
        let Some(free) = self.cam.free.as_mut() else { return };
        free.zoom_by(f64::from(sh.devices.take_wheel()));
        let right = w.held("RightMouseButton");
        let shift = w.held("LeftShift") || w.held("RightShift");
        if w.held("MiddleMouseButton") || (right && shift) {
            // (the lens's width at the pivot is about twice its distance: a pixel moves the pivot 0.001 of it, so the
            // scene keeps up with the pointer)
            free.pan_by(&pov, -moved.0 * 0.001, moved.1 * 0.001);
        } else if right {
            free.orbit(moved.0 * 0.25, moved.1 * 0.25);
        }
        if w.pressed("F8") {
            self.free_keys = !self.free_keys;
            eprintln!("mvs: free cam keys {}", if self.free_keys { "on (F8 gives the keyboard back)" } else { "off" });
        }
        if self.free_keys {
            let down = |a: &str, b: &str| w.held(a) || w.held(b);
            let axis = |p: bool, n: bool| f64::from(i8::from(p) - i8::from(n));
            free.orbit(
                axis(down("D", "Right"), down("A", "Left")) * 90.0 * dt,
                axis(down("W", "Up"), down("S", "Down")) * 60.0 * dt,
            );
            free.zoom_by(axis(w.held("E"), w.held("Q")) * 6.0 * dt);
            if w.pressed("R") {
                free.reset();
            }
            if w.pressed("F") {
                free.toggle_follow(&pov);
            }
            release_keyboard(&mut sh.devices);
        }
    }

    /// An input script's `win` (its Win gate): from the match's first frame 120 ticks on, HandleWinLoss for team 0
    /// (the dev harness's podium(0)); the gate is released when the match ends (`over`). Not in the Lab, which has no
    /// end.
    /// Dev only: in an online match the win is this game's own, not the session's (the referee and the other games
    /// do not hear it; the two-exe runs give each exe the same script, so each ends on the same tick).
    fn script_win(&mut self, sh: &Shell) {
        let wanted = sh.script.as_ref().is_some_and(|s| s.player.waiting() == Some(Gate::Win));
        if !wanted || !self.started || self.lab.is_some() {
            return;
        }
        let tick = self.world.flow.tick;
        let at = *self.win_at.get_or_insert(tick + 120);
        if tick >= at && !self.world.flow.match_over {
            mvs_sim::world::flow::handle_win_loss(&mut self.world, 0);
            if let Some(r) = &mut self.recorder {
                r.event(crate::replay::file::TickEvent::WinLoss { team: 0 });
            }
        }
    }

    /// An online match's start gate (Online::gate): true once its ticks may run; a match of another kind at once.
    fn online_gate(&mut self) -> Result<bool> {
        match &mut self.ticks {
            Ticks::Online(o) => o.gate(&self.world),
            _ => Ok(true),
        }
    }

    /// An online frame's ticks with a session: the session keeps level with the referee's clock
    /// itself. A tick that waited (its rulings late) ends the frame's ticks with at most half a step owed; one that
    /// skipped (ahead of the referee's clock) costs that tick alone; one that caught up owes no more.
    fn online_ticks(&mut self, sh: &mut Shell, dt: f64) -> Result<()> {
        self.acc += dt;
        while self.acc >= STEP && self.phase == Phase::Playing {
            let t0 = Instant::now();
            sh.devices.read_prefs(&sh.settings.input);
            sh.devices.poll();
            let device = sh.devices.device(self.me).map_or(NO_INPUT, |d| d.read());
            let Ticks::Online(o) = &mut self.ticks else { unreachable!("an online match") };
            let before = self.world.flow.tick;
            let r = o.tick(&mut self.world, &mut self.bots, device);
            let t1 = Instant::now();
            sh.perf.section("sim:step", ms(t0, t1));
            // (the port's own) a watcher catching up: its ticks long past go to the HUD's state alone, under the
            // cover (draw), and the frame owes no more
            if r.catching_up.is_some() {
                if let Some(events) = r.events {
                    self.world.events = events;
                    self.catch_up_tick(sh, before);
                }
                self.acc = 0.0;
                break;
            }
            if let Some(events) = r.events {
                self.world.events = events;
                self.present_tick(sh)?;
                sh.perf.section("sim:show", ms(t1, Instant::now()));
            }
            self.acc -= STEP;
            if r.waited && !r.skipped {
                self.acc = self.acc.min(STEP * 0.5);
                break;
            }
            if r.caught {
                self.acc = 0.0;
                break;
            }
        }
        Ok(())
    }

    /// Checks whether any custom character's `.tune.json` file changed on disk and triggers an in-place Lab reload
    /// (keeping the stage loaded) when it did. No-op when `self.lab_tune` is `None` (all vanilla matches).
    fn lab_check_tune_reload(&mut self, sh: &mut Shell, force: bool) -> Result<Option<LabStep>> {
        if self.lab_next.as_ref().is_some_and(|n| n.asked) {
            return Ok(None);
        }
        let Some((keys, stamp, last)) = &mut self.lab_tune else { return Ok(None) };
        if !force && last.elapsed().as_secs_f64() < 0.75 {
            return Ok(None);
        }
        *last = Instant::now();
        let Some(store) = sh.store() else { return Ok(None) };
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let now = mvs_data::tune::stamp_for_chars(store, &refs);
        if now == *stamp {
            return Ok(None);
        }
        *stamp = now;
        let Some(roll) = self.lab.as_ref().map(LabHost::current_roll) else { return Ok(None) };
        eprintln!("mvs: detected live .tune.json change for {keys:?} — reloading in Lab");
        self.lab_next = None;
        self.lab_swap(sh, roll, false).map(Some)
    }

    /// The Lab's frame: the menu's, its effects on the match. A spawn that changes the roster or the map ends the match
    /// into its restart.
    fn lab_frame(&mut self, sh: &mut Shell) -> Result<LabStep> {
        if let Some(carry) = self.lab_swap_ready(sh)? {
            return Ok(LabStep::Restart(carry));
        }
        if let Some(step) = self.lab_check_tune_reload(sh, false)? {
            return Ok(step);
        }
        let tick = u32::try_from(self.world.flow.tick).unwrap_or(0);
        let Some(lab) = &mut self.lab else { return Ok(LabStep::Stay) };
        let out = lab.frame(sh, &mut self.world, tick, self.real);
        if let Some(u) = sh.ui.as_mut() {
            self.menu_list.elements = std::mem::take(&mut u.list.elements);
        }
        if out.config_changed {
            self.sync_lab_config();
        }
        let mut effects = out.effects;
        effects.extend(self.lab_effect.take());
        for e in effects {
            match e {
                LabEffect::Paused(true) => self.rumble.stop_all(&mut sh.devices),
                LabEffect::Paused(false) => {}
                LabEffect::AbductAll => {
                    self.abduct_pending = true;
                    self.lab_ahead(sh);
                }
                LabEffect::Reset { starting_damage } => {
                    if let Some(step) = self.lab_check_tune_reload(sh, true)? {
                        return Ok(step);
                    }
                    self.lab_reset(sh, &starting_damage);
                }
                LabEffect::MapLoad(roll) => {
                    // OnMapLoadRequested: the cover is up (LabHost); Destroy All Players at the next tick, the music
                    // and ambience out under the cover (the port's own)
                    self.abduct_pending = true;
                    if let Some(m) = &mut self.match_audio {
                        m.map_cover(self.world.flow.tick, &mut self.calls);
                        play(&mut sh.audio, &mut self.calls);
                    }
                    return self.lab_swap(sh, roll, true);
                }
                LabEffect::Restart(roll) => return self.lab_swap(sh, roll, false),
                // (the queue's pre-match screen follows on the return path: OnlineHub::lab_return)
                LabEffect::Leave => return Ok(LabStep::Leave),
            }
        }
        self.lab_map_ahead(sh);
        Ok(if out.leave { LabStep::Leave } else { LabStep::Stay })
    }

    /// A map picked in the paused menu: its match starts loading on the loader then, ahead of the unpause that asks
    /// for it; a load ahead the menu has left (the map set back, the config changed) is dropped.
    fn lab_map_ahead(&mut self, sh: &Shell) {
        let Some(lab) = &mut self.lab else { return };
        // (a restart asked for and waited on is the swap's, never replaced here)
        if self.lab_next.as_ref().is_some_and(|n| n.asked) {
            return;
        }
        let ahead = lab.map_ahead(sh);
        let ours = |n: &LabNext| n.map_load && !n.asked;
        match ahead {
            Some((config, rolled)) => {
                if !self.lab_next.as_ref().is_some_and(|n| ours(n) && n.config == config && n.rolled == rolled) {
                    self.lab_next = Self::lab_load(sh, config, rolled, true);
                }
            }
            None if self.lab_next.as_ref().is_some_and(ours) => self.lab_next = None,
            None => {}
        }
    }

    /// Spawn All Players began on another roster: its match starts loading on the loader during the spawn's delay.
    fn lab_ahead(&mut self, sh: &Shell) {
        let Some(lab) = &mut self.lab else { return };
        let Some((config, rolled)) = lab.restart_ahead(sh) else { return };
        if !self.lab_next.as_ref().is_some_and(|n| n.config == config && n.rolled == rolled && !n.map_load) {
            self.lab_next = Self::lab_load(sh, config, rolled, false);
        }
    }

    /// The match of `config` and `rolled` loading on the loader (None: nothing to load it with).
    fn lab_load(sh: &Shell, config: LabConfig, rolled: LabRoll, map_load: bool) -> Option<LabNext> {
        let start = crate::lab_setup::start_of(sh, &config, &rolled);
        let job = PrepareJob::of(sh, &start, !map_load)?;
        Some(LabNext { config, rolled, map_load, pending: Pending::start(job), asked: false })
    }

    /// The control's restart (a roster change, a map load): into the match loaded ahead when it is this one, else
    /// one loaded now; the match goes on until its load is ready (a scripted run waits for it), and a map load's
    /// until its cover is fully in.
    // A roster restart whose load is not ready at its tick (a fighter met for the first time) comes when it is, the
    // match before running on with its fighters abducted. A map load's match before runs on under the cover.
    fn lab_swap(&mut self, sh: &mut Shell, rolled: LabRoll, map_load: bool) -> Result<LabStep> {
        let Some(config) = self.lab.as_ref().map(|l| l.menu.session.config.clone()) else { return Ok(LabStep::Stay) };
        let same =
            self.lab_next.as_ref().is_some_and(|n| n.config == config && n.rolled == rolled && n.map_load == map_load);
        if !same {
            self.lab_next = Self::lab_load(sh, config, rolled.clone(), map_load);
        }
        let Some(n) = &mut self.lab_next else {
            return self.lab_restart(sh, rolled, map_load, None).map(LabStep::Restart);
        };
        n.asked = true;
        Ok(match self.lab_swap_ready(sh)? {
            Some(carry) => LabStep::Restart(carry),
            None => LabStep::Stay,
        })
    }

    /// The restart asked for, once its load is ready. A load made for a roster or map the menu has since left (the
    /// roster set back to the running one while it loaded) is dropped, never installed; a toggle changed meanwhile
    /// (cooldowns, penalty) does not drop it: the carry takes the menu's config as it is.
    fn lab_swap_ready(&mut self, sh: &mut Shell) -> Result<Option<Box<LabCarry>>> {
        let current = self.lab.as_ref().map(|l| &l.menu.session.config);
        let left = |n: &LabNext| {
            current.is_none_or(|c| {
                c.players != n.config.players
                    || c.selected_map != n.config.selected_map
                    || c.mutators != n.config.mutators
            })
        };
        if self.lab_next.as_ref().is_some_and(|n| n.asked && left(n)) {
            self.lab_next = None;
            return Ok(None);
        }
        let Some(n) = self.lab_next.as_ref().filter(|n| n.asked) else { return Ok(None) };
        // (a map load's match before ends once its cover is fully in: the swap is never seen through it)
        if n.map_load && !self.lab.as_ref().is_some_and(LabHost::covered) {
            return Ok(None);
        }
        if sh.waits_loads() {
            let n = self.lab_next.take().expect("checked above");
            let prepared = n.pending.wait();
            return self.lab_restart(sh, n.rolled, n.map_load, prepared).map(Some);
        }
        let Some(prepared) = self.lab_next.as_mut().and_then(|n| n.pending.take()) else { return Ok(None) };
        let n = self.lab_next.take().expect("checked above");
        self.lab_restart(sh, n.rolled, n.map_load, prepared).map(Some)
    }

    /// TrainGameMode Handle Training Config Updated: the World's same-attack penalty and instant cooldowns follow the
    /// config (read at the next hit and the next ability).
    fn sync_lab_config(&mut self) {
        let Some(lab) = &self.lab else { return };
        crate::match_lab::config_to_world(&mut self.world, lab.config());
    }

    /// labReset: Spawn All Players on the roster as it is: every fighter takes its slot's starting damage and the World
    /// resets (new pawns), the effects and the sounds but the level's cleared.
    fn lab_reset(&mut self, sh: &mut Shell, starting_damage: &[f64]) {
        self.update_lab_bots();
        for (&f, &d) in self.world.players.clone().iter().zip(starting_damage) {
            self.world.fighter_mut(f).stats.starting_damage = mvs_sim::math::narrow(d);
        }
        mvs_sim::world::reset::reset(&mut self.world);
        // (the port's own 3D feel test: back to the 2D plane)
        if self.world.depth3d.is_some() {
            mvs_sim::world::depth3d::enable(&mut self.world);
        }
        // (the controllers are kept and possess the new pawns: BtBot.respawned)
        for bot in self.bots.iter_mut().flatten() {
            bot.respawned();
        }
        self.sync_lab_config();
        self.fx.clear();
        self.poser.reset();
        if let Some(m) = &mut self.match_audio {
            m.lab_reset(self.world.flow.tick, &mut self.calls);
            play(&mut sh.audio, &mut self.calls);
        }
    }

    /// UpdateBotConfigs at Spawn All Players (the oracle's spawnAllPlayers -> setBotEntry, app/match/lab.ts): a bot
    /// whose slot's behaviour changed in the config gets a new controller of it, with the old one's idle flag and
    /// clock; the others are kept.
    fn update_lab_bots(&mut self) {
        let (Some(lab), Some(trees)) = (&self.lab, self.world.bot_trees.clone()) else { return };
        let config = lab.config();
        let slots = crate::lab_setup::lab_slots(config);
        for (i, bot) in self.bots.iter_mut().enumerate() {
            let (Some(old), Some(&slot)) = (bot.as_mut(), slots.get(i)) else { continue };
            let want = config.players[slot].bot_difficulty;
            if want == 0 || self.lab_bot_behaviors.get(i) == Some(&want) {
                continue;
            }
            let mut new = Self::lab_bot_of(&trees, want);
            with_workers(&mut new);
            new.idle = old.idle;
            new.ticks = old.ticks;
            new.now = old.now;
            *old = new;
            if let Some(b) = self.lab_bot_behaviors.get_mut(i) {
                *b = want;
            }
        }
    }

    /// The match ends into the Lab's restart on the roll: the menu, camera and music go with it.
    fn lab_restart(
        &mut self,
        sh: &mut Shell,
        rolled: LabRoll,
        map_load: bool,
        prepared: Option<Box<Prepared>>,
    ) -> Result<Box<LabCarry>> {
        self.keep_level = !map_load;
        self.finish(sh)?;
        let lab = self.lab.take().expect("a Lab match");
        let size = sh.swap.size;
        let camera =
            std::mem::replace(&mut self.cam, MatchCamera::new(&self.world, f64::from(size[0]) / f64::from(size[1])));
        let music = self.match_audio.as_ref().map(MatchAudio::music_flow).unwrap_or_default();
        let toggles = lab.menu.session.toggles;
        let config = lab.menu.session.config.clone();
        let menu = lab.menu;
        Ok(Box::new(LabCarry { config, toggles, camera, music, bot_idle: false, rolled, menu, map_load, prepared }))
    }

    /// A spectator's leave label's frame, painted into `menu_list`; the label goes at the match's end. True when its
    /// leave fade ended: the level is left.
    fn spectator_frame(&mut self, sh: &mut Shell) -> bool {
        let Some(host) = &mut self.spectator else { return false };
        if std::mem::take(&mut self.spectator_over) {
            host.remove(sh);
        }
        let leave = host.frame(sh, self.real);
        if let Some(u) = sh.ui.as_mut() {
            self.menu_list.elements = std::mem::take(&mut u.list.elements);
        }
        leave
    }

    /// The pause menu's frame: the controllers' hold and Escape, the menu's frame painted into `menu_list`. True when
    /// the menu left the match.
    fn pause_frame(&mut self, sh: &mut Shell, f: &Frame) -> bool {
        let keys: Vec<&'static str> = if sh.window.pressed("Escape") { vec!["Escape"] } else { Vec::new() };
        sh.devices.poll();
        let Some(host) = &mut self.pause else { return false };
        // Each controller's pad is its human's device's ('kbm+pad0' the main pad, a pad device
        // its own, the keyboard alone none).
        let down: Vec<bool> = host
            .pause
            .ctrls
            .iter()
            .map(|c| {
                sh.devices
                    .get(c.slot)
                    .and_then(|d| d.pad.as_ref())
                    .is_some_and(|p| p.buttons & (1 << crate::pause::SPECIAL_RIGHT) != 0)
            })
            .collect();
        let kb = host.pause.ctrls.iter().position(|c| sh.devices.get(c.slot).is_some_and(|d| d.keyboard()));
        // CanPause from the countdown card's end (the HUD's onCountdownFinished), or in a tutorial, which has no
        // countdown, from UncontrolTutorialPawn's (pcCanPause).
        if self.ui.as_ref().is_some_and(|u| u.hud.countdown_finished())
            || self.tutorial.as_ref().is_some_and(TutorialHost::pc_can_pause)
        {
            host.pause.can_pause = true;
        }
        // UI_Game Can Pause's tutorial tests and the GameState's skippable step, as they stand at this frame
        if let Some(t) = &self.tutorial {
            host.pause.tutorial_can_pause = t.can_pause();
            host.pause.tutorial_skippable = mvs_sim::modes::tutorial::run::is_skippable(&self.world);
        }
        let tutorial_up = self.tutorial.as_ref().is_some_and(|t| t.screen.active());
        let tick = u32::try_from(self.world.flow.tick).unwrap_or(0);
        let escape_held = sh.window.held("Escape");
        let out = host.frame(sh, &keys, escape_held, &down, kb, tick, f.dt.clamp(0.0, MAX_DT), self.real, tutorial_up);
        // The menu's Skip Step (UI_PauseMenu @9173 -> @5337): the GameState's tutorial actors' BPI_SkipTutorialStep,
        // their step machine's calls to the widgets after it.
        for skip in host.pause.take_tutorial_skips() {
            let from = self.world.events.len();
            match skip {
                crate::pause::TutorialSkip::Step => mvs_sim::modes::tutorial::run::skip_step(&mut self.world),
                crate::pause::TutorialSkip::ToEnd => mvs_sim::modes::tutorial::run::skip_to_end(&mut self.world),
            }
            if let Some(t) = &mut self.tutorial {
                t.take_page_events(&mut self.world, from);
            }
        }
        if let Some(t) = &mut self.tutorial {
            t.input = out.rest;
        }
        // (UIBroker.SetPauseHoldForPlayer: the HUD's UI_IGv3_PauseHold keeps player 0's)
        if let Some(u) = self.ui.as_mut() {
            for &(id, frac) in &out.meters {
                u.hud.pause_hold(i32::try_from(id).unwrap_or(-1), frac);
            }
        }
        if let Some(u) = sh.ui.as_mut() {
            self.menu_list.elements = std::mem::take(&mut u.list.elements);
        }
        out.leave
    }

    /// The match and its results over: left, and where it goes.
    fn over(&mut self, sh: &mut Shell) -> Result<Option<MatchEnd>> {
        // (the port's own) a Waves run left from the pause menu once the sim had settled it, during its end beat:
        // its result is kept
        if let Some(e) = &mut self.waves_end
            && let Some(s) = e.settle(mvs_sim::modes::waves::status(&self.world))
        {
            crate::waves::finish(&mut sh.session, &self.world, &s);
        }
        // (each slot's online id from match.go, before the match's ticks go)
        let peers = match &self.ticks {
            Ticks::Online(o) => o.chat_table().map(|(_, p, _)| p).unwrap_or_default(),
            _ => Vec::new(),
        };
        // (the port's own) a Lab left under a map load's cover: the music faded out under it comes back
        if self.lab.as_ref().is_some_and(|l| l.map_load_active) {
            MatchAudio::map_cover_end(self.world.flow.tick, sh.settings.audio.music, &mut self.calls);
            play(&mut sh.audio, &mut self.calls);
        }
        // a match or a Lab left from its pause menu (Leave Match, the Lab's quit, a level opened from it) lets the pause
        // mix go (UI_LAB_PauseMenu Destruct @2684)
        if self.lab.as_ref().is_some_and(|l| l.control.paused) || self.pause.as_ref().is_some_and(|p| p.pause.paused) {
            MatchAudio::left_paused(self.world.flow.tick, &mut self.calls);
            play(&mut sh.audio, &mut self.calls);
        }
        self.finish(sh)?;
        // (a script's `win` goes on at the screen after the match, once the results are up)
        if let Some(s) = &mut sh.script
            && s.player.waiting() == Some(Gate::Win)
        {
            s.player.release();
        }
        let arcade = matches!(self.kind, MatchKind::Arcade);
        let again = self.gauntlet_next.take();
        let then = match std::mem::take(&mut self.kind) {
            _ if again.is_some() => MatchEnd::Again(again.expect("checked")),
            MatchKind::Custom { lobby } => MatchEnd::Lobby(lobby),
            MatchKind::Default
            | MatchKind::Replay { .. }
            | MatchKind::Lab { .. }
            | MatchKind::LocalPlay
            | MatchKind::Arcade
            | MatchKind::Online { .. }
            | MatchKind::Tutorial
            | MatchKind::Waves { .. }
            | MatchKind::Gauntlet
            | MatchKind::Playback { .. } => MatchEnd::Home,
        };
        if !self.to_results {
            // Unverified: a match left from the pause menu ends the run with nothing
            // saved (the build's backend ruled a left arcade match; not read).
            if arcade {
                sh.session.arcade.leave();
            }
            return Ok(Some(then));
        }
        // (the results screen follows, and the end after it)
        let mut eog = end_of_game(&self.world, self.me, &self.usernames, &peers);
        // An arcade round's end advances the run; the end of game reads the
        // round as it was played.
        if arcade {
            eog.arcade = sh.session.arcade.round_played().cloned();
            let won = eog.players.get(eog.me).is_some_and(|p| p.is_winner);
            let mvs_ui::menu::session::Session { arcade, stats, .. } = &mut sh.session;
            arcade.round_result(won, stats);
        }
        Ok(Some(MatchEnd::Results(Box::new(crate::results::ResultsStart {
            eog,
            then,
            shot: self.results_shot,
            out: self.out.clone(),
        }))))
    }

    /// The frame drawn on the back buffer: the views and camera at the step's alpha, the renderer, the HUD or the
    /// results, the fade, the perf line.
    fn draw(&mut self, sh: &mut Shell, dt: f64) -> Result<()> {
        if let Some(p) = self.seeking() {
            return self.draw_seeking(sh, p);
        }
        if self.lab.is_some() && self.lab_backdrop_draw(sh, dt)? {
            return Ok(());
        }
        let t0 = Instant::now();
        self.label_types(&sh.devices);
        let alpha = if self.fixed() { 1.0 } else { (self.acc / STEP) as f32 };
        let camera = match &self.highlight {
            // (the port's own) the KO cam's director over the rig, as the free camera is (the dev one set aside)
            Some(h) => {
                let tick = f64::from(self.world.flow.tick - 1) + f64::from(alpha);
                let free = self.cam.free.replace(h.director.frame(tick));
                let camera = self.cam.camera(alpha);
                self.cam.free = free;
                camera
            }
            None => self.cam.camera(alpha),
        };
        if self.recorder.is_some() && (self.keep.is_some() || matches!(self.ticks, Ticks::Online(_))) {
            // (the game's view as drawn, the director's frame limit; its lens's fields from the projection's scale)
            let (pivot, dist) = mvs_view::free_cam::pivot_of(&self.cam.game_pov);
            let m = &camera.view_to_clip;
            let (view, tan_half) = (mvs_view::director::GameView { pivot, dist }, [1.0 / m[0][0], 1.0 / m[1][1]]);
            match (&mut self.keep, &self.recorder, &mut self.ticks) {
                (Some(k), Some(r), _) => k.note_view(r.ticks(), view, tan_half),
                // (online, the shown World's ticks stepped: the ticks a re-run of the confirmed line has stepped when
                // it is at the same tick, as `show::prepare` asks for a view; the shown tick, not the confirmed one,
                // because this is the view as the player saw it)
                (None, _, Ticks::Online(o)) => {
                    o.note_view(u32::try_from(self.world.flow.tick).unwrap_or(0), view, tan_half)
                }
                _ => {}
            }
        }
        self.poser.set_camera(self.cam.rig.root, self.cam.rig.pov.up);
        self.poser.present(&self.world, alpha, &mut self.fighters, &mut self.actors);
        let Shell { swap, renderer, perf, audio, ui, settings, .. } = sh;
        let renderer = renderer.as_mut().expect(NO_STORE);
        // (after the camera: what follows its centre as drawn)
        // (the platforms between the same two ticks as the fighters; the views that are the scenery's meshes)
        if self.world.data.stage_key == self.stage_key {
            renderer.platforms_at(f64::from(alpha));
        }
        let places = self.poser.scenery_places();
        for p in places {
            renderer.scenery_place(p.block, p.part, p.shown.as_ref().map(|(v, m)| (*v, *m)));
        }
        // (a part no view places this frame is hidden: the court's ball after its item goes, a Lab reset, the end)
        if !places.iter().any(|p| (p.block, p.part) == ("court", "ball")) {
            renderer.scenery_place("court", "ball", None);
        }
        renderer.scenery_frame(f64::from(alpha), Some(self.cam.rig.center), Some(&mut self.fx.player));
        if let (Some(u), Some(s)) = (&mut self.ui, ui.as_mut()) {
            u.widgets.paint(renderer, &mut s.ui, &mut u.hud_fonts)?;
        }
        self.fx.frame(&self.world, f64::from(alpha));
        // (the modules' frame posts, the scenery's, then the listener at the camera as drawn; none in the KO cam's
        // re-run, which is muted)
        if let Some(m) = &mut self.match_audio
            && self.highlight.is_none()
        {
            m.frame(self.world.flow.tick, &self.cam.rig.pov, &mut self.fx, &mut self.calls);
            play(audio, &mut self.calls);
        }
        self.fx.sounds.clear();
        // (the Lab Tools' Hide Effects: the effects' particles, floor decals and component meshes not drawn, the
        // effects group; a stage's placed decals stay with its scenery)
        let hide_fx = settings.lab.tools_on && self.lab_tools().is_some_and(|t| t.hide_fx);
        if hide_fx {
            renderer.floor_decals.clear();
            renderer.set_component_meshes(&mvs_render::cmesh::ComponentMeshes::default());
        } else {
            renderer.floor_decals = self.fx.decals().to_vec();
            renderer.set_component_meshes(&self.fx.components);
        }
        // (the FreeForAll shrink, and a reset world's box)
        renderer.set_blast_box(&self.world.stage.blast);
        let forward = [0, 1, 2].map(|i| camera.translated_world_to_view[i][2]);
        self.fx.player.set_view(camera.origin, forward);
        let t1 = Instant::now();
        perf.section("views", ms(t0, t1));
        let (game, real) = if self.fixed() {
            let t = f64::from(self.world.flow.tick) * STEP;
            (self.fx.player.game_time(), t)
        } else {
            // The materials' time is the particle player's clock (a step per tick) plus the frame's part of a step, so
            // it moves smoothly between ticks.
            (self.fx.player.game_time() + self.acc, self.real)
        };
        renderer.lava_at = lava_at(&self.world, alpha, game as f32);
        renderer.wind_at = wind_at(&self.world, alpha, game as f32);
        renderer.hole_at = hole_at(&self.world, alpha, game as f32);
        renderer.flood_at = flood_at(&self.world, alpha, game as f32);
        renderer.winter_at = winter_at(&self.world, alpha, game as f32);
        // (the port's own weather, on the ticks' clock; the player's switch read each frame: a look switched on mid
        // match loads then)
        renderer.weather_at = None;
        if let Some(w) = &mut self.weather
            && settings.weather.effects
            && w.load(renderer)
        {
            renderer.weather_at = Some(w.at(self.world.flow.tick, alpha));
            renderer.set_rave_tier(w.tier.tier());
        }
        // (its sound follows the look drawn, posted at the next frame's audio)
        if let Some(m) = &mut self.match_audio {
            m.set_weather(renderer.weather_at, &self.stage_key, settings.weather.effects);
        }
        let input = FrameInput {
            #[allow(clippy::cast_sign_loss)]
            tick: self.world.flow.tick.max(0) as u32,
            alpha,
            time: FrameTime { game: game as f32, real: real as f32, delta: dt as f32 },
            camera: &camera,
            fighters: &self.fighters,
            actors: &self.actors,
            events: &self.events,
        };
        let back = swap.back_buffer();
        let particles = if hide_fx { None } else { Some(&mut self.fx.player) };
        // (the port's own) a watcher catching up draws its cover alone (over the HUD's place)
        let covered = match &self.ticks {
            Ticks::Online(o) => o.catching_up(),
            _ => None,
        };
        let times = if covered.is_some() {
            mvs_render::FrameTimes::default()
        } else {
            renderer.draw(&input, particles, Some(back))?
        };
        let t2 = Instant::now();
        perf.section("render", ms(t1, t2));
        perf.gpu(times.gpu, &times.passes);
        // (a Rave's tier follows the GPU's frames, drawn ones only)
        if covered.is_none()
            && renderer.weather_at.is_some()
            && let Some(w) = &mut self.weather
        {
            w.frame_drawn(dt, times.gpu);
        }
        let fixed = self.fixed();
        let (Some(u), Some(s)) = (&mut self.ui, ui.as_mut()) else { return Ok(()) };
        s.list.clear();
        let size = swap.size;
        let (gpu, assets) = (renderer.gpu(), renderer.assets());
        let fonts = {
            // Per HUD pawn (the players by index, then the mode pawns bound to a slot after the start): a detached
            // pawn's place, or one the World no longer holds, has none.
            let n = u.hud.pawns().len();
            let mut bottom = Vec::with_capacity(n);
            let mut top = Vec::with_capacity(n);
            let mut ghosts = Vec::with_capacity(n);
            for (k, id) in u.hud.pawns().iter().enumerate() {
                let Some(f) = id.and_then(|id| self.world.by_id(id)) else {
                    bottom.push(None);
                    top.push(None);
                    ghosts.push(false);
                    continue;
                };
                // (the port's own Ghosts: a fighter hidden from this screen has no tag over it and no pop texts)
                let hidden = self.poser.ghost(&self.world, f) == mvs_view::ghost::Ghost::Hidden;
                ghosts.push(hidden);
                let p = self.poser.hud_point(&self.world, f, alpha).filter(|_| !hidden);
                let (zb, zt) = match self.ui_z.get(k) {
                    Some(&z) => z,
                    None => {
                        let key = self.world.names.str(self.world.fighter(f).ch);
                        (widget_z(&self.world.data, key, "Bottom"), widget_z(&self.world.data, key, "Top"))
                    }
                };
                bottom.push(p.map(|p| anchor(&camera, size, &p, zb)));
                top.push(p.map(|p| anchor(&camera, size, &p, polymorph_top(&self.world, f, &p).unwrap_or(zt))));
            }
            let items: Vec<(i32, [f64; 3])> = self
                .world
                .actors
                .items
                .iter()
                .map(|(_, it)| {
                    let a = f64::from(alpha);
                    (
                        it.seq,
                        [
                            0.0,
                            -(f64::from(it.prev_x) + f64::from(it.x - it.prev_x) * a),
                            f64::from(it.prev_y) + f64::from(it.y - it.prev_y) * a,
                        ],
                    )
                })
                .collect();
            let seated: Vec<bool> = (0..self.world.players.len()).map(|i| sh.devices.get(i).is_some()).collect();
            let skillshots = Self::skillshots(&self.world, &seated, matches!(self.ticks, Ticks::Online(_)), alpha);
            let frame = HudFrame {
                size,
                hud_time: self.hud_time + self.acc,
                real,
                bottom: &bottom,
                top: &top,
                ghosts: &ghosts,
                camera: &camera,
                items: &items,
                skillshots: &skillshots,
                round_time_remaining: f64::from(self.world.round_time_remaining()),
                hold: false,
            };
            match covered {
                Some(p) => mvs_ui::hud::catch_up::draw(size, TOP_LAYER - 5, p, &mut u.hud_fonts, &mut s.list),
                // (the port's own) a highlight's re-run has no HUD: the KO cam's tag or the play of the match's card,
                // and the skip hint instead
                None => match &self.highlight {
                    Some(h) => {
                        let t = self.real - h.began;
                        let (fonts, list) = (&mut u.hud_fonts, &mut s.list);
                        match &h.shown {
                            Shown::KoCam => {
                                let slow =
                                    h.out.is_none() && crate::highlight::show::speed(h.playback.ticks(), h.ko) < 1.0;
                                mvs_ui::hud::highlight::draw_ko_cam_tag(size, TOP_LAYER - 5, t, slow, fonts, list)
                            }
                            Shown::Play(card) => {
                                mvs_ui::hud::highlight::draw_play_card(size, TOP_LAYER - 5, t, card, fonts, list);
                            }
                        }
                        mvs_ui::hud::highlight::draw_skip_hint(
                            size,
                            TOP_LAYER - 5,
                            t,
                            None,
                            &mut u.hud_fonts,
                            &mut s.list,
                        );
                    }
                    None => u.hud.draw(&frame, &mut u.hud_fonts, &mut s.list),
                },
            }
            // (the port's own) an online match's away plates and "Reconnecting...", over the HUD
            if let Ticks::Online(o) = &self.ticks
                && covered.is_none()
            {
                let (away, left) = o.away();
                if !away.is_empty() || left.is_some() {
                    let hud = &u.hud;
                    let slot_rect = |p: usize| hud.slot_rect(p);
                    let o = AwayOverlay { size, layer: TOP_LAYER - 5, slot_rect: &slot_rect };
                    mvs_ui::hud::away::draw(&o, &away, left, &mut u.hud_fonts, &mut s.list);
                }
            }
            // (the port's own) the chat's bubbles at the scoreboard's slots and its box, over the HUD
            if let Some(c) = &mut self.chat {
                let hud = &u.hud;
                let slot_rect = |p: usize| hud.slot_rect(p);
                // Unverified: the caret blinks 500 ms on, 500 ms off (Chromium's text field; chat.css sets none).
                #[allow(clippy::cast_possible_truncation)]
                let caret = (real * 2.0).floor() as i64 % 2 == 0;
                let o = ChatOverlay {
                    size,
                    layer: TOP_LAYER - 3,
                    bottom: settings.ui.hud_position_bottom,
                    slot_rect: &slot_rect,
                    caret,
                };
                c.draw(&o, real * 1e3, &mut u.hud_fonts, &mut s.list);
            }
            // UI_Game's posts (PF_Post_Global_Event)
            let sounds = u.hud.take_sounds();
            if let Some(m) = &mut self.match_audio
                && self.highlight.is_none()
            {
                m.hud_sounds(self.world.flow.tick, sounds, &mut self.calls);
                play(audio, &mut self.calls);
            }
            &mut u.hud_fonts
        };
        // The Lab Tools: the HUD hidden, the sim's shapes over the match.
        if self.lab.is_some() && settings.lab.tools_on {
            if self.lab.as_ref().and_then(|l| l.menu.tools.as_ref()).is_some_and(|t| t.hide_hud) {
                s.list.clear();
            }
            let at: Vec<_> = self.world.players.iter().map(|&f| self.poser.hud_point(&self.world, f, alpha)).collect();
            if let Some(t) = self.lab.as_mut().and_then(|l| l.menu.tools.as_mut()) {
                let mut o = crate::shapes::Overlay {
                    canvas: mvs_ui::canvas::Canvas {
                        camera: &camera,
                        size,
                        list: &mut s.list,
                        fonts: &mut *fonts,
                        layer: TOP_LAYER - 1,
                    },
                    at: &at,
                    alpha: f64::from(alpha),
                };
                let show = t.show;
                crate::shapes::draw(&mut o, &mut t.shapes, &mut self.world, &show);
            }
        }
        // (the port's own) a Gauntlet run's held screen over the HUD: the blurred World, the draft or the end text
        if let Some(g) = &self.gauntlet
            && self.gauntlet_screen != crate::gauntlet::Screen::None
            && let Some(status) = mvs_sim::modes::gauntlet::status(&self.world)
        {
            g.draw(self.gauntlet_screen, &status, size, TOP_LAYER - 8, &u.hud.clock_style(), fonts, &mut s.list);
        }
        // (the port's own) the pause menu of a Gauntlet run shows the build beside it
        if self.gauntlet.is_some()
            && self.pause.as_ref().is_some_and(|p| p.pause.paused)
            && let Some(status) = mvs_sim::modes::gauntlet::status(&self.world)
        {
            mvs_ui::menu::gauntlet::draw_build_list(
                size,
                TOP_LAYER - 9,
                &status.build,
                &u.hud.clock_style(),
                fonts,
                &mut s.list,
            );
        }
        // (the port's own) a replay's controls: the HUD hidden with the bar, the bar over the HUD and the fade
        if let Some(c) = &self.controls {
            if c.hidden {
                s.list.clear();
            }
            let from = s.list.elements.len();
            if c.bar_shown()
                && let Ticks::File(p) = &self.ticks
            {
                let bar = c.bar(p.ticks(), p.length(), p.drifted.is_some());
                mvs_ui::hud::replay_bar::draw(size, TOP_LAYER + 2, &bar, &u.hud.clock_style(), fonts, &mut s.list);
            }
            self.held_bar = from..s.list.elements.len();
        }
        // PreTravel's fade to black, over everything; (the port's own) the KO cam's in from black and out to it.
        let fade = match &self.highlight {
            Some(h) => {
                let into = 1.0 - ((self.real - h.began) / FADE).clamp(0.0, 1.0);
                Some(h.out.map_or(into, |t| ((self.real - t) / FADE).clamp(0.0, 1.0).max(into)))
            }
            None => self.fade_start.map(|t| ((real - t) / FADE).clamp(0.0, 1.0)),
        };
        if let Some(a) = fade {
            let geometry = PaintGeometry { size: size.map(f64::from), transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] };
            let el = BoxEl { geometry, tint: [0.0, 0.0, 0.0, a], uv: [0.0, 0.0, 1.0, 1.0], ..BoxEl::default() };
            s.list.push(TOP_LAYER, None, DrawEffects::NONE, Element::Box(el));
        }
        // `stat fps`'s line (Show Framerate) and an online match's ping line; not on a held clock's pictures (an online
        // match runs on the wall clock: its pictures are never compared)
        let online = matches!(self.ticks, Ticks::Online(_));
        let held = !online && (!self.shots.is_empty() || (matches!(self.ticks, Ticks::Replay(_)) && !self.real_pace));
        let fps = crate::fps::line(settings.graphics.show_fps && !held, perf.readout.as_ref());
        let ping = match &self.ticks {
            Ticks::Online(o) if !held => crate::fps::ping_line(o.ping()),
            _ => None,
        };
        // (over the Lab's or the pause menu when one is up: it is drawn after the HUD)
        if self.menu_list.elements.is_empty() {
            crate::fps::draw(&mut s.list, fonts, size, TOP_LAYER + 1, fps.as_ref(), ping.as_ref());
        } else {
            let at = crate::fps::LAYER;
            crate::fps::draw(&mut self.menu_list, &mut s.menu_fonts, size, at, fps.as_ref(), ping.as_ref());
        }
        let t3 = Instant::now();
        perf.section("hud", ms(t2, t3));
        // The UI materials' View time is the frame's real time.
        s.ui.time = Some(real);
        // (a held clock's pictures wait for their pictures)
        s.ui.stream_pictures = !fixed;
        s.timer.begin_frame(gpu);
        s.ui.draw(gpu, assets, fonts, &s.list, back)?;
        if let Some(t) = &self.tutorial
            && !t.list.elements.is_empty()
        {
            s.ui.draw(gpu, assets, &mut s.menu_fonts, &t.list, back)?;
        }
        if !self.menu_list.elements.is_empty() {
            s.ui.draw(gpu, assets, &mut s.menu_fonts, &self.menu_list, back)?;
        }
        s.timer.mark(gpu, "ui");
        s.timer.end_frame(gpu);
        if let Some(m) = s.timer.read(gpu) {
            for (n, v) in m {
                perf.gpu_pass(n, v);
            }
        }
        perf.section("ui", ms(t3, Instant::now()));
        Ok(())
    }

    /// (the port's own) The stage select's backdrop in the Lab: its frame, and once it has taken the match's level its
    /// stage drawn in the match's place (black while it has none) with the Lab's menu over it. True: the frame is
    /// drawn.
    fn lab_backdrop_draw(&mut self, sh: &mut Shell, dt: f64) -> Result<bool> {
        let Some(lab) = &mut self.lab else { return Ok(false) };
        let b = self.lab_backdrop.get_or_insert_with(Default::default);
        let out = b.frame(sh, &mut lab.menu.screen.view, lab.menu.clock, dt);
        if out.took {
            lab.control.take_level();
        }
        if out.resume {
            lab.resume_due = true;
        }
        if !b.taken() {
            return Ok(false);
        }
        let Shell { swap, renderer, perf, ui, settings, .. } = sh;
        let renderer = renderer.as_mut().expect(NO_STORE);
        let back = swap.back_buffer();
        let [w, h] = swap.size;
        // (`stat fps`'s line over the Lab's menu as over the match; not on a shot's picture)
        if let Some(s) = ui.as_mut()
            && !self.menu_list.elements.is_empty()
        {
            let fps = crate::fps::line(settings.graphics.show_fps && self.shots.is_empty(), perf.readout.as_ref());
            crate::fps::draw(&mut self.menu_list, &mut s.menu_fonts, swap.size, crate::fps::LAYER, fps.as_ref(), None);
        }
        let aspect = f64::from(w.max(1)) / f64::from(h.max(1));
        let drawn = b.drawing()
            && match b.draw(renderer, back, aspect) {
                Ok(t) => {
                    perf.gpu(t.gpu, &t.passes);
                    true
                }
                Err(e) => {
                    eprintln!("mvs: the stage select's backdrop: {e}");
                    b.lost(renderer);
                    false
                }
            };
        if !drawn && let Some(rtv) = &back.rtv {
            // SAFETY: a render target view of the swap chain's back buffer, on this device's context.
            unsafe { renderer.gpu().ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 1.0]) };
        }
        if let Some(s) = ui.as_mut()
            && !self.menu_list.elements.is_empty()
        {
            s.ui.time = Some(self.real);
            s.ui.draw(renderer.gpu(), renderer.assets(), &mut s.menu_fonts, &self.menu_list, back)?;
        }
        Ok(true)
    }

    /// The back buffer of the shot's tick written as `<out>/shot-<tick>.png`.
    fn shot(&mut self, sh: &mut Shell) -> Result<()> {
        let tick = self.shots.remove(0);
        let px = sh.renderer.as_ref().expect(NO_STORE).read_back(sh.swap.back_buffer())?;
        let [w, h] = sh.swap.size;
        let path = self.out.join(format!("shot-{tick}.png"));
        mvs_render::image::write_png(&path, w, h, &px).map_err(Error::Match)?;
        eprintln!("mvs: {}", path.display());
        Ok(())
    }

    /// The match left: the pads' motors off, a replay's trace written (to `--trace-out` only).
    fn finish(&mut self, sh: &mut Shell) -> Result<()> {
        self.rumble.stop_all(&mut sh.devices);
        // (the Lab's stage select backdrop ends before the next match sets its stage)
        if let (Some(b), Some(r)) = (&mut self.lab_backdrop, &mut sh.renderer) {
            b.leave(r);
        }
        if let Some(r) = &mut sh.renderer {
            r.weather_at = None;
            r.winter_at = None;
        }
        // (the scenery's blocks hand back what they took, before the effects end; a Lab fighter change keeps the
        // level, the scenery outliving the match)
        // The scenery ends at every match end but a Lab fighter change (the renderer's set_stage rebuilds it for every
        // match).
        if !self.keep_level
            && std::mem::take(&mut sh.scenery_open)
            && let Some(r) = &mut sh.renderer
        {
            r.scenery_end(Some(&mut self.fx.player));
        }
        // (the actors' effects and the modules' ends)
        self.fx.end(&self.world);
        // (a kept level's particle player goes on into the next match with the level's systems alone, whose ids the
        // scenery's blocks hold)
        if self.keep_level
            && sh.scenery_open
            && let Some(store) = sh.store()
        {
            let kept = self.fx.keep_level(store)?;
            sh.kept_level = Some(kept);
        }
        if let Some(m) = &mut self.match_audio {
            m.end(self.world.flow.tick, self.keep_level, &mut self.calls);
            play(&mut sh.audio, &mut self.calls);
        }
        self.write_replay();
        let ticks = std::mem::replace(&mut self.ticks, Ticks::Local);
        if let Ticks::Online(o) = ticks {
            o.finish();
            return Ok(());
        }
        if let Ticks::File(mut p) = ticks {
            eprintln!("mvs: replay: {}", p.verdict(&mut self.world));
            return Ok(());
        }
        if let Ticks::Replay(r) = ticks
            && let Some((path, out)) = r.out
        {
            let mut header = r.trace.header.clone();
            header.source = serde_json::json!({ "writer": "mvs" });
            std::fs::write(&path, out.finish(header)).map_err(|e| Error::Match(format!("{}: {e}", path.display())))?;
            eprintln!("mvs: {} ({} ticks)", path.display(), r.next);
        }
        Ok(())
    }
}

impl MatchLoop {
    /// (the port's own) A replay's controls' frame: the window's input (a script's keys too) read into asks and done,
    /// the seek under way stepped for at most SEEK_BUDGET of the frame, the presentation made again once it lands.
    /// True: the player left.
    fn replay_frame(&mut self, sh: &mut Shell, dt: f64) -> Result<bool> {
        use crate::replay::controls::{Ask, Controls};
        let mut input = crate::pause::menu_input(sh, true);
        if let Some(s) = sh.script.as_mut() {
            input.append(&mut s.match_input);
        }
        let size = sh.swap.size;
        let Some(c) = &mut self.controls else { return Ok(false) };
        let asks = c.frame(&input, dt, size);
        let Ticks::File(p) = &self.ticks else { return Ok(false) };
        let (mut tick, length) = (p.seek.map_or(p.ticks(), |s| s.to), p.length());
        // (the frame's seeks come to one: each moves the tick the one seek goes to, from where the last left it)
        let mut ended = self.controls.as_ref().is_some_and(|c| c.ended);
        let mut target = None;
        for ask in asks {
            match ask {
                Ask::Leave => return Ok(true),
                // (at the end, play goes again from the start)
                Ask::Toggle if ended => {
                    (tick, ended, target) = (0, false, Some(0));
                    if let Some(c) = &mut self.controls {
                        c.paused = false;
                    }
                }
                ask => {
                    if let Some(to) = Controls::target(ask, tick, length) {
                        (tick, ended, target) = (to, to >= length, Some(to));
                    }
                }
            }
        }
        self.seek_quiet = if target.is_some() { 0.0 } else { self.seek_quiet + dt };
        if let Some(to) = target {
            self.seek(sh, to)?;
        }
        // (the pointer shows with the bar, to take the timeline)
        let shown = self.controls.as_ref().is_some_and(Controls::bar_shown);
        sh.window.set_cursor_hidden(!shown);
        self.seek_frame(sh)?;
        Ok(false)
    }

    /// (the port's own) How far the replay's seek under way has come (0 to 1); None with none. A seek that has landed
    /// is still under way (1) while its presentation waits for the seeks to settle.
    fn seeking(&self) -> Option<f64> {
        match &self.ticks {
            Ticks::File(p) => p
                .seek
                .map(|s| {
                    let (done, all) = (p.ticks().saturating_sub(s.from), s.to.saturating_sub(s.from).max(1));
                    f64::from(done) / f64::from(all)
                })
                .or(self.reshow.then_some(1.0)),
            _ => None,
        }
    }

    /// (the port's own) A seek of the replay to tick `to` begun: what is shown of the World now ends (the effects, the
    /// sounds but the level's ambience, the rumble), the World and the bots are put back to the kept World before it
    /// when it is behind, and the steps on to it go on in `seek_frame`.
    fn seek(&mut self, sh: &mut Shell, to: u32) -> Result<()> {
        let Ticks::File(p) = &self.ticks else { return Ok(()) };
        if p.seek.is_none() && to == p.ticks() {
            return Ok(());
        }
        let ended = to >= p.length();
        if p.seek.is_none() && !self.reshow {
            // (a seek under way, or landed and not yet shown, has ended them already)
            let seed = p.file.header.seed;
            self.rumble.stop_all(&mut sh.devices);
            self.fx_again(sh, seed)?;
            if let Some(m) = &mut self.match_audio {
                m.lab_reset(self.world.flow.tick, &mut self.calls);
                play(&mut sh.audio, &mut self.calls);
            }
        }
        let Ticks::File(p) = &mut self.ticks else { return Ok(()) };
        p.seek_to(&mut self.world, &mut self.bots, to);
        self.reshow = true;
        self.events.clear();
        self.fade_start = None;
        if let Some(c) = &mut self.controls {
            c.ended = ended;
        }
        Ok(())
    }

    /// (the port's own) The replay's seek under way stepped headless for at most SEEK_BUDGET (its hashes compared, its
    /// events dropped); once it lands and no seek has been asked for SEEK_SETTLE, the presentation made again on the
    /// World as it is (`reshow`): a burst of skips (a key held or pressed fast) makes it once, at the burst's end.
    fn seek_frame(&mut self, sh: &mut Shell) -> Result<()> {
        let Ticks::File(p) = &mut self.ticks else { return Ok(()) };
        if p.seek.is_none() && !self.reshow {
            return Ok(());
        }
        let t0 = Instant::now();
        while p.seek.is_some() && t0.elapsed() < SEEK_BUDGET {
            p.seek_steps(&mut self.world, &mut self.bots, &mut self.inputs, 30);
        }
        self.seek_ms += t0.elapsed().as_secs_f64() * 1e3;
        if p.seek.is_some() || self.seek_quiet < SEEK_SETTLE {
            return Ok(());
        }
        self.reshow(sh)
    }

    /// (the port's own) After a replay's seek, what is shown of the match made again on the World as it is, as a
    /// match's load makes it: the views, the camera, the effects (begun at the seek), the HUD with the scores and lives
    /// the World holds; the frame's events and the clock's part of a step dropped.
    // Deviation: the scenery's blocks, the music and the weather's look go on through a seek on their own clocks (a
    // load begins them anew); the HUD's ability cooldowns and timed texts start empty and fill from the next events.
    fn reshow(&mut self, sh: &mut Shell) -> Result<()> {
        let t0 = Instant::now();
        self.show_again(sh)?;
        self.reshow = false;
        eprintln!(
            "mvs: replay: at tick {} ({:.0} ms stepping, {:.0} ms shown again)",
            self.world.flow.tick,
            std::mem::take(&mut self.seek_ms),
            ms(t0, Instant::now())
        );
        Ok(())
    }

    /// (the port's own) What is shown of the match made again on the World as it is (`reshow`, the KO cam's re-run).
    fn show_again(&mut self, sh: &mut Shell) -> Result<()> {
        let store = sh.store().ok_or_else(|| Error::Match(NO_STORE.into()))?;
        let prefs = view_prefs(&sh.settings.ui);
        self.poser = ViewPoser::new_local(store, &self.world, self.me, false, &prefs)?;
        let free = self.cam.free.take();
        let size = sh.swap.size;
        self.cam = MatchCamera::new(&self.world, f64::from(size[0]) / f64::from(size[1]));
        self.cam.free = free;
        self.fighters.clear();
        self.actors.clear();
        self.events.clear();
        self.acc = 0.0;
        // (the effects begun anew never saw the mode pawns that left before this tick: their colours, for what they
        // own that is still in the World)
        self.fx.know_gone_pawns(&self.world);
        if let (Some(u), Some(s)) = (&mut self.ui, &sh.ui) {
            let bundle = mvs_ui::bundle::Bundle::load(store, "hud")?;
            let setup = hud_setup(&hud_inputs(sh, &self.kind), &self.world, self.me, false, &self.usernames);
            u.hud = Hud::new(&bundle, &s.text, &self.world, &setup)?;
            // (its versus card as far on as the replay has played: over, past the match's first seconds)
            if let Ticks::File(p) = &self.ticks {
                u.hud.start_card(self.real - f64::from(p.ticks()) * STEP);
            }
            u.hud.set_waves(mvs_sim::modes::waves::status(&self.world).map(|s| crate::waves::hud_of(&s)));
            u.hud.set_gauntlet(
                mvs_sim::modes::gauntlet::status(&self.world).map(|s| crate::gauntlet::hud_of(&s, &self.world)),
            );
            u.hud.set_wheel(crate::wheel::hud(&self.world));
            u.hud.observe(&self.world, &score_events(&self.world), self.hud_time, self.real);
            let _ = u.hud.take_sounds();
        }
        Ok(())
    }

    /// (the port's own) The effects ended (the actors' and the modules'), the level's going on in new ones of the
    /// match's `seed`: a seek's, the KO cam's rewind and its end.
    fn fx_again(&mut self, sh: &mut Shell, seed: i32) -> Result<()> {
        self.fx.end(&self.world);
        let store = sh.store().ok_or_else(|| Error::Match(NO_STORE.into()))?;
        let kept = self.fx.keep_level(store)?;
        let (snowy, team_skins) = (self.fx.snowy, self.fx.team_skins);
        #[allow(clippy::cast_sign_loss)]
        let seed = seed as u32;
        self.fx = Fx::resume_level(store, seed, kept)?;
        self.fx.set_local(self.me, false);
        (self.fx.snowy, self.fx.team_skins) = (snowy, team_skins);
        Ok(())
    }

    /// (the port's own) The frame while a replay's seek steps on and settles: the last drawn frame held (the match's
    /// picture and its UI as they were), the bar drawn anew at the spot the seek goes to, and a long seek's plate of
    /// how far it has come. Nothing covers the match.
    fn draw_seeking(&mut self, sh: &mut Shell, progress: f64) -> Result<()> {
        let Shell { swap, renderer, ui, .. } = sh;
        let renderer = renderer.as_mut().expect(NO_STORE);
        let (Some(u), Some(s)) = (&mut self.ui, ui.as_mut()) else { return Ok(()) };
        let size = swap.size;
        renderer.draw_held(swap.back_buffer())?;
        let mut bar_list = mvs_ui::element::ElementList::default();
        if let (Some(c), Ticks::File(p)) = (&self.controls, &self.ticks) {
            let style = u.hud.clock_style();
            if c.bar_shown() {
                let bar = c.bar(p.seek.map_or(p.ticks(), |s| s.to), p.length(), p.drifted.is_some());
                mvs_ui::hud::replay_bar::draw(size, TOP_LAYER + 2, &bar, &style, &mut u.hud_fonts, &mut bar_list);
            }
            if p.seek.is_some() && self.seek_ms >= SEEK_SAID_MS {
                let fonts = &mut u.hud_fonts;
                mvs_ui::hud::replay_bar::draw_seeking(size, TOP_LAYER + 2, progress, &style, fonts, &mut bar_list);
            }
        }
        // (the list is the last drawn frame's: the bar's elements make way for the new ones)
        let len = s.list.elements.len();
        let at = self.held_bar.start.min(len)..self.held_bar.end.min(len);
        self.held_bar = at.start..at.start + bar_list.elements.len();
        s.list.elements.splice(at, bar_list.elements);
        s.ui.time = Some(self.real);
        s.ui.draw(renderer.gpu(), renderer.assets(), &mut u.hud_fonts, &s.list, swap.back_buffer())?;
        Ok(())
    }

    /// (the port's own) The match's replay written off the frame (once: at its end or its leave). An online match's
    /// is its confirmed line, taken before the session goes.
    fn write_replay(&mut self) {
        let _ = self.take_replay(false);
    }

    /// `write_replay`, and the replay written when `keep` (the KO cam re-runs its inputs).
    fn take_replay(&mut self, keep: bool) -> Option<crate::replay::file::ReplayFile> {
        let r = self.recorder.take()?;
        let line = match &self.ticks {
            Ticks::Online(o) => Some(o.line()),
            _ => None,
        };
        let folder = r.folder().to_path_buf();
        let f = r.finish(&self.world, line)?;
        let kept = keep.then(|| f.clone());
        crate::replay::record::write(f, folder);
        kept
    }
}

impl MatchLoop {
    /// (the port's own) The highlights at Travel: the replay written as at any end, the dry runs of the last seconds
    /// (`highlight::show::prepare`) and of the best moment (`prepare_play`), then the first of them shown
    /// (`highlight_show`), the play of the match kept for after the KO cam. With no match-winning ring-out (a time
    /// up, a leave) no KO cam, and the play of the match alone; with no moment, the KO cam's own moment, or a re-run
    /// that is not the match, no play of the match: one `mvs:` line each, and the results as ever when neither shows.
    fn highlight_begin(&mut self, sh: &mut Shell) -> Result<()> {
        use crate::highlight::show::{LEAD, PLAY_LEAD, SLOW_BEFORE};
        let Some(keep) = self.keep.take() else { return Ok(()) };
        if keep.saves > 0 {
            eprintln!(
                "mvs: highlights: {} saves, {:.3} ms each; {} pinned",
                keep.saves,
                keep.save_s * 1e3 / f64::from(keep.saves),
                keep.pins
            );
        }
        let Some(file) = self.take_replay(true) else {
            eprintln!("mvs: highlights: none (no replay of the match)");
            return Ok(());
        };
        let t0 = Instant::now();
        // (the game camera's distance at the shown part's start; where the keep holds none, the one drawn last)
        let last_dist = mvs_view::free_cam::pivot_of(&self.cam.game_pov).1;
        let ko = if self.shown.ko_cam {
            let dist = keep
                .win()
                .and_then(|w| keep.view(w.tick.saturating_sub(SLOW_BEFORE + LEAD)))
                .map_or(last_dist, |v| v.dist);
            crate::highlight::show::prepare(&file, &keep, dist)
                .map_err(|why| eprintln!("mvs: ko cam: none ({why})"))
                .ok()
        } else {
            None
        };
        let play = if self.shown.play {
            let dist = keep
                .play()
                .and_then(|(m, p)| p.view(m.first.saturating_sub(PLAY_LEAD).max(p.kept.tick)))
                .map_or(last_dist, |v| v.dist);
            let moment = keep.play().map(|(m, _)| m);
            // (the KO cam's own moment: its victim, ending within the KO cam's re-run, whoever hit it)
            let own = |k: &crate::highlight::show::Rerun| {
                moment.is_some_and(|m| k.victim == m.victim && (k.start..=k.end).contains(&m.end()))
            };
            match crate::highlight::show::prepare_play(&file, &keep, dist) {
                Ok(_) if ko.as_ref().is_some_and(own) => {
                    eprintln!("mvs: play of the match: none (the KO cam's own moment)");
                    None
                }
                Ok(r) => Some(r),
                Err(why) => {
                    eprintln!("mvs: play of the match: none ({why})");
                    None
                }
            }
        } else {
            None
        };
        let moment = keep.play().map(|(m, _)| m);
        let play = play.map(|r| {
            let card = self.play_card(sh, r.hitter, moment.as_ref());
            (r, Shown::Play(Box::new(card)))
        });
        let first = match ko {
            Some(k) => {
                self.next_highlight = play.map(Box::new);
                (k, Shown::KoCam)
            }
            None => match play {
                Some(p) => p,
                None => return Ok(()),
            },
        };
        self.rumble.stop_all(&mut sh.devices);
        self.highlight_show(sh, first.0, first.1, t0)
    }

    /// (the port's own) A highlight's re-run shown: the live World and bots set aside, the re-run's in their place,
    /// what is shown made again on them, and `Phase::Highlight`. `t0` when its dry runs began.
    fn highlight_show(
        &mut self,
        sh: &mut Shell,
        r: crate::highlight::show::Rerun,
        shown: Shown,
        t0: Instant,
    ) -> Result<()> {
        let dry = ms(t0, Instant::now());
        self.fx_again(sh, r.playback.file.header.seed)?;
        let crate::highlight::show::Rerun { playback, world, bots, path, start, ko, end, .. } = r;
        let live_world = std::mem::replace(&mut self.world, world);
        let live_bots = std::mem::replace(&mut self.bots, bots);
        self.show_again(sh)?;
        self.fade_start = None;
        eprintln!(
            "mvs: {}: ticks {start}..{end}, the key tick {ko} at {:.0?} cm, the game camera {:.0} cm out ({dry:.0} ms \
             dry run, {:.0} ms shown again)",
            shown.what(),
            path.blast,
            path.game_dist,
            ms(t0, Instant::now()) - dry
        );
        let (director, shot) = match shown {
            Shown::KoCam => (mvs_view::director::Director::new(path), self.ko_cam_shot.is_some()),
            Shown::Play { .. } => (mvs_view::director::Director::moment(path), self.play_shot.is_some()),
        };
        self.highlight = Some(Box::new(Highlight {
            shown,
            playback,
            director,
            ko,
            end,
            live_world,
            live_bots,
            began: self.real,
            out: None,
            pads: Vec::new(),
            shot,
        }));
        self.phase = Phase::Highlight;
        Ok(())
    }

    /// (the port's own) The play of the match's card for the fighter `id` and its `moment`: the player's name, the
    /// fighter's display name, the combo's damage and its ring-out, in the colour of the player's team.
    fn play_card(
        &self,
        sh: &Shell,
        id: Option<i32>,
        moment: Option<&crate::highlight::pick::Moment>,
    ) -> mvs_ui::hud::highlight::PlayCard {
        let i = id.and_then(|h| usize::try_from(h).ok());
        let key = i
            .and_then(|i| self.world.players.get(i))
            .map(|&f| self.world.names.str(self.world.fighter(f).ch).to_owned())
            .unwrap_or_default();
        let fighters = crate::lab_setup::fighters_of(sh);
        let fighter = match fighters.get(&key) {
            Some(f) if !f.display_name.is_empty() => f.display_name.clone(),
            _ => mvs_protocol::lobby_rules::bot_name(&key),
        };
        let combo = moment.map(|m| (m.damage, m.ko.is_some()));
        let color = i.and_then(|i| self.ui.as_ref().and_then(|u| u.hud.player_color(i)));
        let color = color.unwrap_or([0.12, 0.44, 0.88, 1.0]);
        mvs_ui::hud::highlight::PlayCard::new(self.player_name(sh, id), &fighter, combo, color)
    }

    /// (the port's own) The play of the match's card's name for the fighter `id`: its player's name; for a bot
    /// without one the game's "BOT" text (the pre-match screen's), for this game's own unnamed player the local
    /// player's word.
    fn player_name(&self, sh: &Shell, id: Option<i32>) -> String {
        use mvs_ui::menu::screens::pre_match::widget::TEXT_BOT_NAME;
        let Some(i) = id.and_then(|h| usize::try_from(h).ok()) else { return String::new() };
        let bot = self.world.setup.players.get(i).is_some_and(|p| p.bot);
        match self.usernames.get(i).filter(|n| !n.is_empty()) {
            Some(n) => n.clone(),
            None if bot => sh.ui.as_ref().and_then(|u| u.text.get("", TEXT_BOT_NAME)).unwrap_or_default().to_owned(),
            None if i == self.me => mvs_ui::menu::custom_text::LOCAL_PLAYER_NAME.to_owned(),
            None => String::new(),
        }
    }

    /// (the port's own) A frame of a highlight: a skip, the re-run's ticks due at its speed, the draw; once
    /// it has faded out, its end, then the play of the match where one waits, else the match's end (`over`).
    fn highlight_frame(&mut self, sh: &mut Shell, f: &Frame) -> Result<Option<MatchEnd>> {
        let dt = if self.fixed() { STEP } else { f.dt.clamp(0.0, MAX_DT) };
        self.real += dt;
        self.events.clear();
        if let Some(size) = f.resized {
            self.cam.rig.resize(f64::from(size[0]) / f64::from(size[1]));
        }
        let skip = self.highlight_skip(sh);
        let Some(h) = &mut self.highlight else { return self.over(sh) };
        if skip && h.out.is_none() {
            eprintln!("mvs: {}: skipped", h.shown.what());
            h.out = Some(self.real);
        }
        if h.out.is_none() {
            let speed = match h.shown {
                Shown::KoCam => crate::highlight::show::speed(h.playback.ticks(), h.ko),
                Shown::Play { .. } => crate::highlight::show::play_speed(h.playback.ticks(), h.ko),
            };
            self.acc += dt * speed;
            while self.acc >= STEP && self.highlight.as_ref().is_some_and(|h| h.playback.ticks() < h.end) {
                self.highlight_tick(sh)?;
                self.acc -= STEP;
            }
            if let Some(h) = &mut self.highlight
                && h.playback.ticks() >= h.end
            {
                h.out = Some(self.real);
            }
        }
        if self.highlight.as_ref().and_then(|h| h.out).is_some_and(|t| self.real - t >= FADE) {
            self.highlight_end(sh)?;
            if let Some(next) = self.next_highlight.take() {
                let (r, shown) = *next;
                self.highlight_show(sh, r, shown, Instant::now())?;
                self.draw(sh, 0.0)?;
                sh.swap.present(!self.fixed())?;
                return Ok(None);
            }
            // (a dev picture whose highlight never came: the run ends)
            if self.ko_cam_shot.is_some() || self.play_shot.is_some() {
                self.finish(sh)?;
                return Ok(Some(MatchEnd::Quit));
            }
            return self.over(sh);
        }
        self.draw(sh, dt)?;
        let shot = self.highlight.as_ref().and_then(|h| {
            let (after, file) = match h.shown {
                Shown::KoCam => (self.ko_cam_shot, "ko-cam.png"),
                Shown::Play { .. } => (self.play_shot, "play.png"),
            };
            let at = i64::from(h.ko) + i64::from(after.unwrap_or(0));
            (h.shot && i64::from(h.playback.ticks()) >= at).then_some(file)
        });
        if let Some(file) = shot {
            let px = sh.renderer.as_ref().expect(NO_STORE).read_back(sh.swap.back_buffer())?;
            let [w, hgt] = sh.swap.size;
            std::fs::create_dir_all(&self.out).map_err(|e| Error::Match(format!("{}: {e}", self.out.display())))?;
            let path = self.out.join(file);
            mvs_render::image::write_png(&path, w, hgt, &px).map_err(Error::Match)?;
            eprintln!("mvs: {}", path.display());
            self.highlight_end(sh)?;
            self.finish(sh)?;
            return Ok(Some(MatchEnd::Quit));
        }
        sh.script_frame(self.started)?;
        sh.swap.present(!self.fixed())?;
        Ok(None)
    }

    /// (the port's own) Any key, mouse button or pad button gone down this frame skips the highlight shown (a pad's
    /// buttons held from before it do not: its first frame only notes them).
    fn highlight_skip(&mut self, sh: &mut Shell) -> bool {
        let input = crate::pause::menu_input(sh, true);
        let Some(h) = &mut self.highlight else { return false };
        let mut skip = false;
        for i in &input {
            match *i {
                MenuInput::Key { down: true, repeat: false, .. } | MenuInput::MouseButton { down: true, .. } => {
                    skip = true;
                }
                MenuInput::Pad { pad, state, .. } => {
                    if h.pads.len() <= pad {
                        h.pads.resize(pad + 1, None);
                    }
                    if h.pads[pad].is_some_and(|was| state.buttons & !was != 0) {
                        skip = true;
                    }
                    h.pads[pad] = Some(state.buttons);
                }
                _ => {}
            }
        }
        skip
    }

    /// (the port's own) One tick of a highlight's re-run: the playback's step (its bots think again, its hashes are
    /// compared), then the views, the scenery, the effects and the camera as `present_tick` does them. Not the HUD's
    /// observe, the rumble, the sound, the end's events (`event`) or the recorder: the re-run is a picture.
    // Deviation: the re-run is muted (no MatchAudio tick, its effects' sounds dropped); the match's sound is left as
    // its end set it (the music's PreTravel transition goes on; no listener or ambience update).
    fn highlight_tick(&mut self, sh: &mut Shell) -> Result<()> {
        let Some(h) = &mut self.highlight else { return Ok(()) };
        h.playback.tick(&mut self.world, &mut self.bots, &mut self.inputs);
        self.poser.place(&self.world);
        let mut intro_sounds = Vec::new();
        self.poser.intro_sounds(&mut intro_sounds);
        self.poser.set_camera(self.cam.rig.root, self.cam.rig.pov.up);
        self.poser.present(&self.world, 1.0, &mut self.fighters, &mut self.actors);
        let renderer = sh.renderer.as_mut().expect(NO_STORE);
        let shown = self.world.data.stage_key == self.stage_key;
        renderer.scenery_tick(STEP, Some(&mut self.fx.player), shown.then_some(&self.world));
        if shown {
            renderer.scenery_platforms(&self.world);
        }
        // (the scenery's pops are the HUD's)
        let _ = renderer.scenery_pops();
        self.fx.show_di = sh.settings.ui.world_show_di;
        self.fx.camera = Some(mvs_render::fx::CameraRoot::of(&self.cam.rig));
        self.fx.step(&self.world, &self.fighters, &self.actors)?;
        for a in self.fx.ko_anchors.drain(..) {
            self.cam.ko_anchor(a.y, a.z, a.hold);
        }
        self.cam.step(&self.world);
        self.fx.ko_picks.clear();
        self.fx.sounds.clear();
        self.events.append(&mut self.world.events);
        Ok(())
    }

    /// (the port's own) A highlight over: the re-run's effects ended, the live World and bots back for the match's
    /// end (or the next highlight's start).
    // Deviation: the scenery's blocks and the weather's look run on through the rewind and the re-run on their own
    // clocks (the weather's reads the re-run's ticks); the match's own load would begin them anew.
    fn highlight_end(&mut self, sh: &mut Shell) -> Result<()> {
        let Some(h) = self.highlight.take() else { return Ok(()) };
        let seed = h.playback.file.header.seed;
        self.fx_again(sh, seed)?;
        self.world = h.live_world;
        self.bots = h.live_bots;
        self.fighters.clear();
        self.actors.clear();
        self.events.clear();
        self.acc = 0.0;
        self.phase = Phase::Over;
        Ok(())
    }
}

/// (the port's own) The longest a frame steps a replay's seek headless before it draws (the held frame, while it
/// goes on): the bar keeps 20 frames a second while it steps.
const SEEK_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);
/// (the port's own) The ms a replay's seek has stepped before its plate says how far it has come: a skip of a few
/// seconds lands well within it and shows none.
const SEEK_SAID_MS: f64 = 300.0;
/// (the port's own) How long (s) a replay's landed seek waits with no new seek asked before what is shown is made
/// again: a held key's repeats come well within it, so they pay for one presentation, and a press on its own shows
/// its spot at once to the eye (measured, 2 players: a 5 s skip steps in about 10 ms and is shown again in 20).
const SEEK_SETTLE: f64 = 0.1;

/// (the port's own) The events that put a new HUD's scores and lives where `world` has them, after a replay's seek:
/// each team's score as UpdateTeamScore gives it (Free For All's leader and ties), each player's lives under the stock
/// rule.
fn score_events(world: &World) -> Vec<Event> {
    let mut w = world.clone();
    w.events.clear();
    let teams = i32::try_from(w.flow.team_knockouts.len()).unwrap_or(0);
    // (Free For All's every team at one call)
    let calls = if w.setup.team_style == TeamStyle::FreeForAll { teams.min(1) } else { teams };
    for t in 0..calls {
        mvs_sim::world::flow::update_team_score(&mut w, t, 0.0);
    }
    if let Some(stocks) = w.flow.stocks.clone() {
        for (i, &f) in w.players.clone().iter().enumerate() {
            let fighter = w.fighter(f).id;
            w.events.push(Event::Stocks { fighter, stocks: stocks.get(i).copied().unwrap_or(0) });
        }
    }
    w.events
}

/// The bots of a match on `world` as the match loop makes them (none in a Lab), for a replay's playback.
pub fn match_bots(world: &mut World) -> Vec<Option<BtBot>> {
    MatchLoop::bots_of(world, None, false).0
}

fn ms(a: Instant, b: Instant) -> f64 {
    (b - a).as_secs_f64() * 1e3
}

/// (the port's own) The highlights a match of `kind` shows at its end: a custom lobby's options (`lobby`: an online
/// lobby's match.start carries them, a queue's never) or the command line's (`dev`: `--ko-cam`,
/// `--play-of-match`) in a lobby's match and an online one; `dev` alone in Local Play; none in the other kinds. An
/// online lobby's match with no other human runs as this game's alone, a default match with the lobby's options
/// (`glue::match_start_of`); every other default match's are none.
fn highlights_shown(
    kind: &MatchKind,
    lobby: mvs_protocol::online::Highlights,
    dev: mvs_protocol::online::Highlights,
) -> mvs_protocol::online::Highlights {
    match kind {
        MatchKind::Custom { .. } | MatchKind::Online { .. } | MatchKind::Default => {
            mvs_protocol::online::Highlights { ko_cam: lobby.ko_cam || dev.ko_cam, play: lobby.play || dev.play }
        }
        MatchKind::LocalPlay => dev,
        _ => mvs_protocol::online::Highlights::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lobby's highlights show in the default match an online lobby with no other human runs as; Local Play and
    /// an Arcade round take none of them.
    #[test]
    fn a_lobbys_highlights_show_in_its_match_run_alone() {
        use mvs_protocol::online::Highlights;
        let lobby = Highlights { ko_cam: true, play: true };
        let none = Highlights::default();
        assert_eq!(highlights_shown(&MatchKind::Default, lobby, none), lobby);
        assert_eq!(highlights_shown(&MatchKind::Default, none, none), none);
        assert_eq!(highlights_shown(&MatchKind::LocalPlay, lobby, none), none);
        let dev = Highlights { ko_cam: true, play: false };
        assert_eq!(highlights_shown(&MatchKind::LocalPlay, none, dev), dev);
        assert_eq!(highlights_shown(&MatchKind::Arcade, lobby, dev), none);
    }

    /// A mode's World (Waves: the player and the enemies spawn later) has no fighter at the start, and its player is
    /// no spectator.
    #[test]
    fn a_mode_world_with_no_fighters_is_not_watched() {
        use mvs_sim::setup::{MatchMode, WavesVariant};
        let Ok(store) = mvs_store::Store::open(mvs_store::dev_store_dir()) else {
            eprintln!("note: no store; nothing checked");
            return;
        };
        let setup = MatchSetup {
            players: vec![MatchPlayer::default()],
            mode: Some(MatchMode::Waves { variant: WavesVariant::Endless, cast: Vec::new() }),
            ..MatchSetup::default()
        };
        let keys = mvs_sim_trace::keys_of(&setup);
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let data = Arc::new(mvs_data::GameData::load(&store, &refs, mvs_sim_trace::TRACE_STAGE).expect("data"));
        let w = World::new(data, 5, &setup).expect("binds");
        assert!(w.players.is_empty(), "the mode's World starts with no fighter");
        assert!(!watches(0, &w), "the one player of a Waves run does not watch");
        assert!(watches(1, &w));
    }

    #[test]
    fn an_anchor_on_the_view_axis_is_the_centre() {
        // Looking down UE +X from the origin: view X right = UE Y, view Y up = UE Z, view Z forward = UE X.
        let mut twv = [[0.0; 4]; 4];
        twv[1][0] = 1.0;
        twv[2][1] = 1.0;
        twv[0][2] = 1.0;
        twv[3][3] = 1.0;
        // A reversed-Z projection with a 90 degree field of view: clip w = view z.
        let mut v2c = [[0.0; 4]; 4];
        v2c[0][0] = 1.0;
        v2c[1][1] = 1.0;
        v2c[3][2] = 10.0;
        v2c[2][3] = 1.0;
        let cam = Camera { origin: [-1000.0, 0.0, 0.0], translated_world_to_view: twv, view_to_clip: v2c };
        let p = HudPoint { x: 0.0, y: 0.0, d: 0.0, mesh_z: 0.0, mesh_scale: 1.0 };
        let a = anchor(&cam, [1920, 1080], &p, 0.0);
        assert_eq!((a.x, a.y, a.dist), (960, 540, 1000.0));
        // 500 cm up at 1000 cm: ndc y 0.5, a quarter of the height above the centre.
        let a = anchor(&cam, [1920, 1080], &HudPoint { y: 500.0, ..p }, 0.0);
        assert_eq!((a.x, a.y), (960, 270));
    }
}
