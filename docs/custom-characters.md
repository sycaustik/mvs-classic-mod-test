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
