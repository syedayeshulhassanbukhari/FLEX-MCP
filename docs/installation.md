# Installation

Needs Windows 10 or 11 and [Roblox Studio](https://create.roblox.com/). No Rust and no Node.js.

1. Download `FLEX-MCP-Setup.exe` from the [newest release](https://github.com/syedayeshulhassanbukhari/FLEX-MCP/releases/latest) and double-click it. The program is not signed, so Windows may show "Windows protected your PC": choose More info > Run anyway.
2. It lists the AI apps on this PC. Press Enter for all of them, or type the numbers you want, like `1 3`.
3. Close Studio completely and open it again, and restart those apps.
4. In Studio, open the **Plugins** tab and press **FLEX MCP**. The panel says **Connected** as soon as an AI app is running.

## What the setup changes

The setup copies itself to `%USERPROFILE%\.robloxstudio-mcp`, creates the settings file there, installs the Studio plugin, and adds FLEX to each app. In the settings of an app it changes only this one entry; comments and everything else stay, and a backup named `<file>.before-flex-1` is put next to it. An entry that starts the original `robloxstudio-mcp` is switched to FLEX and keeps its name, options and environment. Roblox's own `Roblox_Studio` server is never touched. If a file has a mistake in it, the setup leaves it alone and shows what to paste.

| App | Name | Settings file |
| --- | --- | --- |
| Claude Code | `claude-code` | `~/.claude.json`, also entries of single projects |
| Claude Desktop | `claude-desktop` | `%APPDATA%/Claude/claude_desktop_config.json`, or the one of the Store version |
| Codex | `codex` | `~/.codex/config.toml` |
| Cursor | `cursor` | `~/.cursor/mcp.json` |
| VS Code, VS Code Insiders | `vscode`, `vscode-insiders` | `%APPDATA%/Code/User/mcp.json` |
| Antigravity | `antigravity` | `~/.gemini/config/mcp_config.json` or `~/.gemini/antigravity/mcp_config.json` |
| Gemini CLI | `gemini` | `~/.gemini/settings.json` |
| Windsurf, Devin Desktop | `windsurf`, `devin` | `~/.codeium/windsurf/mcp_config.json`, `%APPDATA%/devin/mcp_config.json` |
| Copilot CLI | `copilot` | `~/.copilot/mcp-config.json` |
| OpenCode | `opencode` | `~/.config/opencode/opencode.json` or `.jsonc` |
| Zed | `zed` | `%APPDATA%/Zed/settings.json` |
| Cline, Roo Code | `cline`, `roo` | in VS Code's `globalStorage` |
| Kiro, LM Studio, Qwen Code, JetBrains Junie, Amazon Q, Kimi CLI, Augment | `kiro`, `lmstudio`, `qwen`, `junie`, `amazonq`, `kimi`, `augment` | see `src/apps.rs` |

In a terminal, with the downloaded or the installed program:

```
FLEX-MCP-Setup.exe --setup                 all apps, asks first
FLEX-MCP-Setup.exe --setup cursor codex    only these
FLEX-MCP-Setup.exe --setup --yes           all apps, asks nothing
FLEX-MCP-Setup.exe --list                  which apps use FLEX
FLEX-MCP-Setup.exe --check                 Check my setup
FLEX-MCP-Setup.exe --remove                take it out again
```

To update, run the newest setup. `--remove` takes FLEX out of the apps and deletes the Studio plugin; the folder `%USERPROFILE%\.robloxstudio-mcp` stays, because it holds your keys.

## With npm

Only after the package has been published on npm; until then, use the setup above. Needs Node.js. `npx -y flex-roblox-mcp --setup` runs the same setup, or add FLEX to one app:

```
claude mcp add robloxstudio -s user -- npx -y flex-roblox-mcp@latest --auto-install-plugin
codex mcp add robloxstudio -- npx -y flex-roblox-mcp@latest --auto-install-plugin
agy mcp add robloxstudio -- npx -y flex-roblox-mcp@latest --auto-install-plugin
```

## Any other app

For example Goose or Continue. Run the setup once, then give the app this command, written out in full: `%USERPROFILE%\.robloxstudio-mcp\robloxstudio-mcp.exe`, with the argument `--auto-install-plugin`. In JSON:

```json
{
  "mcpServers": {
    "robloxstudio": {
      "command": "C:\\Users\\<you>\\.robloxstudio-mcp\\robloxstudio-mcp.exe",
      "args": ["--auto-install-plugin"]
    }
  }
}
```

Optional arguments: `--compact` gives shorter replies, and `--defer-tools` loads special tools only when they are needed, in apps that support it.

## From the source

Install [Rust](https://rustup.rs), clone this project and run this in its folder:

```
powershell -ExecutionPolicy Bypass -File install.ps1
```

It also installs winget and FFmpeg (`Gyan.FFmpeg`, needed by `capture_video`) and accepts the terms of both.

## Other systems

FLEX is made for Windows and only tested there. Video, pictures of Studio's window, `save_place`, and starting or closing Studio do not work anywhere else.
