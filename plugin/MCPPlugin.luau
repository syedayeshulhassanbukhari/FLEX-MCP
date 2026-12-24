-- The original start script (chrrxs/robloxstudio-mcp, MIT) under our name, without its update check.
local TS = require(script.include.RuntimeLib)
local State = TS.import(script, script, "modules", "State")
local UI = TS.import(script, script, "modules", "UI")
local Communication = TS.import(script, script, "modules", "Communication")
local ClientBroker = TS.import(script, script, "modules", "ClientBroker")
local ServerUrlSettings = TS.import(script, script, "modules", "ServerUrlSettings")
local _EvalBridges = TS.import(script, script, "modules", "EvalBridges")
local cleanupEditBridgeArtifacts = _EvalBridges.cleanupEditBridgeArtifacts
local ensureRuntimeBridgeInstalled = _EvalBridges.ensureRuntimeBridgeInstalled
local RuntimeLogBuffer = TS.import(script, script, "modules", "RuntimeLogBuffer")
local StopPlayMonitor = TS.import(script, script, "modules", "StopPlayMonitor")
local StudioWebSocket = TS.import(script, script, "modules", "StudioWebSocket")
local PluginSession = TS.import(script, script, "modules", "PluginSession")
local PlayStatus = TS.import(script, script, "modules", "PlayStatus")
local BreakpointHandlers = TS.import(script, script, "modules", "handlers", "BreakpointHandlers")
local RenderMonitor = TS.import(script, script, "modules", "RenderMonitor")
-- Track render-loop liveness so input/screenshot tools can report "window
-- minimized / not rendering" instead of silently no-op'ing. No-op in the
-- server DM (RenderStepped can't connect there).
RenderMonitor.start()
-- Attach the per-peer LogService.MessageOut listener as early as possible so
-- boot-time prints from the user's place scripts are captured. Powers the
-- get_runtime_logs MCP tool. Idempotent; safe to call before UI.init().
RuntimeLogBuffer.install()
-- Share the plugin reference with the stop-play signaling module so both the
-- edit DM (write the flag) and the play-server DM (read+act on the flag) can
-- access plugin:SetSetting/GetSetting.
StopPlayMonitor.init(plugin)
BreakpointHandlers.init(plugin)
ServerUrlSettings.init(plugin)
-- Before anything reads place keys: an edit session removes MCP attributes
-- that older plugin versions saved into the place, and hands its topology to
-- playtest DataModels through plugin settings instead.
PluginSession.init(plugin, {
	getServerUrl = function()
		return State.getActiveConnection().serverUrl
	end,
})
local startupRole = ClientBroker.forkRole()
local function applyRememberedServerUrl()
	if startupRole == "client" then
		return nil
	end
	local rememberedServerUrl = ServerUrlSettings.readServerUrl()
	if rememberedServerUrl == nil then
		return nil
	end
	local conn = State.getActiveConnection()
	conn.serverUrl = rememberedServerUrl
	local port = ServerUrlSettings.extractPort(rememberedServerUrl)
	if port ~= nil then
		conn.port = port
	end
	ClientBroker.setServerUrl(rememberedServerUrl)
end
applyRememberedServerUrl()
-- Play DataModels do not reliably fire Plugin.Unloading before Studio tears
-- down their VM. Close the persistent WebStreamClient while BindToClose still
-- gives this server peer a live execution context; otherwise each play cycle
-- can retain one native WebSocket until Studio itself is restarted. The
-- transport unregisters the server peer on that socket and waits at most two
-- seconds for the server to close it, so no HTTP request can hold up shutdown.
if startupRole == "server" then
	game:BindToClose(StudioWebSocket.suspendForShutdown)
end
UI.init(plugin)
local elements = UI.getElements()
-- The pictures of assets/icon, uploaded and public.
local ICON_DISCONNECTED = "rbxassetid://116527350937708"
local ICON_CONNECTING = "rbxassetid://87218437293641"
local ICON_CONNECTED = "rbxassetid://94160787862028"
local TOOLBAR_REGISTRATION_DELAY_SECONDS = 1
local toolbarButtonRegistered = false
local function registerToolbarButton()
	if toolbarButtonRegistered then
		return nil
	end
	toolbarButtonRegistered = true
	local toolbar = plugin:CreateToolbar("FLEX MCP")
	local button = toolbar:CreateButton("FLEX MCP", "Connection, keys and activity of Claude in this Studio", ICON_DISCONNECTED)
	UI.setToolbarButton(button, {
		disconnected = ICON_DISCONNECTED,
		connecting = ICON_CONNECTING,
		connected = ICON_CONNECTED,
	})
	button.Click:Connect(function()
		elements.screenGui.Enabled = not elements.screenGui.Enabled
	end)
end
elements.connectButton.Activated:Connect(function()
	local conn = State.getActiveConnection()
	if conn and conn.isActive then
		Communication.deactivatePlugin()
	else
		Communication.activatePlugin()
	end
end)
plugin.Unloading:Connect(function()
	Communication.deactivateAll()
end)
UI.updateUIState()
task.delay(TOOLBAR_REGISTRATION_DELAY_SECONDS, registerToolbarButton)
--* Runs one startup step so that its failure cannot skip the steps after it. 
local function runStartupStep(description, step)
	local ok, err = pcall(step)
	if not ok then
		warn(`[robloxstudio-mcp] {description} failed: {err}`)
	end
end
-- Auto-activate per Peer. Runtime plugin VMs can load before their first
-- Heartbeat; task.delay() would then wait behind the very multiplayer startup
-- that needs this Peer to register. Start runtime initialization immediately,
-- while retaining the short UI settling delay for the edit Peer.
local function autoActivatePeer()
	local role = startupRole
	if role == "edit" then
		cleanupEditBridgeArtifacts()
	else
		local result = ensureRuntimeBridgeInstalled()
		if not result.installed then
			warn(`[robloxstudio-mcp] Runtime eval bridge install failed: {result.error}`)
		end
	end
	if role == "server" then
		-- Yields until this playtest server knows which edit session (or
		-- multiplayer group) it belongs to, so it registers under that identity.
		-- On failure the server still registers, under its own identity.
		runStartupStep("Playtest topology resolution", function()
			return PluginSession.resolveRuntimeTopology()
		end)
	end
	if role == "edit" or role == "server" then
		runStartupStep(`Automatic {role} Peer activation`, function()
			local conn = State.getActiveConnection()
			if not conn.isActive then
				if role == "server" then
					local _condition = PluginSession.getInheritedServerUrl()
					if _condition == nil then
						_condition = ServerUrlSettings.readServerUrl()
						if _condition == nil then
							_condition = ClientBroker.DEFAULT_MCP_URL
						end
					end
					local inheritedServerUrl = _condition
					conn.serverUrl = ServerUrlSettings.normalizeServerUrl(inheritedServerUrl)
					elements.urlInput.Text = conn.serverUrl
					local port = ServerUrlSettings.extractPort(conn.serverUrl)
					if port ~= nil then
						conn.port = port
					end
					ClientBroker.setServerUrl(conn.serverUrl)
				end
				-- Defensive default: in invisible play-DM UIs, the input field
				-- may not be populated by the time we activate.
				if conn.serverUrl == nil or conn.serverUrl == "" then
					conn.serverUrl = ClientBroker.DEFAULT_MCP_URL
					elements.urlInput.Text = conn.serverUrl
				end
				Communication.activatePlugin()
			end
		end)
	end
	if role == "server" then
		runStartupStep("Client broker setup", function()
			return ClientBroker.setupServerBroker()
		end)
		PlayStatus.share(State.getActiveConnection())
		-- The play-server DM is the only one where StudioTestService:EndTest is
		-- legal, so the stop-play monitor lives here. It consumes tokenized
		-- stop requests from plugin settings and acknowledges EndTest results.
		runStartupStep("Stop-play monitor startup", function()
			return StopPlayMonitor.startMonitor({
				beforeEndTest = StudioWebSocket.suspendForShutdown,
				afterEndTestFailure = StudioWebSocket.resumeAfterShutdownFailure,
			})
		end)
	elseif role == "client" then
		PlayStatus.follow(UI.updateUIState)
		ClientBroker.setupClientBroker()
	end
end
if startupRole == "edit" then
	task.delay(2, autoActivatePeer)
else
	autoActivatePeer()
end
