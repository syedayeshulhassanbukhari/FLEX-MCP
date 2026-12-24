-- The original script (chrrxs/robloxstudio-mcp, MIT) with our panel: it reports each request and the connection to UI,
-- and no longer asks npm for updates of the original. It also has the endpoints of ScriptBatch and CameraView, checks scripts before they are saved, and gives each change an undo step.
local TS = require(script.Parent.Parent.include.RuntimeLib)
local _services = TS.import(script, script.Parent.Parent, "node_modules", "@rbxts", "services")
local RunService = _services.RunService
local State = TS.import(script, script.Parent, "State")
local Utils = TS.import(script, script.Parent, "Utils")
local UI = TS.import(script, script.Parent, "UI")
TS.import(script, script.Parent, "ScriptCheck") -- before the handlers, which it guards
TS.import(script, script.Parent, "ReplaceBatch") -- also before them
local cleanupEditBridgeArtifacts = TS.import(script, script.Parent, "EvalBridges").cleanupEditBridgeArtifacts
local QueryHandlers = TS.import(script, script.Parent, "handlers", "QueryHandlers")
local PropertyHandlers = TS.import(script, script.Parent, "handlers", "PropertyHandlers")
local ScriptHandlers = TS.import(script, script.Parent, "handlers", "ScriptHandlers")
local MetadataHandlers = TS.import(script, script.Parent, "handlers", "MetadataHandlers")
local TestHandlers = TS.import(script, script.Parent, "handlers", "TestHandlers")
local AssetHandlers = TS.import(script, script.Parent, "handlers", "AssetHandlers")
local CaptureHandlers = TS.import(script, script.Parent, "handlers", "CaptureHandlers")
local InputHandlers = TS.import(script, script.Parent, "handlers", "InputHandlers")
local LogHandlers = TS.import(script, script.Parent, "handlers", "LogHandlers")
local SerializationHandlers = TS.import(script, script.Parent, "handlers", "SerializationHandlers")
local MemoryHandlers = TS.import(script, script.Parent, "handlers", "MemoryHandlers")
local SceneAnalysisHandlers = TS.import(script, script.Parent, "handlers", "SceneAnalysisHandlers")
local BreakpointHandlers = TS.import(script, script.Parent, "handlers", "BreakpointHandlers")
local ScriptProfilerHandlers = TS.import(script, script.Parent, "handlers", "ScriptProfilerHandlers")
local MicroProfilerHandlers = TS.import(script, script.Parent, "handlers", "MicroProfilerHandlers")
local GenerateModelHandlers = TS.import(script, script.Parent, "handlers", "GenerateModelHandlers")
local EvalRuntimeHandlers = TS.import(script, script.Parent, "handlers", "EvalRuntimeHandlers")
local SimulationHandlers = TS.import(script, script.Parent, "handlers", "SimulationHandlers")
local ClientBroker = TS.import(script, script.Parent, "ClientBroker")
local ServerUrlSettings = TS.import(script, script.Parent, "ServerUrlSettings")
local PluginSession = TS.import(script, script.Parent, "PluginSession")
local StudioWebSocket = TS.import(script, script.Parent, "StudioWebSocket")
local PathGuard = TS.import(script, script.Parent, "PathGuard")
local UndoSteps = TS.import(script, script.Parent, "UndoSteps")
local ScriptBatch = TS.import(script, script.Parent, "ScriptBatch")
local CameraView = TS.import(script, script.Parent, "CameraView")
TestHandlers.setClientProxyDescriber(ClientBroker.describeClientProxies)
local assignedRole
local lastReadyPlaceKey
local initialRole = PluginSession.getRole()
local routeMap = {
	["/api/file-tree"] = QueryHandlers.getFileTree,
	["/api/search-files"] = QueryHandlers.searchFiles,
	["/api/place-info"] = QueryHandlers.getPlaceInfo,
	["/api/search-objects"] = QueryHandlers.searchObjects,
	["/api/instance-properties"] = QueryHandlers.getInstanceProperties,
	["/api/search-by-property"] = QueryHandlers.searchByProperty,
	["/api/class-info"] = QueryHandlers.getClassInfo,
	["/api/project-structure"] = QueryHandlers.getProjectStructure,
	["/api/grep-scripts"] = QueryHandlers.grepScripts,
	["/api/set-properties"] = PropertyHandlers.setProperties,
	["/api/get-script-source"] = ScriptHandlers.getScriptSource,
	["/api/set-script-source"] = ScriptHandlers.setScriptSource,
	["/api/edit-script-lines"] = function(data)
		return ScriptBatch.editScript(data, ScriptHandlers.editScriptLines)
	end,
	["/api/edit-scripts"] = ScriptBatch.editScripts,
	["/api/insert-script-lines"] = ScriptHandlers.insertScriptLines,
	["/api/delete-script-lines"] = ScriptHandlers.deleteScriptLines,
	["/api/get-attributes"] = MetadataHandlers.getAttributes,
	["/api/get-selection"] = MetadataHandlers.getSelection,
	["/api/set-selection"] = MetadataHandlers.setSelection,
	["/api/focus-viewport"] = MetadataHandlers.focusViewport,
	["/api/camera-view"] = CameraView.cameraView,
	["/api/execute-luau"] = MetadataHandlers.executeLuau,
	["/api/eval-runtime"] = EvalRuntimeHandlers.evalRuntime,
	["/api/start-playtest"] = TestHandlers.startPlaytest,
	["/api/stop-playtest"] = TestHandlers.stopPlaytest,
	["/api/multiplayer-test-start"] = TestHandlers.multiplayerTestStart,
	["/api/multiplayer-test-state"] = TestHandlers.multiplayerTestState,
	["/api/multiplayer-test-add-players"] = TestHandlers.multiplayerTestAddPlayers,
	["/api/multiplayer-test-leave-client"] = TestHandlers.multiplayerTestLeaveClient,
	["/api/multiplayer-test-end"] = TestHandlers.multiplayerTestEnd,
	["/api/insert-asset"] = AssetHandlers.insertAsset,
	["/api/preview-asset"] = AssetHandlers.previewAsset,
	["/api/capture-screenshot"] = CaptureHandlers.captureScreenshot,
	["/api/capture-studio"] = CaptureHandlers.captureStudio,
	["/api/capture-begin"] = CaptureHandlers.captureBegin,
	["/api/capture-read"] = CaptureHandlers.captureRead,
	["/api/capture-markers"] = CaptureHandlers.captureMarkers,
	["/api/simulate-mouse-input"] = InputHandlers.simulateMouseInput,
	["/api/simulate-keyboard-input"] = InputHandlers.simulateKeyboardInput,
	["/api/find-and-replace-in-scripts"] = ScriptHandlers.findAndReplaceInScripts,
	["/api/get-runtime-logs"] = LogHandlers.getRuntimeLogs,
	["/api/breakpoints"] = BreakpointHandlers.breakpoints,
	["/api/capture-script-profiler"] = ScriptProfilerHandlers.captureScriptProfiler,
	["/api/capture-micro-profiler"] = MicroProfilerHandlers.captureMicroProfiler,
	["/api/micro-profiler-read"] = MicroProfilerHandlers.readTransfer,
	["/api/micro-profiler-release"] = MicroProfilerHandlers.releaseTransfer,
	["/api/generate-model"] = GenerateModelHandlers.generateModel,
	["/api/export-rbxm"] = SerializationHandlers.exportRbxm,
	["/api/import-rbxm"] = SerializationHandlers.importRbxm,
	["/api/get-memory-breakdown"] = MemoryHandlers.getMemoryBreakdown,
	["/api/get-scene-analysis"] = SceneAnalysisHandlers.getSceneAnalysis,
	["/api/get-network-simulation-state"] = SimulationHandlers.getNetworkSimulationState,
	["/api/get-device-simulator-state"] = SimulationHandlers.getDeviceSimulatorState,
}
local pathGuard = PathGuard.createPathGuard(function(path)
	return Utils.resolveInstancePath(path).ambiguity
end)
local function processRequest(request, context)
	local endpoint = request.endpoint
	local data = (request.data or {})
	local handler = routeMap[endpoint]
	if handler then
		return pathGuard.run(endpoint, data, function()
			return UndoSteps.run(endpoint, data, function()
				return handler(data, context)
			end)
		end)
	else
		return {
			error = `Unknown endpoint: {endpoint}`,
		}
	end
end
local function getConnectionStatus()
	local conn = State.getActiveConnection()
	if not conn.isActive then
		return "disconnected"
	end
	if conn.consecutiveFailures >= conn.maxFailuresBeforeError then
		return "error"
	end
	if conn.lastHttpOk then
		return "connected"
	end
	return "connecting"
end
local function runSocketRequest(request, context)
	if request.peerId ~= PluginSession.peerId then
		return ClientBroker.dispatchClientRequest(request.peerId, request.target, request.endpoint, request.data, context)
	end
	local _condition = assignedRole
	if _condition == nil then
		_condition = PluginSession.getRole()
	end
	local localRole = _condition
	if request.target ~= localRole then
		return {
			error = `Transport peer is registered as {localRole}, not {request.target}.`,
		}
	end
	return processRequest({
		endpoint = request.endpoint,
		data = request.data,
	}, context)
end
local function dispatchSocketRequest(request, context)
	local started = os.clock()
	local ok, result = pcall(runSocketRequest, request, context)
	UI.addActivity(request.endpoint, if not ok then result elseif type(result) == "table" then result.error else nil, os.clock() - started)
	if not ok then
		error(result, 0)
	end
	return result
end
local function handleReady(response)
	local conn = State.getActiveConnection()
	if not conn.isActive then
		return nil
	end
	assignedRole = response.assignedRole
	lastReadyPlaceKey = PluginSession.getPlaceKey()
	ServerUrlSettings.rememberServerUrl(conn.serverUrl)
	UI.setServer(conn.serverUrl, PluginSession.peerId, response.transportToken)
	ClientBroker.refreshAllProxyRegistrations()
end
local function handleStatus(status)
	local conn = State.getActiveConnection()
	if not conn.isActive then
		return nil
	end
	conn.lastHttpOk = true
	conn.lastMcpOk = status.mcpConnected
	conn.consecutiveFailures = 0
	conn.currentRetryDelay = 0.5
	if status.mcpConnected then
		conn.mcpWaitStartTime = nil
	elseif conn.mcpWaitStartTime == nil then
		conn.mcpWaitStartTime = tick()
	end
	UI.updateUIState()
	UI.updateToolbarIcon()
end
local function handleHeartbeat(_timestamp)
	if not State.getActiveConnection().isActive then
		return nil
	end
	UI.updateUIState()
end
local function handleTransportUpdate(update)
	local conn = State.getActiveConnection()
	if not conn.isActive then
		return nil
	end
	State.applyTransportUpdate(update, tick())
	UI.updateUIState()
	UI.updateToolbarIcon()
end
local nameChangeConn
local placeIdChangeConn
local function ensureIdentityWatchers()
	if not nameChangeConn then
		local signalOk, signal = pcall(function()
			return game:GetPropertyChangedSignal("Name")
		end)
		if signalOk and signal then
			nameChangeConn = signal:Connect(function()
				return StudioWebSocket.refresh()
			end)
		end
	end
	if not placeIdChangeConn then
		local signalOk, signal = pcall(function()
			return game:GetPropertyChangedSignal("PlaceId")
		end)
		if signalOk and signal then
			placeIdChangeConn = signal:Connect(function()
				PluginSession.invalidatePlaceName()
				lastReadyPlaceKey = PluginSession.getPlaceKey()
				StudioWebSocket.refresh()
			end)
		end
	end
end
local function disconnectIdentityWatchers()
	if nameChangeConn then
		nameChangeConn:Disconnect()
		nameChangeConn = nil
	end
	if placeIdChangeConn then
		placeIdChangeConn:Disconnect()
		placeIdChangeConn = nil
	end
end
local deactivatePlugin
local function activatePlugin()
	local conn = State.getActiveConnection()
	if conn.isActive then
		return nil
	end
	local ui = UI.getElements()
	conn.isActive = true
	conn.consecutiveFailures = 0
	conn.currentRetryDelay = 0.5
	conn.lastHttpOk = false
	conn.lastMcpOk = false
	conn.mcpWaitStartTime = nil
	State.clearTransportDiagnostics()
	local normalizedUrl = ServerUrlSettings.normalizeServerUrl(ui.urlInput.Text)
	conn.serverUrl = if normalizedUrl ~= "" then normalizedUrl else conn.serverUrl
	if conn.serverUrl == "" then
		conn.serverUrl = ClientBroker.DEFAULT_MCP_URL
	end
	ui.urlInput.Text = conn.serverUrl
	local port = ServerUrlSettings.extractPort(conn.serverUrl)
	if port ~= nil then
		conn.port = port
	end
	ClientBroker.setServerUrl(conn.serverUrl)
	lastReadyPlaceKey = PluginSession.getPlaceKey()
	UI.updateUIState()
	StudioWebSocket.start({
		serverUrl = conn.serverUrl,
		dispatchRequest = dispatchSocketRequest,
		onStatus = handleStatus,
		onHeartbeat = handleHeartbeat,
		onReady = handleReady,
		onTransportUpdate = handleTransportUpdate,
	})
	if not conn.heartbeatConnection then
		local lastDiagnosticUpdate = tick()
		conn.heartbeatConnection = RunService.Heartbeat:Connect(function()
			if initialRole == "server" and not RunService:IsRunning() then
				ClientBroker.disconnectAllProxies()
				deactivatePlugin()
				return nil
			end
			local currentPlaceKey = PluginSession.getPlaceKey()
			if lastReadyPlaceKey ~= nil and currentPlaceKey ~= lastReadyPlaceKey then
				lastReadyPlaceKey = currentPlaceKey
				PluginSession.invalidatePlaceName()
				StudioWebSocket.refresh()
			end
			local now = tick()
			if conn.nextRetryAt ~= nil and now - lastDiagnosticUpdate >= 0.25 then
				lastDiagnosticUpdate = now
				UI.updateUIState()
			end
		end)
	end
	if initialRole == "edit" then
		task.spawn(cleanupEditBridgeArtifacts)
	end
	ensureIdentityWatchers()
end
function deactivatePlugin()
	local conn = State.getActiveConnection()
	if not conn.isActive then
		return nil
	end
	conn.isActive = false
	conn.lastHttpOk = false
	conn.lastMcpOk = false
	conn.mcpWaitStartTime = nil
	State.clearTransportDiagnostics()
	StudioWebSocket.stop()
	disconnectIdentityWatchers()
	if initialRole == "server" then
		ClientBroker.disconnectAllProxies()
	end
	if conn.heartbeatConnection then
		conn.heartbeatConnection:Disconnect()
		conn.heartbeatConnection = nil
	end
	lastReadyPlaceKey = nil
	assignedRole = nil
	conn.consecutiveFailures = 0
	conn.currentRetryDelay = 0.5
	UI.updateUIState()
end
local function deactivateAll()
	local conn = State.getActiveConnection()
	if conn.isActive then
		deactivatePlugin()
	end
end
return {
	getConnectionStatus = getConnectionStatus,
	activatePlugin = activatePlugin,
	deactivatePlugin = deactivatePlugin,
	deactivateAll = deactivateAll,
}
