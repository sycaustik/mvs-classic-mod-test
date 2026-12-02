# Mods

MVS Classic plays mods made for the 2022-2023 open beta: `.pak` files that change how a fighter, a stage or a sound
looks or sounds. They change only your own game. Everyone else in an online match sees and hears their own game, and
the match itself is the same for everyone.

## Adding a mod

Mods can be managed from either the launcher's **Mods** page (the cube button left of the settings cogwheel at the launcher's top right; the more menu beside PLAY has **Open mods folder**) or directly in-game from the Main Menu's **MODS** screen. Both share the same `<data>/mods` folder and `mods.json`. There are three ways to add a mod:

1. **Open mods folder** and put the mod's `.pak` file in it. A mod in a folder of its own inside it works too (one
   level down).
2. **Add mod...** and choose a `.pak`, or the `.zip` a mod site ships it in: the paks and their `.sig` files are taken
   out of the zip, the rest is left.
3. Drag a `.pak` or `.zip` onto the launcher window, or onto the game window while the in-game **MODS** screen is open.

A new mod is on at once. In the launcher, the next PLAY applies the mods before the game starts (about ten seconds a
mod the first time; **Apply now** does it at once). In-game, **APPLY NOW** builds the mod layer in the background and
reloads visuals, menus and audio live without restarting the game. If an apply fails, the screen says why and offers
to disable all mods and recover.

## What works and what does not

- Looks and sound work: models, textures, recolours, materials, portraits, effects, stage looks, voices and music.
- Moves, stats, hit boxes and stage collision always stay as the beta had them. A mod's gameplay files (Blueprints,
  the data tables a match reads, collision) are left out; the page lists them as ignored, and the mod's looks still
  work.
- A fighter's character data and skin data give their looks only: the fighter's and the skin's names, the franchise
  and bio, the colours, the portraits and icons, and the skin's meshes and materials (a mesh at a new path too, and
  a sub-mesh only the mod's skin lists). The rest stays as the beta had it: the list of skins and its order, unlocks,
  ids and everything a match reads.
- A sub-mesh only the mod's skin lists shows only when its name is one of the fighter's own model parts. A part the
  beta keeps hidden until a move uses it (a weapon, a prop) starts hidden for the mod too. Any other name never shows.
- A name a mod gives shows as the mod wrote it.
- Data tables only the menus read are taken whole: the loading-screen tips, the button icons, the menu colours, the
  class icons and names, the shop's tiles, the Glossary and each fighter's Move List.
- Mods made for the 2024 game are refused: they are a different format.
- `.sig` files are not needed.
- In a team match, team colours tint a model mod. Turn off "Characters use team colors" (Settings, Interface) to see
  the mod's own colours.

## The order of mods

When two mods change the same thing, the one lower in the list wins; the page marks both and names the winner. Drag
a mod, or use its arrows, to change the order. **All mods** at the foot of the page turns them all on or off at once, to check whether a
problem comes from one.

## When a file of a mod does not work

A file the game cannot read keeps the beta's own in its place, so a mod may show partly (its model with the beta's
texture, say). The page marks the mod, and opening it shows which file failed and why.
