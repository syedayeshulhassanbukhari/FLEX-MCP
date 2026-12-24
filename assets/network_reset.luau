local HttpService = game:GetService("HttpService")
local ns = settings():GetService("NetworkSettings")
local operation = "reset"
local keys = HttpService:JSONDecode("[\"InboundNetworkMinDelayMs\",\"OutboundNetworkMinDelayMs\",\"InboundNetworkJitterMs\",\"OutboundNetworkJitterMs\",\"InboundNetworkLossPercent\",\"OutboundNetworkLossPercent\"]")
local resetValues = HttpService:JSONDecode("{\"InboundNetworkMinDelayMs\":0,\"OutboundNetworkMinDelayMs\":0,\"InboundNetworkJitterMs\":0,\"OutboundNetworkJitterMs\":0,\"InboundNetworkLossPercent\":0,\"OutboundNetworkLossPercent\":0}")

local function readState()
	local state = {}
	for _, key in ipairs(keys) do
		state[key] = ns[key]
	end
	return state
end

if operation == "get" then
	return HttpService:JSONEncode({
		success = true,
		state = readState(),
	})
end

if operation == "reset" then
	local before = readState()
	for key, value in pairs(resetValues) do
		ns[key] = value
	end
	return HttpService:JSONEncode({
		success = true,
		applied = resetValues,
		before = before,
		after = readState(),
	})
end

error("Unsupported network simulation operation: " .. tostring(operation), 0)