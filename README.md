# FLEX Roblox MCP: Roblox Studio MCP server for Claude, Cursor, Codex and more

FLEX Roblox MCP (FLEX MCP for short) is a free, open-source MCP server for Windows that connects AI apps to Roblox Studio. Claude, Codex, Cursor, VS Code and others can then read and edit scripts, build, playtest, take pictures and more, with 54 tools.

[![Watch the one-minute video: AI builds, tests and fixes a small game in Roblox Studio](docs/video.jpg)](https://youtu.be/4YKqx5QJchA)

*Click the picture to watch the one-minute video. It was recorded in Studio with prepared requests, and waiting times are cut.*

![The panel in Studio: Home, Check my setup, Keys and Activity](docs/panel.png)

## Install

1. Download **`FLEX-MCP-Setup.exe`** from the [newest release](https://github.com/syedayeshulhassanbukhari/FLEX-MCP/releases/latest) and double-click it. It is not signed, so Windows may ask: More info > Run anyway.
2. Press Enter to add FLEX to all AI apps on your PC, or type the numbers of the ones you want.
3. Restart Studio and those apps. In Studio, open Plugins > **FLEX MCP**: it says **Connected**.

With Node.js you can also run `npx -y flex-roblox-mcp --setup` instead of steps 1 and 2.

It sets up Claude Code and Desktop, Codex, Cursor, VS Code, Antigravity, Gemini CLI, Windsurf, Copilot CLI, OpenCode, Zed, Cline, Roo Code, Kiro, LM Studio and more, and backs up each settings file first. [All apps and options](docs/installation.md)

Then just ask, for example:

- "Find every script that changes the player's coins and explain how they work together."
- "Add a sprint button, start a playtest and check that it works."
- "Take a picture of the shop from the front and fix what looks wrong."

## What makes it easy

- **One undo for each change.** Ctrl+Z takes back everything the AI did in one step, script text included.
- **Broken code is not saved.** An edit that would stop a working script from compiling is refused and marked; the other scripts of the same edit are saved.
- **Several scripts in one call**, for reading and for editing.
- **Pictures from any side** of an object, and video of the view.
- **Playtests** with one or more players, with mouse, keyboard, logs and live code.
- **Keys stay on your PC.** You paste them in the panel, and the AI never sees them.
- **Check my setup** finds mistakes in settings, keys, plugin and apps, and says how to fix them.
- **Models from Blender** with one request.

## Compared with the original

FLEX is a rewrite in Rust of [robloxstudio-mcp](https://github.com/Chrrxs/robloxstudio-mcp) 3.7.0 and answers the same calls in the same way. Measured in December 2026 on one PC, with FLEX 1.0:

| | FLEX | Original |
| --- | --- | --- |
| Start of the server | 14 ms | 529 ms |
| Memory while idle | 3 MB | 84 MB |
| Calls for one task: find, read and edit 5 scripts, picture, undo | 5 | 14 |
| Time for that task | 1.34 s | 1.24 s |
| Scripts that one undo restores after it | 5 of 5 | 0 of 5 |

Studio itself takes most of the time, so work in Studio is not faster. The gain is in fewer calls, undo and safety.

## Questions

**How is it different from the MCP server built into Roblox Studio?**
[Roblox's own server](https://create.roblox.com/docs/studio/mcp) comes with Studio, also works on Mac, and can create meshes, materials and avatars from text. FLEX is a separate program for Windows. It adds things that Roblox's tool list did not name in December 2026: edits to several scripts in one call, playtests with several players, breakpoints, profilers, models from Blender and a panel that checks your setup. If you only need the basics, start with Roblox's own.

**Which AI apps work with it?**
The setup supports 22. It is tested with Claude Code; for the other apps it writes the settings, but not each one has been tried yet. [Tell us](https://github.com/syedayeshulhassanbukhari/FLEX-MCP/issues) how yours works.

**Does it cost anything?**
No. FLEX is free under the MIT licence. Your AI app may need its own plan.

## Look at the tools online

[![FLEX MCP on Glama](https://glama.ai/mcp/servers/syedayeshulhassanbukhari/FLEX-MCP/badges/score.svg)](https://glama.ai/mcp/servers/syedayeshulhassanbukhari/FLEX-MCP) [![FLEX MCP for Roblox Studio — listed on Serverdex](https://serverdex.io/brand/badge.svg)](https://serverdex.io/server/io-github-syedayeshulhassanbukhari-flex-roblox-mcp?utm_source=badge)

FLEX is listed [on Glama](https://glama.ai/mcp/servers/syedayeshulhassanbukhari/FLEX-MCP), a directory of MCP servers that checks their tools and gives them a score. FLEX is also in the [official MCP registry](https://registry.modelcontextprotocol.io/v0/servers?search=flex-roblox-mcp) and [on npm](https://www.npmjs.com/package/flex-roblox-mcp). To work in your own place, install it on your PC.

## Documentation

| Page | |
| --- | --- |
| [Installation](docs/installation.md) | every app, options, update, removal, npm, source |
| [Settings and keys](docs/settings.md) | keys, Open Cloud permissions, Check my setup, your own services |
| [Features](docs/features.md) | undo, script edits, pictures, saving, Blender |
| [Tools](docs/tools.md) | all 54 tools |
| [Troubleshooting](docs/troubleshooting.md) | when something does not work |
| [Development](docs/development.md) | how it works, build, test, publish |
| [Changes](CHANGELOG.md) | what is new in each version |

## Good to know

- The AI can change everything in the open place. Save before big changes, and give an Open Cloud key only the permissions you need.
- Windows only.
- Made by [Ayesh Ul Hassan](https://syedayeshulhassanbukhari.github.io/sudo-ayesh/project/flex-mcp/).
- FLEX is not made or endorsed by Roblox or by the makers of the AI apps.

## Credits and licences

MIT, see [LICENSE](LICENSE). FLEX builds on [Chrrxs/robloxstudio-mcp](https://github.com/Chrrxs/robloxstudio-mcp) (MIT): `assets/MCPPlugin.rbxmx` is its Studio plugin, and the tool list, the guide and the protocol come from there.

- `assets/libmp.wasm` is Roblox's [LibMP](https://github.com/Roblox/libmp), see `assets/libmp-LICENSES.txt`.
- `assets/ponytail.md` is the [ponytail](https://github.com/DietrichGebert/ponytail) skill by DietrichGebert, MIT, see `assets/ponytail-LICENSE.txt`.
