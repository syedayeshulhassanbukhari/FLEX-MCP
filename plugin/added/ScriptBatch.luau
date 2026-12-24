-- edit_script_lines: exact replacements in one script or, with `scripts`, in several. Every script is checked before the first
-- one changes. Those that pass are saved and the others are marked; with allOrNone one problem keeps all of them as they are.
local Utils = require(script.Parent.Utils)
local ScriptCheck = require(script.Parent.ScriptCheck)
local ScriptEdits = require(script.Parent.ScriptEdits)

-- The planned text, and what is wrong with it.
local function examine(source, given, dryRun)
	local edits = {}
	for index, edit in given do
		edits[index] = { oldString = edit.old_string, newString = edit.new_string, startLine = edit.startLine }
	end
	local planned = ScriptEdits.planScriptEdits(source, edits, dryRun)
	if planned.ok then
		return planned, ScriptCheck.problem(source, planned.newSource)
	end
	local message = planned.error
	if string.find(message, "old_string not found", 1, true) or string.find(message, "old_string does not match", 1, true) then
		local index = tonumber(string.match(message, "^edits%[(%d+)%]")) or 0
		message ..= ScriptCheck.nearest(source, edits[index + 1].oldString)
	end
	return planned, message
end

-- The plan for one script, or what is wrong with it.
local function plan(entry, dryRun, taken)
	local path = entry.instancePath
	local found = Utils.resolveInstancePath(path)
	if found.ambiguity then
		return nil, `{found.ambiguity.matchCount} objects have this path. Rename the duplicates first.`
	end
	local item = Utils.getInstanceByPath(path)
	if not item then
		return nil, "Instance not found"
	elseif not item:IsA("LuaSourceContainer") then
		return nil, `This is a {item.ClassName}, not a script.`
	elseif taken[item] then
		return nil, "This script is there twice. Put all its edits into one entry."
	end
	taken[item] = true
	local source = Utils.readScriptSource(item)
	local revision = ScriptEdits.sourceRevision(source)
	if entry.expectedRevision and entry.expectedRevision ~= revision then
		return nil, `Changed since expected_revision; it is now {revision}. Read it again.`
	end
	local planned, problem = examine(source, entry.edits, dryRun)
	if problem then
		return nil, problem
	end
	return { script = item, path = path, before = source, after = planned.newSource, edits = #entry.edits, revision = revision, diff = planned.diff }
end

-- Whether a script's text loads a module of this name. Names only, so the warning says "may".
local function loads(source, name)
	for argument in string.gmatch(source, "require%s*(%(?[^\n]*)") do
		local from = 1
		while true do
			local first, last = string.find(argument, name, from, true)
			if not first then
				break
			end
			if not string.find(string.sub(argument, first - 1, first - 1), "[%w_]") and not string.find(string.sub(argument, last + 1, last + 1), "[%w_]") then
				return true
			end
			from = last + 1
		end
	end
	return false
end
-- Scripts that changed and use one that did not, or the other way around.
local function linkWarnings(saved, failed, dryRun)
	local warnings, state = {}, if dryRun then "would be saved" else "was saved"
	for _, problem in failed do
		local other = Utils.getInstanceByPath(problem.instancePath)
		if not other or not other:IsA("LuaSourceContainer") then
			continue
		end
		local text = Utils.readScriptSource(other)
		for _, planned in saved do
			if planned.script == other then
				continue
			end
			if other:IsA("ModuleScript") and loads(planned.after, other.Name) then
				table.insert(warnings, `{planned.path} {state} and seems to require {problem.instancePath}, which still has its old text. It may not work until that is fixed.`)
			elseif planned.script:IsA("ModuleScript") and loads(text, planned.script.Name) then
				table.insert(warnings, `{planned.path} {state}, and {problem.instancePath} seems to require it but still has its old text. It may not work until that is fixed.`)
			end
		end
	end
	return warnings
end

local function listed(failed)
	local lines = {}
	for index, problem in failed do
		lines[index] = `{if problem.index then `scripts[{problem.index}] ` else ""}{problem.instancePath}: {problem.error}`
	end
	return table.concat(lines, "\n")
end
local function nothingChanged(failed)
	return `Nothing was changed.\n{listed(failed)}`
end
-- The reply when some were saved and others not. No `success` or `error`: Claude would take it for one or the other.
local function partly(saved, failed, dryRun, advice)
	local paths = {}
	for index, problem in failed do
		paths[index] = problem.instancePath
	end
	local names, total, warnings = table.concat(paths, ", "), #saved + #failed, linkWarnings(saved, failed, dryRun)
	return {
		partial = true,
		message = if dryRun
			then `Preview only, nothing was changed. {#saved} of {total} scripts would be saved. These would NOT: {names}.`
			else `{#saved} of {total} scripts saved, in one undo step. NOT saved, still with the old text: {names}. {advice}; the others are done.`,
		failed = failed,
		warnings = if #warnings > 0 then warnings else nil,
	}
end

local function editScripts(data)
	local plans, failed, taken = {}, {}, {}
	local function fail(index, path, problem)
		table.insert(failed, { index = index, instancePath = path, error = problem })
	end
	for index, entry in data.scripts do
		local worked, planned, problem = pcall(plan, entry, data.dryRun, taken)
		if worked and planned then
			planned.index = index - 1
			table.insert(plans, planned)
		else
			fail(index - 1, entry.instancePath, problem or planned)
		end
	end
	if #failed > 0 and (data.allOrNone or #plans == 0) then
		return { error = nothingChanged(failed) }
	end

	local saved, done = {}, {}
	for _, planned in plans do
		if data.dryRun then
			table.insert(saved, planned)
			table.insert(done, { instancePath = planned.path, editCount = planned.edits, revision = planned.revision, diff = planned.diff })
			continue
		end
		local written = Utils.applyScriptSource(planned.script, planned.after, planned.before)
		if written.success then
			table.insert(saved, planned)
			table.insert(done, { instancePath = planned.path, editCount = planned.edits, revision = ScriptEdits.sourceRevision(planned.after) })
			continue
		end
		fail(planned.index, planned.path, `It could not be written: {written.error}`)
		if data.allOrNone then
			local kept = {}
			for back = #saved, 1, -1 do
				local earlier = saved[back]
				if Utils.readScriptSource(earlier.script) ~= earlier.after or not Utils.applyScriptSource(earlier.script, earlier.before, earlier.after).success then
					table.insert(kept, earlier.path)
				end
			end
			return { error = `{if #kept == 0 then "Nothing was changed." else `These keep their edits, because they could not be put back: {table.concat(kept, ", ")}`}\n{listed(failed)}` }
		end
	end
	if #saved == 0 then
		return { error = nothingChanged(failed) }
	end

	if #failed == 0 then
		return { success = true, dryRun = data.dryRun, scripts = done, message = if data.dryRun then "Preview only, nothing was changed." else `{#done} {if #done == 1 then "script" else "scripts"} edited in one undo step.` }
	end
	local reply = partly(saved, failed, data.dryRun, "Fix and resend only what failed")
	reply.dryRun, reply.scripts = data.dryRun, done
	return reply
end

-- One script: the original does the work, after the checks above.
local function editScript(data, original)
	local item = data.instancePath and Utils.getInstanceByPath(data.instancePath)
	if item and item:IsA("LuaSourceContainer") then
		local read, source = pcall(Utils.readScriptSource, item)
		if read and (not data.expectedRevision or data.expectedRevision == ScriptEdits.sourceRevision(source)) then
			local worked, _, problem = pcall(examine, source, data.edits or { data }, false)
			if worked and problem then
				return { error = `Failed to edit script: {problem}` }
			end
		end
	end
	return original(data)
end

return { editScripts = editScripts, editScript = editScript, partly = partly, nothingChanged = nothingChanged }
