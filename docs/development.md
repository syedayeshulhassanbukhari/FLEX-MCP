# Development

## How it works

The first session owns port 58741 and talks to Studio. Every other session forwards its calls to that one, and takes the port over when it closes. Tools that use your API key or sign-in always run in the session that was asked.

| File | What it holds |
| --- | --- |
| `src/main.rs` | startup, the stdio loop, owning the port or forwarding |
| `src/mcp.rs` | the MCP protocol, argument checks, reply format |
| `src/bridge.rs` | connected Studios, routing, the life of each request |
| `src/http.rs` | the HTTP and WebSocket server the plugin connects to |
| `src/tools.rs` | which tool runs what; scripts, properties, evals, logs, input |
| `src/playtest.rs`, `src/simulation.rs` | playtests; network and device simulation |
| `src/capture.rs`, `src/window.rs`, `src/images.rs` | screenshots, reading Studio's window, PNG and JPEG |
| `src/save.rs` | saving the place |
| `src/video.rs` | video, recorded by FFmpeg |
| `src/profiler.rs`, `src/analysis.rs`, `src/libmp.rs` | MicroProfiler: recording, analysis, Roblox's capture reader |
| `src/launches.rs`, `src/processes.rs`, `src/studio.rs` | starting, finding and closing Studio |
| `src/assets.rs`, `src/generate.rs`, `src/rbxm.rs` | Creator Store, uploads, generated models, model files |
| `src/monetization.rs`, `src/experience.rs`, `src/cloud.rs`, `src/web.rs` | products and experience settings; Roblox's web APIs |
| `src/blender.rs`, `src/export.py` | models from Blender: the connection, and the export that runs inside Blender |
| `src/docs.rs`, `src/skills.rs` | Roblox documentation and skills |
| `src/compact.rs` | short replies for `--compact` |
| `src/services.rs` | the Keys page of the panel, and `call_service` |
| `src/setup.rs` | settings file, auth token and plugin install |
| `src/installer.rs`, `src/apps.rs` | the setup; the AI apps it knows and their settings files |
| `src/check.rs` | Check my setup |
| `plugin/`, `build.rs` | our own plugin scripts; the build puts them into the plugin from `assets/`: those in `plugin/` replace a script of the same name, those in `plugin/added/` are new |
| `assets/ponytail.md` | the ponytail skill |
| `assets/icon/` | the F of the toolbar button: plain when connected, amber dot while connecting, grey dot when off. Studio loads the uploaded copies named in `plugin/MCPPlugin.luau` |
| `npm/` | the npm package, a small starter around the same program |
| `install.ps1`, `.env.example` | builds and installs from the source; the template of the settings file |

## Build

Install [Rust](https://rustup.rs) with the MSVC toolchain, then:

```
cargo build --release
```

The Studio plugin is built into the program, so a change in `plugin/` needs a new build as well. `robloxstudio-mcp.exe --install-plugin` installs only the plugin; restart Studio afterwards.

## Test

The tests compare the replies with those of the npm package `@chrrxs/robloxstudio-mcp` 3.7.0, which has the same protocol. They use a fake Studio, a fake Roblox website and a fake FFmpeg on test ports, and never touch a real Studio. Only the documentation checks in `parity.mjs` read from the internet.

```
cargo test
cargo build --bins --examples
cargo build --release --bins --examples
node tests/<name>.mjs <dist/index.js of the npm package> <server> [part of a scenario name]
```

| Test | Server | Checks |
| --- | --- | --- |
| `parity.mjs` | release | every kind of call, routing, errors; add `--compact` or `--compact --defer-tools` |
| `fuzz.mjs` | release | thousands of random calls, valid and broken; prints a seed that repeats them |
| `sessions.mjs` | release | several sessions, takeover, cancelling, reconnects |
| `playtest.mjs` | release | playtests, simulation, imports |
| `capture.mjs` | release | screenshots, video, MicroProfiler |
| `web.mjs` | debug | tools that use Roblox's websites |
| `instances.mjs` | debug | starting and closing Studio |

Five more tests do not need the npm package: `node tests/setup.mjs <server>` runs the setup and its check for every app in temporary home folders, `node tests/settings.mjs <debug server>` checks saving keys, the check of the panel, and `call_service`, `node tests/flex.mjs <server>` checks the additions to scripts and pictures (not undo, which needs a real Studio), `node tests/blender.mjs <debug server> <blender.exe>` uses a real Blender without a window and with factory settings, and `node tests/install.mjs` runs `install.ps1` with stand-ins in a temporary home folder.

Tests can run at the same time with different `PARITY_PORT` values. `tests/captures` holds MicroProfiler captures: `recorded.gprx` is from LibMP's own test data, `make_captures.cpp` made the others.

## Publish a version

Set the version in `Cargo.toml`, `npm/package.json` and `server.json` (twice), and describe it in `CHANGELOG.md`. The panel shows it too. `VERSION` in `src/main.rs` is another number: the version of the plugin in `assets/`, which the plugin and server compare before they connect.

On GitHub: Releases > Draft a new release > choose a new tag, such as `v1.3.0` > Publish. `.github/workflows/release.yml` then builds the program and adds `FLEX-MCP-Setup.exe` and the npm package `flex-roblox-mcp-<version>.tgz` to that release.

On npm: download the `.tgz` from the release, and run `npm login` and `npm publish flex-roblox-mcp-<version>.tgz`. A version can be published only once. 1.3.0 has no `mcpName`, which the MCP registry needs, so start with a later one.

In the [official MCP registry](https://modelcontextprotocol.io/registry/quickstart), after npm: run `mcp-publisher login github` and `mcp-publisher publish` in this folder. It reads `server.json`, whose name must be the `mcpName` in `npm/package.json`.
