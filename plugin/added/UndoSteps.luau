-- Gives every change Claude makes a step of its own, so Ctrl+Z takes back exactly that change.
-- Studio does not undo the text of scripts by itself: the text from before is kept here and put back.
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local RunService = game:GetService("RunService")
local ScriptCheck = require(script.Parent.ScriptCheck)
local Utils = require(script.Parent.Utils)

local MAX_STEPS = 50 -- with script text; older ones no longer bring the text back
local SCRIPT_TOOLS = {
	["/api/set-script-source"] = true, ["/api/edit-script-lines"] = true, ["/api/edit-scripts"] = true,
	["/api/insert-script-lines"] = true, ["/api/delete-script-lines"] = true, ["/api/find-and-replace-in-scripts"] = true,
}
-- What code looks like that changes the place. A step after code that only reads would empty the user's redo list.
local CHANGES = {
	"[%]%)]%.[%a_][%w_]*%s*[%+%-%*/%%%^%.]*=[^=]", "Instance%.new", "Instance%.fromExisting", ":Clone%(", ":Destroy%(", ":ClearAllChildren%(", ":Set%u", ":AddTag%(", ":RemoveTag%(",
	":PivotTo%(", ":TranslateBy%(", ":ScaleTo%(", ":MoveTo%(", ":Fill%u", ":WriteVoxels", ":ApplyDescription", "UpdateSourceAsync", "require%(", "require%s",
}
local ASSIGNMENTS = { "([%a_][%w_]*)%.[%a_][%w_]*%s*[%+%-%*/%%%^%.]*=[^=]", "([%a_][%w_]*)%[[^#%]][^%]]*%]%s*[%+%-%*/%%%^%.]*=[^=]" }
local WRITES_SCRIPTS = { "UpdateSourceAsync", "%.Source%s*[%.]*=[^=]", "require%(", "require%s" }

local count, steps, order = 0, {}, {}

local function matches(code, patterns)
	for _, pattern in patterns do
		if string.find(code, pattern) then
			return true
		end
	end
	return false
end

local function changesPlace(code)
	for _, assignment in ASSIGNMENTS do
		for name in string.gmatch(code, assignment) do
			if name ~= "_G" and not string.find(code, `%f[%w_]{name}%s*=%s*\{`) then -- else a table, not the place
				return true
			end
		end
	end
	return matches(code, CHANGES)
end

local function readAll(scripts)
	local sources = {}
	for _, item in scripts do
		local read, source = pcall(Utils.readScriptSource, item)
		if read then
			sources[item] = source
		end
	end
	return sources
end
-- The scripts a call can change: those it names, or else all of them.
local function scriptsIn(data)
	local named = {}
	for _, entry in data.scripts or { data } do
		local item = entry.instancePath and Utils.getInstanceByPath(entry.instancePath)
		if item and item:IsA("LuaSourceContainer") then
			table.insert(named, item)
		end
	end
	return if #named > 0 then named else game:QueryDescendants("LuaSourceContainer")
end

local function swap(name, from, to)
	for _, change in steps[name] or {} do
		local now = Utils.readScriptSource(change.script)
		if now == change[from] then
			ScriptCheck.writeUnchecked(change.script, change[to], now)
		elseif now ~= change[to] then
			warn(`[FLEX MCP] {change.script:GetFullName()} was changed since then, so its text stays as it is.`)
		end
	end
end
ChangeHistoryService.OnUndo:Connect(function(name)
	swap(name, "after", "before")
end)
ChangeHistoryService.OnRedo:Connect(function(name)
	swap(name, "before", "after")
end)

local function run(endpoint, data, work)
	local code = if endpoint == "/api/execute-luau" then data.code else nil
	local changes = code and changesPlace(code)
	if RunService:IsRunning() or not (changes or SCRIPT_TOOLS[endpoint]) then
		return work()
	end
	local before = if not code or matches(code, WRITES_SCRIPTS) then readAll(scriptsIn(data)) else {}
	local result = work()
	local changed = {}
	for item, source in before do
		local read, now = pcall(Utils.readScriptSource, item)
		if read and now ~= source and item:IsDescendantOf(game) then
			table.insert(changed, { script = item, before = source, after = now })
		end
	end
	if not changes and #changed == 0 then
		return result
	end
	count += 1
	local title = code and string.match(code, "^%s*%-%-%s*([^%s%[][^\r\n]*)") or string.gsub(string.gsub(endpoint, "^/api/", ""), "-", " ")
	local name = `Claude {count}: {string.sub(title, 1, 60)}`
	if #changed > 0 then
		-- Studio makes no step for text alone. An attribute that comes and goes makes one and leaves nothing behind.
		changed[1].script:SetAttribute("StudioFlexStep", true)
		changed[1].script:SetAttribute("StudioFlexStep", nil)
		steps[name] = changed
		table.insert(order, name)
		if #order > MAX_STEPS then
			steps[table.remove(order, 1)] = nil
		end
	end
	pcall(ChangeHistoryService.SetWaypoint, ChangeHistoryService, name)
	return result
end

return { run = run }
