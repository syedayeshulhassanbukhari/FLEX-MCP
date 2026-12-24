local HttpService = game:GetService("HttpService")
local ns = settings():GetService("NetworkSettings")
local keys = HttpService:JSONDecode("[\"InboundNetworkMinDelayMs\",\"OutboundNetworkMinDelayMs\",\"InboundNetworkJitterMs\",\"OutboundNetworkJitterMs\",\"InboundNetworkLossPercent\",\"OutboundNetworkLossPercent\"]")
local desired = HttpService:JSONDecode(__VALUES__)
local before = {}
for _, key in ipairs(keys) do
	before[key] = ns[key]
end
for key, value in pairs(desired) do
	ns[key] = value
end
local after = {}
for _, key in ipairs(keys) do
	after[key] = ns[key]
end
return HttpService:JSONEncode({
	profile = __PROFILE__,
	applied = desired,
	before = before,
	after = after,
})