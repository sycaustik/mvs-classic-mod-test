# Marceline Backport & Live-Tuning Handoff Guide

This document is the complete handoff for continuing Marceline (`C031`) tuning and custom character backport work
in **MVS Classic** (using Claude Code or any coding agent) without wasting time on slow rebuild loops.

---

## 1. Repository & Hard Rules (`AGENTS.md`)

- **Repository:** `sycaustik/mvs-classic-mod-test` (fork of `Toxcious/mvs-classic`)
- **Working Branch:** `feat/mod-manager-and-char-backport` (**never push directly to `main`**)
- **Hard rules from `AGENTS.md` (always follow):**
  1. **Never commit game material:** no assets, textures, meshes, decoded dumps, `.mvschar` bundles, `.tune.json`
     exports, or text from MultiVersus (code, tools, and docs only; `*.mvschar`, `*.tune.json`, and
     `*.tune.error.txt` are gitignored).
  2. **Never break the 23 vanilla Open Beta characters:** custom character tuning overlays (`mvs-data/src/tune.rs`)
     apply **strictly** when `CharData.custom.is_some()`. Sim changes must stay deterministic (no platform float
     routines, no `std::collections::HashMap`, no `unsafe` in `mvs-sim`, math through `mvs-math`).
  3. **Checks before any Rust commit:** `cargo fmt --check`, `cargo test`, and `cargo clippy --release --all-targets -- -D warnings`.
  4. **Commit format:** `type(scope): subject` (e.g. `fix(import): ...`), <= 72 columns, no trailing period.

---

## 2. The 2-Second Live Tuning Loop (No Recompile, No Re-Import!)

You no longer need to edit Rust, wait 12+ minutes for GitHub Actions, or re-import 1,277 UE5 packages just to
adjust Marceline's hitboxes, frame data, animations, movement physics, VFX, projectiles, or balance stats.

### One-Time Setup (Windows PowerShell 5.1)

1. **Export Marceline's live tuning file** into `data\mods\marceline.tune.json`:
   ```powershell
   Start-Process -Wait -NoNewWindow -FilePath "F:\MVS-Classic-0.1.15\game\mvs.exe" -ArgumentList '--export-char-tune','marceline','--store','F:\MVS-Classic-0.1.15\data\store','--out','F:\MVS-Classic-0.1.15\data\mods\marceline.tune.json'
   ```
2. **Optional — pack a single portable `.mvschar` mod file** (bundles all converted textures, meshes, animations,
   materials, skeletons, UI, gamedata, **and** your active `marceline.tune.json` into one file):
   ```powershell
   Start-Process -Wait -NoNewWindow -FilePath "F:\MVS-Classic-0.1.15\game\mvs.exe" -ArgumentList '--pack-char-mod','marceline','--store','F:\MVS-Classic-0.1.15\data\store','--out','F:\MVS-Classic-0.1.15\marceline.mvschar'
   ```
3. **Install from a `.mvschar` mod file in ~1 second** (no MultiVersus Relaunch Steam install required!):
   ```powershell
   Start-Process -Wait -NoNewWindow -FilePath "F:\MVS-Classic-0.1.15\game\mvs.exe" -ArgumentList '--install-char-mod','F:\MVS-Classic-0.1.15\marceline.mvschar','--store','F:\MVS-Classic-0.1.15\data\store'
   ```

### Live Iteration Loop in The Lab

1. Launch **MVS Classic** and enter **The Lab** as Marceline.
2. Open `F:\MVS-Classic-0.1.15\data\mods\marceline.tune.json` in your editor or Claude Code.
3. Edit any move, hitbox, clip slice, section, velocity, VFX, projectile, or stat and **save**.
4. **Within ~0.75 seconds** (or immediately when you click **Reset** in Lab), MVS Classic detects the file change
   and hot-reloads Marceline in-place without reloading the stage or restarting the game!
5. If you make a JSON syntax or schema mistake, MVS Classic does **not** crash — it writes the exact field path and
   line error to `F:\MVS-Classic-0.1.15\data\mods\marceline.tune.error.txt` and keeps the last valid state. When you
   fix and save the file, the `.error.txt` file is automatically deleted.

> **Priority order when loading a custom character:**
> 1. Base imported `CharData` in `<store>/chars/gamedata-*.pack`
> 2. `<store>/chars/<key>.tune.json` (if present — installed automatically from `.mvschar` bundles)
> 3. `<store>/../mods/<key>.tune.json` (i.e. `data\mods\<key>.tune.json`, highest priority for live editing)

---

## 3. `<key>.tune.json` Schema Reference

Implemented in `crates/mvs-data/src/tune.rs`:

- **`format`**: `1`
- **`key`**: `"marceline"` (safety check so another character's file is never misapplied)
- **`_reference`** *(read-only, ignored on load)*:
  - `moves`: maps every input slot (`"Gnd/AB_HeavyAttack/AD_Down"`, `"Air/AB_SpecialAttack/AD_Neutral"`, etc.) to
    its exact montage name in `montages`.
  - `clips`: every available animation clip name and its exact length in seconds.
  - `colliders`: every baked hitbox/hurtbox/socket shape (`name`, `kind`, `tags`, `bone`, `radius`, `halfHeight`).
  - `submeshes`: registered skeletal submeshes (`Guitar`, `Speaker`, facial parts).
  - `vfx`: Open Beta particle system names currently used across montages and projectiles.
- **`meshScale`**: overall visual + box scale (e.g. `0.90`).
- **`def`**: movement & capsule fields on `CharDef` (`maxWalk`, `maxWalkCrouched`, `maxFlySpeed`, `jumpVelocity`,
  `maxJumpHeight`, `maxDoubleJumpHeight`, `maxWallJumpHeight`, `fastFallSpeed`, `maxJumps`, `capRadius`,
  `capHalf`, `subHidden`).
- **`pawn`**: shallow-merged properties on `fighter.pawn` (`Weight`, `GravityScale`, `AirControl`, `MaxAirJumps`,
  `MaxAirSpecials`, `MaxAirEvades`, `GroundFriction`, etc.). Setting a key to `null` removes it.
- **`components`**: merges properties into `fighter.components.pawn[<name>].p` (e.g.
  `Comp_HoldCharge_GEN_VARIABLE` -> `ChargePack: [{"Key": 0.0, "Value": 0.60}]`).
- **`boxShapes`**: adjusts baked hitbox/hurtbox spheres/capsules live by matching `shape.name` OR any tag in
  `shape.tags` (no UE5 rebaking needed!):
  ```json
  "boxShapes": {
    "BatSlamHitBox": { "radius": 80.0, "offsetDelta": [0.0, 5.0, 0.0] },
    "GuitarHitBox":  { "radiusScale": 1.15 }
  }
  ```
  - `radius` (cm), `radiusScale` (multiplier), `halfHeight` (cm), `tags` (replacement tags)
  - `offsetDelta: [d_forward, d_up, d_depth]` (UE cm; shifts every baked frame of the matched shape once per unique
    `BoxAnim.offset` slice).
- **`actors`**: merges `p` and `components` onto `fighter.actors[<name>]` (e.g. `CustomProjectileA_C` for Stake
  Throw, `CustomProjectileB_C` for Dark Wind Tornado).
- **`montages`**: per-montage partial override (or creates a new montage if the name doesn't exist yet):
  - `length`, `rateScale`, `blendIn`, `blendOut`, `autoBlendOut`, `blendOutTriggerTime`
  - `sections`: `[{ "name": "Default", "next": "Charge", "t": 0.0 }, ...]`
  - `segments`: replaces `DefaultSlot` clips (`[{ "anim": "...", "animType": "AnimSequence", "start": 0.0, "a0": 0.0, "a1": 0.6, "rate": 1.0, "loops": 1.0 }]`)
  - `notifies`: full notify list for the montage (see Section 5 below for exact schemas).

---

## 4. Codebase Architecture & Key Files

| Area | File | What It Controls |
|---|---|---|
| Live tuning schema & patcher | `crates/mvs-data/src/tune.rs` | `CharTune`, `apply_tune`, `export_tune`, `stamp_for_chars` |
| Store custom-char hook | `crates/mvs-data/src/lib.rs` | `char_data()` / `raw_char_data()` live overlay caching |
| Lab auto hot-reload | `crates/mvs-app/src/run.rs` | `MatchLoop::lab_check_tune_reload` (polls every 0.75s + on Lab Reset) |
| `.mvschar` pack & install | `crates/mvs-import/src/relaunch/char_mod.rs` | `--export-char-tune`, `--pack-char-mod`, `--install-char-mod` |
| CLI dispatch | `crates/mvs-app/src/bin/mvs.rs` | Top-level flags (`--import-relaunch-char`, `--export-char-tune`, `--pack-char-mod`, `--install-char-mod`) |
| Full Relaunch importer | `crates/mvs-import/src/relaunch/install_char.rs` | End-to-end UE5 `C031` import, montage stitching, Phase 3 combat wiring, Bass Finishers |
| UE5 combat decoder | `crates/mvs-import/src/relaunch/ue5_combat.rs` | UE5 notify decoding, Q32.32 fixed-point decoding, multi-hit linkers, spawner/VFX builders |
| Hitbox & curve baker | `crates/mvs-import/src/relaunch/bake_boxes.rs` | FK baking, synthetic Bat/Guitar/Sweep colliders, UE5 prop visibility curves (`root_motion = false`) |
| Charge-save sim hook | `crates/mvs-sim/src/combat/hits.rs` | `AnimNotify_HoldChargeSet_C` (`ClearCharge: true` consumes saved `Comp_HoldCharge`) |
| Montage mesh sync | `crates/mvs-view/src/pose.rs` | `LockRoot` spawned layers (`C031_B_SkelMesh`, `C031_Wings_SkelMesh`, `C031_Stake1/2_SkelMesh`) synced to `montage.pos` |

---

## 5. Exact `mvs-sim` Notify & Condition Reference

Always use these verified class names and property keys (never guess names):

- **`AnimNotify_HitFrame_C`** (`state: true`, `track: 1`):
  - `Damage`, `BaseKnockBack`, `KnockBackScaling`, `KnockBackDirection: {"X": fwd, "Y": up}`
  - `AttackerHitpauseFrames`, `DefenderHitpauseFrames`, `HitStunMult`
  - `ColliderTags: ["GuitarHitBox", ...]` (match tags listed in `_reference.colliders`)
  - Optional vacuum: `VacuumSocket: "VacuumFront"` (or `"BatVacuumFront"`, `"BatVacuumUp"`, `"BatVacuumDown"`),
    `VacuumDuration`, `VacuumStrength`
  - Optional on-hit VFX: `HitEffect: "PS_HitImpact_Big"` (or `"PS_HitImpact_Directional"`)
- **`AnimNotify_MoveCommand_C`** (`state: true`, `track: 2`):
  - `MoveVector: {"X": fwd_speed, "Y": up_speed}`, `StopOnEnd: bool`, `XYOverride: true`, `ZOverride: true`
  - Note: if `MoveVector` is `(0, 0)`, `apply_impulse` may skip; use `X: 1.0, Y: 0.0, StopOnEnd: true` for a dead-stop plant.
- **`AnimNotify_LaunchSelf_C`** (`state: true`, `track: 2`):
  - `LaunchDirection: {"X": 0.0, "Y": fwd, "Z": up}`, `XYOverride: bool`, `ZOverride: bool`
- **`AnimNotify_SetGravity_C`** (`state: true`, `track: 3`):
  - `NewGravityScale: <f64>`
- **`AnimNotify_SetFlyingMoveMode_C`** (`state: true`, `track: 3`):
  - `p: {}` (disables `falling_lateral` air braking during horizontal air specials like Air Side Special!)
- **`AnimNotify_ChargingAttack_C`** (`state: true`, `track: 5`) + **`AnimNotify_ChargeHoldUI_C`**:
  - `PressedButton: 0.0` (Attack) or `1.0` (Special), `OnlyEndOnNotifyEnd: false`, `MontageSectionOveride: "Release"`,
    `MaxDamageMultiplier`, `MaxKnockBackMultiplier`, `MaxBuffStackMultiplier: 1.0`, `ModifyMontageWithChargeMultiplier: false`
- **`AnimNotify_HoldChargeSet_C`** (`state: true`, `track: 5`):
  - During Charge: `ChargeNumber: 0.0` (records charge into `Comp_HoldCharge_GEN_VARIABLE`, preserved on jump/dodge cancel)
  - On Release: `ChargeNumber: 0.0, ClearCharge: true, MaxDamageMultiplier: 1.55, MaxKnockBackMultiplier: 1.45` (transfers saved charge to `fi.charge` and consumes it)
- **`AnimNotify_ConditionSectionJump_C`** (polled every tick) & **`AnimNotify_ConditionSectionJumpSingleCheck_C`** (checked once at notify start):
  - `Conditions: ["PlayerOnGroundCondition_C"]` or `["C023A_HoldChargeFull_Condition_C"]`
  - `JumpToSection: "Land"` or `"Release"`
- **`AnimNotify_BranchWindow_C`** (`state: true`, `track: 4`):
  - `Immediate: bool`, `CanBranchToJump: bool`, `CanBranchToEvade: bool`
  - `BranchGroups: ["..."]` (general cancel) or `Branches: [{ "Attack", "Button", "Direction", "Conditions", "Priority", "AllowPreAttackRotation" }]`
  - Optional `BranchWindowConditions: ["CurrentAttackHitCondition_C"]` (on-hit cancel only)
- **`AnimNotify_MovementStopAnim_C`** (`state: true`, `track: 4`):
  - `p: {}` — lets stick movement / dashing exit a long follow-through smoothly while standing still plays the full ending animation.
- **`AnimNotify_Spawner_C`** (`state: false`, `track: 7`):
  - Spawns `CustomProjectileA_C` (Stake) or `CustomProjectileB_C` (Dark Wind Tornado) with `SpawnOffset`, `Direction`, `InitialSpeed`, `MaxSpeed`.
- **`AnimNotify_PlayVFX_C`** (`state: true`, `track: 8`):
  - `ParticleSystem`, `SocketName` (`"root"` or COM bone), `LocationOffset: {"X":0,"Y":0,"Z":z}`, `Scale`, `KillOnNotifyEnd: true`
- **`AnimNotify_CameraShake_C`** (`state: true`, `track: 8`):
  - `CameraShake: "CameraShakeLarge_C"` (or `"CameraShakeMedium_C"`, `"CameraShakeLight_C"`)
- **`AnimNotify_SubMeshSpawn_C`** (`state: true`, `track: 7`) & **`AnimNotify_SetSubmeshVisibility_C`** (`state: true`, `track: 6`):
  - `SubMeshSpawn`: `Mesh` (`C031_B_SkelMesh`, `C031_Wings_SkelMesh`, `C031_Stake1_SkelMesh`, `C031_Stake2_SkelMesh`), `Animation`, `AnimStartTime`, `LoopAnimation`, `Socket: "None"`, `HideOwnerBody`, `LockRoot: true`.
  - `SetSubmeshVisibility`: `SubmeshTag` (`"guitar"` or `"speaker"`), `Visible: true`, `ReverseAtNotifyEnd: true`, `ReverseWhenAnimBlendsOut: false`.

---

## 6. Marceline Move Map (Donor Slot -> Current Design)

Check `_reference.moves` inside your exported `marceline.tune.json` for exact donor montage names:

| Move | Input | Current Mechanics |
|---|---|---|
| **Stake Spin** | Ground Neutral Attack | 2-hit connecting stake spin (`VacuumFront` linker -> finisher), both stakes held, smooth cancelable ending |
| **Slash and Rock** | Ground Side Attack (#1 -> #2) | Optional 2-hit chain (Hit 1 slash -> Hit 2 bass strum), smooth cancelable follow-through |
| **Axe Down Slam** | Ground Down Attack | Chargeable overhead axe slam using 2nd animation of `C031_Attack_Down`, medium shake + impact VFX |
| **Ground Up** | Ground Up Attack | Upward slash/sweep |
| **Rock Out!** | Air Neutral Attack | Chargeable (`Charge` + `Release` stitched), 2-hit bass shockwave, music VFX, on-hit cancelable |
| **Air Forward / Up / Down** | Air Normals | Guitar forward swing, up attack, down spike |
| **Stance Swap -> Bass Finishers** | Ground Neutral Special | `Intro + 2x Loop` (`1.72s`) branching on Attack/Special + direction into `Marceline_BassFinisher_{F,U,D}_Montage` (Down Shred Slide moves forward!) |
| **Dark Wind** | Ground Side Special | Bat glide + wing flap launching `CustomProjectileB_C` Tornado + clean Bat transform-back ending |
| **To the Skies** | Ground & Air Up Special | 2-hit rising Bat scoop + KO |
| **Flying Elbow Drop** | Ground & Air Down Special | 3-section `Default -> Dive -> Land`; jumps to `Land` on `PlayerOnGroundCondition_C` with dead-stop slam, `CameraShakeLarge_C`, and 3-sphere `BatSlamHitBox` |
| **Grab and Slap** | Air Side Special | `SetFlyingMoveMode` + horizontal `MoveCommand` (`root_motion = false`), vacuum drag into heavy Bat slap |
| **Stake Throw** | Air Neutral Special | Chargeable + jump/dodge-cancelable with true charge saving (`Comp_HoldCharge_GEN_VARIABLE` + `C023A_HoldChargeFull_Condition_C`), fires 3 diagonal downward stakes (`CustomProjectileA_C`) |

---

## 7. When Making Rust Changes (Verification & Windows Build)

If you eventually port finalized `.tune.json` tweaks back into `crates/mvs-import/src/relaunch/install_char.rs` (or
fix engine/view/sim behavior):

1. **Format, test, and clippy locally** (in Linux / Steam Runtime Sniper Docker):
   ```bash
   cargo fmt --check
   cargo test -p mvs-data -p mvs-sim -p mvs-import -p mvs-view -p mvs-app
   cargo clippy --release -p mvs-data -p mvs-sim -p mvs-import -p mvs-view -p mvs-app --all-targets -- -D warnings
   ```
2. **Push to `feat/mod-manager-and-char-backport`** and trigger the Windows cross-build:
   ```bash
   gh workflow run build.yml -R sycaustik/mvs-classic-mod-test --ref feat/mod-manager-and-char-backport
   ```
3. **Download `mvs-classic-<short12>-windows.zip`** and overwrite **both** `game\mvs.exe` AND `game\MVS Classic.exe`
   plus `MVSC Launcher.exe`.

---

## 8. Copy-Paste Starter Prompt for Claude

Paste this into a new Claude Code session opened in this repository (and point Claude at your local
`F:\MVS-Classic-0.1.15\data\mods\marceline.tune.json`):

```text
Read AGENTS.md and docs/marceline-handoff.md first.

We are fine-tuning Marceline (C031) in MVS Classic on branch `feat/mod-manager-and-char-backport`.
For fast iteration, edit my live tuning file at `F:\MVS-Classic-0.1.15\data\mods\marceline.tune.json`
(MVS Classic auto-reloads it live in The Lab within ~1s whenever saved — check `_reference` inside
that JSON for exact montage names, clip lengths, collider tags, submeshes, and VFX names, and check
`marceline.tune.error.txt` if anything fails to parse).

Only touch Rust code (`crates/mvs-import/src/relaunch/install_char.rs`, `bake_boxes.rs`, `ue5_combat.rs`,
or `mvs-view`/`mvs-sim`) if something cannot be fixed in `.tune.json` or when I ask to bake finalized
changes back into the importer. Never commit game assets, `.mvschar`, or `.tune.json` files, and never
affect vanilla Open Beta fighters.

Here is the first thing I want to test and fix on Marceline:
[describe the move / animation / hitbox / feel issue here]
```

---

## 9. Current State (December 2026)

- **Install without importing:** a `.mvschar` in `data\mods\` installs when the game opens the store (again only when
  the file changes); dragging a `.mvschar` or `<key>.tune.json` onto `MVSC Launcher.exe` or the game copies it there.
  Log: `data\mods\mvschar-install.log`.
- **Re-importing** (only after importer changes): the Relaunch install is at
  `D:\SteamLibrary\steamapps\common\MultiVersus`. The import removes a stale `<store>\chars\<key>.tune.json`, but a
  `data\mods\marceline.tune.json` still overrides the new montages: delete or re-export it after every import.
- **Rock Out! (Air Neutral Attack):** chargeable (0.08..0.54), release at 1.25x, two shockwave rings, no gravity or
  movement notifies (keeps fall and drift).
- **Stake Throw (Air Neutral Special):** sections `Release` / `Release2` / `Release3` (+ `Down` variants), picked at
  release by `Charge100Percent_C`, `ChargeOver50Percent_C` and `DownStickCondition_C`; stakes leave 0.07 s apart on
  one line. Store via `Comp_HoldCharge` (hold, consume and picks are branching points). Store reported not working:
  verify with a jump / air dodge cancel while one is still available.
- **Held stakes** hang on the wrist bones (Stake 1 right, Stake 2 left), unanimated; orientation unverified (adjust
  the `AnimNotify_SubMeshSpawn_C` `Offset` in the tune).
- **Air Forward:** no movement notifies (keeps momentum).
- **Open:** up-aim for stakes (the sim has no up-stick condition), stake hold orientation, store verification.
