# How FLEX works with your place

- **Undo.** Every change Claude makes in edit mode is one step in Studio, named "Claude 12: ...". Ctrl+Z in the 3D view takes back the whole step, script text included. Studio alone does not bring script text back; the plugin does it for the last 50 steps that changed scripts, until Studio is closed. A script you changed yourself since then keeps your text, with a warning in the Output window.
- **Reading.** `get_script_source` takes several `scripts`, each with the lines you want (`"10-40,90-120"`). Lines are cut at 600 characters and the whole answer at 60,000.
- **Editing.** `edit_script_lines` takes several `scripts`. Scripts whose edits fit are saved together, in one undo step. A script with a problem keeps its old text and is marked, with the broken line or the closest matching text, and Claude is warned when a saved script seems to depend on it. With `all_or_none`, for changes that only work together, one problem stops all of them. `find_and_replace_in_scripts` works the same way. `dry_run` shows the changes first.
- **Syntax.** No script tool saves a change that stops a working script from compiling. Code that `execute_luau` runs is not checked.
- **Searching.** Searches at the same time wait for each other instead of failing.
- **Pictures.** `capture_screenshot` takes a `view`: an object and a side (front, back, left, right, top, corner), or `from` and `to` positions. The camera goes back afterwards. Not during playtests. With `roblox_ui`, the picture also shows Roblox's own top bar, chat and prompts, which Studio leaves out of its pictures (Windows only).
- **Saving.** `save_place` saves the open place like Ctrl+S, also while Studio is minimized or behind other windows, and never publishes. A local file is checked afterwards. For a place on Roblox, Studio does not report the result, and the reply says so. Not during playtests, and a new place needs its first save by hand (Windows only).
- **Playtests.** The FLEX MCP button and panel stay green during a playtest while Claude can work in it.

When Claude does one of these by hand with `execute_luau`, the reply names the better tool.

## Blender

`import_from_blender` takes the named objects, or the selection, out of the open Blender and puts them into Studio as a Model asset. It works with both add-ons, Blender Lab's "MCP" and "MCP for Blender"; start the add-on's server in Blender first. Your own Blender MCP can stay connected.

- The upload needs `ROBLOX_OPEN_CLOUD_API_KEY` and a creator ID in the settings file. Without them the tool saves a `.glb` for Studio's Import 3D.
- Meshes above Roblox's limit of 20,000 triangles are refused, with their names.
- It is meant for models without movement: animations are not exported, and rigged characters are untested. Bake procedural materials to images first.

## Ponytail

The [ponytail](https://github.com/DietrichGebert/ponytail) skill comes with the server: rules for small, clean changes. The server asks Claude to read it, with `get_roblox_skills`, before it writes scripts.
