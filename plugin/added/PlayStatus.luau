-- During a playtest the window shows the client's copy of the plugin. That copy has no connection of its own: Claude reaches
-- it through the playtest's server, so by itself it would always look disconnected. The server writes its state on the channel
-- that both share, and the client shows that.
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")
local PeerRole = require(script.Parent.PeerRole)

local CHANNEL = "__MCPClientBrokerHeartbeat" -- made by ClientBroker; games may rename it, but not this attribute
local CHANNEL_ATTRIBUTE, STATE = "__MCPChannel", "__FlexState"

local isClient = PeerRole.detect() == "client"
local shown = "connecting"

-- "offline", "connecting", "waiting" (for Claude) or "online".
local function stateOf(conn)
	return if not conn.isActive then "offline" elseif not conn.lastHttpOk then "connecting" elseif conn.lastMcpOk then "online" else "waiting"
end

local function channel()
	local named = ReplicatedStorage:FindFirstChild(CHANNEL)
	if named then
		return named
	end
	for _, child in ReplicatedStorage:GetChildren() do
		if child:GetAttribute(CHANNEL_ATTRIBUTE) == CHANNEL then
			return child
		end
	end
	return nil
end
local function waitForChannel()
	local found = channel()
	while not found and RunService:IsRunning() do
		task.wait(0.25)
		found = channel()
	end
	return found
end

-- On the playtest's server.
local function share(conn)
	task.spawn(function()
		local place = waitForChannel()
		while place and place.Parent and RunService:IsRunning() do
			place:SetAttribute(STATE, stateOf(conn)) -- the same value again is not sent
			task.wait(0.5)
		end
	end)
end

-- On a client. `changed` runs for each new state.
local function follow(changed)
	task.spawn(function()
		local place = waitForChannel()
		if not place then
			return
		end
		local function read()
			shown = place:GetAttribute(STATE) or "connecting"
			changed()
		end
		place:GetAttributeChangedSignal(STATE):Connect(read)
		read()
	end)
end

return {
	isClient = isClient,
	share = share,
	follow = follow,
	-- What the panel and the toolbar button show.
	current = function(conn)
		return if isClient then shown else stateOf(conn)
	end,
}
