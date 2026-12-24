local HttpService = game:GetService("HttpService")
local simulator = game:GetService("StudioDeviceSimulatorService")
local opts = HttpService:JSONDecode(__OPTIONS__)

local function plain(value)
	local valueType = typeof(value)
	if valueType == "Vector2" then
		return { x = value.X, y = value.Y, width = value.X, height = value.Y }
	end
	if valueType == "EnumItem" then
		return value.Name
	end
	if type(value) == "table" then
		local out = {}
		for k, v in pairs(value) do
			out[tostring(k)] = plain(v)
		end
		return out
	end
	return value
end

local function getDeviceInfo(deviceId)
	local ok, info = pcall(function()
		return simulator:GetDeviceInfoAsync(deviceId)
	end)
	if ok then
		return plain(info), nil
	end
	return nil, tostring(info)
end

local function normalizeDeviceList(rawList)
	local devices = {}
	local ids = {}
	for _, entry in ipairs(rawList) do
		local item
		local id
		if type(entry) == "table" then
			item = plain(entry)
			id = item.DeviceId or item.deviceId or item.Id or item.id or item[1]
		else
			id = tostring(entry)
			item = { DeviceId = id }
		end
		if id ~= nil then
			id = tostring(id)
			local info = getDeviceInfo(id)
			if type(info) == "table" then
				item = info
				if item.DeviceId == nil then item.DeviceId = id end
			end
			if item.IsCustom ~= true then
				ids[id] = true
				table.insert(devices, item)
			end
		end
	end
	return devices, ids
end

local function getDeviceList()
	local rawList = simulator:GetDeviceListAsync()
	return normalizeDeviceList(rawList)
end

local function assertBuiltInDeviceExists(deviceId)
	local _, ids = getDeviceList()
	if ids[deviceId] then return end
	local available = {}
	for id in pairs(ids) do table.insert(available, id) end
	table.sort(available)
	error('deviceId "' .. tostring(deviceId) .. '" is not an available built-in device. Use get_device_simulator_state to list supported device IDs. Available: ' .. table.concat(available, ", "), 0)
end

local function enumByName(enumType, raw, label)
	local name = tostring(raw)
	name = string.match(name, "([^%.]+)$") or name
	local available = {}
	for _, item in ipairs(enumType:GetEnumItems()) do
		table.insert(available, item.Name)
		if item.Name == name then
			return item, item.Name
		end
	end
	error(label .. ' "' .. tostring(raw) .. '" is not valid. Available: ' .. table.concat(available, ", "), 0)
end

local function tryActiveGetter(state, key, fn)
	local ok, value = pcall(fn)
	if ok then
		state[key] = plain(value)
	else
		state.unavailable = state.unavailable or {}
		state.unavailable[key] = tostring(value)
	end
end

local function readState(includeDeviceList, requestedDeviceId)
	local activeDeviceId = tostring(simulator:GetDeviceAsync())
	local state = {
		activeDeviceId = activeDeviceId,
		isSimulating = activeDeviceId ~= "default",
	}

	if includeDeviceList then
		local devices = getDeviceList()
		state.devices = devices
	end

	if requestedDeviceId ~= nil then
		assertBuiltInDeviceExists(requestedDeviceId)
		state.deviceInfo = plain(simulator:GetDeviceInfoAsync(requestedDeviceId))
	end

	if state.isSimulating then
		tryActiveGetter(state, "resolution", function() return simulator:GetResolutionAsync() end)
		tryActiveGetter(state, "pixelDensity", function() return simulator:GetPixelDensityAsync() end)
		tryActiveGetter(state, "orientation", function() return simulator:GetOrientationAsync() end)
		tryActiveGetter(state, "scalingMode", function() return simulator:GetScalingModeAsync() end)
	end

	return state
end

local function applySettings(settings)
	local applied = {}
	if settings.deviceId ~= nil then
		assertBuiltInDeviceExists(settings.deviceId)
		simulator:SetDeviceAsync(settings.deviceId)
		applied.deviceId = settings.deviceId
	end
	if settings.orientation ~= nil then
		local item, name = enumByName(Enum.ScreenOrientation, settings.orientation, "orientation")
		simulator:SetOrientationAsync(item)
		applied.orientation = name
	end
	if settings.resolution ~= nil then
		simulator:SetResolutionAsync(settings.resolution.width, settings.resolution.height)
		applied.resolution = { width = settings.resolution.width, height = settings.resolution.height }
	end
	if settings.pixelDensity ~= nil then
		simulator:SetPixelDensityAsync(settings.pixelDensity)
		applied.pixelDensity = settings.pixelDensity
	end
	if settings.scalingMode ~= nil then
		local item, name = enumByName(Enum.DeviceSimulatorScalingMode, settings.scalingMode, "scalingMode")
		simulator:SetScalingModeAsync(item)
		applied.scalingMode = name
	end
	return applied
end

if opts.operation == "get" then
	return readState(opts.includeDeviceList ~= false, opts.deviceId)
end

if opts.operation == "set" then
	local before = readState(false, nil)
	local applied
	if opts.stopSimulation == true then
		simulator:StopSimulationAsync()
		applied = { stopSimulation = true }
	else
		applied = applySettings(opts.settings or {})
	end
	return {
		success = true,
		applied = applied,
		before = before,
		after = readState(false, nil),
	}
end

error("Unsupported device simulator operation: " .. tostring(opts.operation), 0)