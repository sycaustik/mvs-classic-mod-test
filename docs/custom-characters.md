# Custom and backported characters

Custom and backported characters live in an opt-in store layer at `<store>/chars/`, separate from both the untouched
beta base store and the visual-only `<store>/mods/` layer.

## Isolation from vanilla play

- Visual mods (`<store>/mods/`) can never alter `gamedata` or match determinism (`docs/mods.md`).
- Custom characters (`<store>/chars/`) add new roster keys only. They are refused if their key collides with any of
  the 23 vanilla beta characters or data-only keys (`velmapolice`), and custom `.pak` files are blocked from
  overwriting vanilla beta gameplay packages or stages.
- `Store::kind` stacks `base -> chars -> mods`, so visual mods continue to layer on top of both vanilla and custom
  characters.
- Online matchmaking (`mvs-host`) stays strictly locked to `mvs_protocol::roster::CHARACTERS`. Custom characters are
  for offline Lab, Local Play, and custom games.

## Manifest format (`character.json`)

Place each custom character `.pak` in a folder (optionally beside `<pak-stem>.json` or inside a subfolder with
`character.json`). Any omitted asset path is auto-discovered from the `.pak` headers when possible:

```json
{
  "key": "marceline",
  "characterData": "/Game/Panda_Main/Characters/Marceline/character_marceline",
  "folder": "/Game/Panda_Main/Characters/Marceline",
  "animbp": "/Game/Panda_Main/Characters/Marceline/Animations/Base_AnimBP_Marceline",
  "pawn": "/Game/Panda_Main/Characters/Marceline/Pawn_Marceline.Pawn_Marceline_C",
  "branchGroups": [
    "/Game/Panda_Main/Characters/Marceline/Branchgroups/BranchGroup_Marceline"
  ],
  "baseHooks": null,
  "baseRender": null,
  "source": "community-pak"
}
```

- `baseHooks`: optional vanilla character key whose `mvs-sim` `CharHooks` to reuse (`null` uses generic `NO_HOOKS`).
- `baseRender`: optional vanilla character key whose `mvs-view` `CharRender` to reuse (`null` uses
  `CharRender::GENERIC`).

## CLI workflow (`mvs-import chars`)

Inspect a community UE4 `.pak` or custom character directory (no beta install required for unencrypted `.pak` files):

```sh
mvs-import chars inspect /path/to/MyCharacter_P.pak
mvs-import chars inspect /path/to/custom-chars/ --json
```

Build the `<store>/chars/` layer over an already-imported beta store:

```sh
mvs-import --paks /path/to/beta/Paks chars apply --store /path/to/store --chars /path/to/custom-chars
```

Remove the custom character layer cleanly without touching the base store:

```sh
mvs-import chars clear --store /path/to/store
```

## Inspecting and converting a 2024–2025 UE5 Relaunch install

To inspect container versions, compression codecs, character folders, and Zen Package export classes from your own
local 2024–2025 MultiVersus installation (keys are never stored or bundled), run either `mvs-import inspect-relaunch`
or `mvs --inspect-relaunch`:

```sh
mvs --inspect-relaunch "C:\Program Files (x86)\Steam\steamapps\common\MultiVersus" --out scan.txt
mvs --inspect-relaunch "C:\Program Files (x86)\Steam\steamapps\common\MultiVersus" --filter c031 --probe-assets --out probe.txt
mvs-import inspect-relaunch "C:\Program Files (x86)\Steam\steamapps\common\MultiVersus" --filter marceline --classes
```

When containers are AES-encrypted and no `--aes-key` / `--aes-key-file` / `MVS_RELAUNCH_AES_KEY` is given, the
inspector scans your local `MultiVersus-Win64-Shipping.exe` beside the paks folder and cryptographically verifies any
recovered key against the `.utoc` directory index. Oodle-compressed blocks are decoded out of the box with pure-Rust
`oozextract` (or an optional player-supplied `--oodle <oo2core_path>`). Unversioned UE5 property schemas are extracted
automatically in memory from the UHT reflection tables in the player's local `MultiVersus-Win64-Shipping.exe` (or from
an optional `--usmap <file>`), requiring no external modding tools.

The UE5 asset conversion pipeline (`mvs-iostore` + `mvs-import::relaunch`) decodes UE5 Zen Packages (unversioned
and tagged properties, LWC double-precision transforms/bounds, `FIoContainerHeader` cross-package imports, and IoStore
`.ubulk`/`.uptnl` bulk chunks) and converts:

- `UTexture2D` / `UTextureCube` → MVS Classic `MVTX`
- `USkeleton` → MVS Classic `skeleton` JSON
- `USkeletalMesh` (including UE5 16-bit bone weights) → MVS Classic `MVM1`
- `UMaterialInstanceConstant` → re-parented onto an Open Beta donor character `MVMT` from the player's own base store
  (preserving D3D11 cel-shading, outlines, team colors, and hitflash with live preshader re-evaluation)

## Dropping in a character bundle
A character imported once can be packed into one file (`mvs --pack-char-mod <key>`, a `.mvschar`) and installed
without a Relaunch install:

- Put the `.mvschar` in `<data>/mods` (beside `<data>/store`), or drag it onto `MVSC Launcher.exe` or the game, which
  copy it there. The game installs it when it opens the store, and again only when the file changes. Each install
  and any error is noted in `<data>/mods/mvschar-install.log`.
- A `<key>.tune.json` dragged onto either is copied into `<data>/mods` too, where it is the character's live tune.
  It overrides the bundle's montages, so remove or export it again after installing a newer bundle.
