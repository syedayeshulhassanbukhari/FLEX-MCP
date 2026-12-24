# The 54 tools

Your AI app picks the right tool by itself; you only say what you want. "(key)" means that the tool needs an [Open Cloud key](settings.md#permissions-of-the-open-cloud-key).

## Look around

| Tool | What it does |
| --- | --- |
| `get_connected_instances` | list the open Studios |
| `get_place_info` | name, IDs and settings of the place |
| `get_project_structure` | the tree of objects |
| `search_objects` | find objects by name, class or property |
| `get_instance_properties` | all properties of an object |
| `get_attributes` | all attributes of an object |
| `selection` | read or set the selection, or frame it in the view |

## Scripts

| Tool | What it does |
| --- | --- |
| `get_script_source` | read one or several scripts, or parts of them |
| `grep_scripts` | search in all scripts |
| `edit_script_lines` | exact replacements in one or several scripts |
| `find_and_replace_in_scripts` | one replacement in many scripts, with a preview |
| `insert_script_lines` | add lines |
| `delete_script_lines` | remove lines |
| `set_script_source` | replace a whole script |

## Change the place

| Tool | What it does |
| --- | --- |
| `set_properties` | several properties of an object at once |
| `execute_luau` | run any Luau code in Studio |
| `save_place` | save like Ctrl+S, without publishing |
| `import_rbxm` | load a model file |
| `export_rbxm` | save objects as a model file |

## Play and test

| Tool | What it does |
| --- | --- |
| `solo_playtest` | start or stop a playtest |
| `multiplayer_playtest` | a playtest with several players |
| `eval_server_runtime` | run code on the live server, or wait until something is true |
| `eval_client_runtime` | the same on a client |
| `simulate_mouse_input` | click, move and scroll in the game |
| `simulate_keyboard_input` | press keys or type text |
| `get_runtime_logs` | the output of the server and the clients |
| `breakpoints` | breakpoints and log points |

## Pictures and video

| Tool | What it does |
| --- | --- |
| `capture_screenshot` | the view, one object from a chosen side, or a sheet of frames |
| `capture_video` | record the view with FFmpeg 8 or newer |
| `capture_device_matrix` | the same view on up to six devices |

## Devices and network

| Tool | What it does |
| --- | --- |
| `set_device_simulator` | act like a phone, tablet or console |
| `get_device_simulator_state` | what is simulated, and the list of devices |
| `set_network_profile` | delay and packet loss |
| `get_simulation_state` | all simulation that is on |
| `reset_simulation_state` | turn it off |

## Speed and memory

| Tool | What it does |
| --- | --- |
| `capture_script_profiler` | which functions take the time |
| `capture_micro_profiler` | frame times of the engine and the game |
| `get_memory_breakdown` | memory by category |
| `get_scene_analysis` | what in the scene costs the most |

## Creator Store and models

| Tool | What it does |
| --- | --- |
| `search_assets` | search the Creator Store |
| `get_asset_details` | details of an asset |
| `get_asset_thumbnail` | its picture |
| `preview_asset` | look inside before inserting it |
| `insert_asset` | insert it, without scripts and package links |
| `generate_model` | make a model from text or a picture |
| `upload_asset` | upload a file to Roblox (key) |
| `import_from_blender` | bring a model over from the open Blender (key) |

## Roblox account

| Tool | What it does |
| --- | --- |
| `manage_monetization` | game passes and developer products (key) |
| `manage_experience` | title, devices, private servers and more (key) |

## Studio windows and help

| Tool | What it does |
| --- | --- |
| `manage_instance` | open or close Studio, or list versions of a place |
| `get_request_status` | the result of a call that took longer |
| `get_roblox_docs` | the official documentation |
| `get_roblox_skills` | guides from Roblox, and ponytail |
| `call_service` | your own web services, see [Settings](settings.md#your-own-services) |
