#!/usr/bin/env node
// Starts the program with the same arguments. npx -y flex-roblox-mcp --setup installs it for all AI apps on this PC.
const { spawn } = require('node:child_process');
const child = spawn(require('node:path').join(__dirname, 'robloxstudio-mcp.exe'), process.argv.slice(2), { stdio: 'inherit' });
child.on('error', (error) => { console.error(`FLEX MCP could not start: ${error.message}`); process.exit(1); });
child.on('exit', (code) => process.exit(code ?? 1));
