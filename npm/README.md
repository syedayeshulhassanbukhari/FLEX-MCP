# FLEX Roblox MCP: Roblox Studio MCP server

FLEX Roblox MCP (FLEX MCP for short) connects AI apps such as Claude, Codex, Cursor and VS Code to Roblox Studio. Windows 10 or 11.

```
npx -y flex-roblox-mcp --setup
```

finds the AI apps on this PC, adds FLEX to the ones you choose, and installs the Studio plugin. Every settings file is backed up first. Restart Studio and the apps afterwards.

Or add it to one app yourself: command `npx`, arguments `-y flex-roblox-mcp@latest --auto-install-plugin`.

`npx -y flex-roblox-mcp --check` looks for mistakes in your settings, keys, plugin and apps, and `--remove` takes FLEX out again.
