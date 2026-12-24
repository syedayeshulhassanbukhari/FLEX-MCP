# Settings and keys

Never paste a key into the chat. Paste it in Studio: the FLEX MCP button in the Plugins tab, page Keys. Give each key a name, add as many as you like, and save them together. Lines like `NAME=key` can be pasted into a name box all at once. Keys work at once, are stored only on this PC, and the panel never shows them again.

The panel writes to `%USERPROFILE%\.robloxstudio-mcp\.env`, which also holds the options that are not in the panel; `.env.example` explains each one. After changing options in the file, restart your AI app. Variables in the MCP config win over the file. A `.env` in the current folder is ignored on purpose, because a downloaded project could use it to name programs to run. `ROBLOX_STUDIO_ENV_FILE` picks another file.

## Options in the settings file

| Name | What it does |
| --- | --- |
| `ROBLOX_OPEN_CLOUD_API_KEY` | Open Cloud key from [create.roblox.com/dashboard/credentials](https://create.roblox.com/dashboard/credentials) |
| `ROBLOX_CREATOR_USER_ID` or `ROBLOX_CREATOR_GROUP_ID` | who owns uploaded assets; the group wins when both are set |
| `ROBLOSECURITY` | sign-in cookie, only for uploading decals without a key. It gives full access to the account, so prefer the key |
| `BLENDER_PORT` | port of Blender's MCP add-on, normally 9876 |
| `ROBLOX_STUDIO_FFMPEG`, `ROBLOX_STUDIO_EXE`, `MCP_PLUGINS_DIR` | paths, only needed when they are not found by themselves |
| `ROBLOX_STUDIO_HOST_CAPTURE=0` | never take pictures or videos of Studio's window from outside Studio |
| `ROBLOX_STUDIO_TEST_WINDOW_CLEANUP=0` | never close the windows of multiplayer tests |
| `ROBLOX_STUDIO_MCP_RESPONSE_BUDGET_MS` | how long a call may wait before it answers "pending", normally 25000 |
| `ROBLOX_STUDIO_HOST`, `ROBLOX_STUDIO_PORT`, `ROBLOX_STUDIO_AUTH_TOKEN`, `ROBLOX_STUDIO_ALLOWED_ORIGINS`, `ROBLOX_STUDIO_NO_AUTH` | the connection; the Studio plugin expects the defaults |

## Permissions of the Open Cloud key

Give the key only what you want your AI app to use.

| Tools | Permissions |
| --- | --- |
| `upload_asset`, `import_from_blender` | `asset:read`, `asset:write` |
| `manage_monetization` | `developer-product:read`, `developer-product:write`, `game-pass:read`, `game-pass:write` |
| `manage_experience` | `universe:write`, `universe.place:write` |
| `preview_asset` with sound | `legacy-asset:manage` |

## Check my setup

The button is on the Home and Keys pages of the FLEX MCP panel; `--check` does the same in a terminal. What needs attention comes first, with the way to fix it:

- **Settings file:** lines that cannot be read, wrong or misspelled names, names that are there twice, example text, paths that do not exist, and values that an AI app overrides.
- **Open Cloud key:** Roblox is asked whether the key is valid, when it expires, which tools its permissions are good for, and whether it may upload for your user or group.
- **Saved services:** whether their web addresses answer. The keys are not sent.
- **Programs:** the Studio plugin, the AI apps (also those that still start the original server), FFmpeg and Blender.

It only looks and changes nothing. Keys are never shown, and the Open Cloud key goes only to Roblox.

## Your own services

With a web address, a key becomes a service that Claude can use with `call_service`, without ever seeing the key. For example a task board: name `taskBoard`, its key, and `https://board.example.com`. A name without an ending like `_KEY` or `_TOKEN` gets `_TOKEN`, so this one is saved as `TASKBOARD_TOKEN`. Keys without an address are for scripts: `node --env-file="<the file>" script.js`.

- The key is sent as `Authorization: Bearer`, and only to the saved address. Services that expect it in another form are not supported yet.
- Addresses need https, except on this PC. A changed address needs the key again.
- Programs to run cannot be set in the panel, only in the file, because other programs on this PC can reach the panel's port as well.
