-- find_and_replace_in_scripts: the original takes back every script when one cannot be written. Here a script that would no
-- longer compile keeps its text and is marked, and the others are saved. With allOrNone, or if Studio refuses a write, none is.
-- Loaded before ScriptHandlers, which creates its replacer while it loads.
local ScriptBatch = require(script.Parent.ScriptBatch)
local ScriptCheck = require(script.Parent.ScriptCheck)
local ScriptReplace = require(script.Parent.ScriptReplace)

local create = ScriptReplace.createScriptReplace

-- Runs the original with a check in front of each write. A trial writes nothing.
local function attempt(corpus, data, trial)
	local saved, failed, count, takingBack = {}, {}, 0, false
	local checked = setmetatable({}, { __index = corpus })
	function checked:writeScript(item, new, old)
		if takingBack then
			return corpus:writeScript(item, new, old)
		end
		count += 1
		local problem = ScriptCheck.problem(old, new)
		if problem then
			table.insert(failed, { at = count, error = problem })
			return { success = true } -- so that the original goes on with the next one
		end
		if not trial then
			takingBack = true -- also if this write throws
			local written = corpus:writeScript(item, new, old)
			if not written.success then
				return written
			end
			takingBack = false
		end
		table.insert(saved, { at = count, script = item, after = new })
		return { success = true }
	end
	if trial then
		function checked:beginRecording() end
		function checked:finishRecording() end
	end
	return create(checked).run(data), saved, failed
end

function ScriptReplace.createScriptReplace(corpus)
	local function run(data)
		local result, saved, failed
		if data.dryRun == true or data.allOrNone then
			local real = table.clone(data)
			real.dryRun = false
			result, saved, failed = attempt(corpus, real, true)
			if data.dryRun then
				result = create(corpus).run(data)
			elseif result.success and #failed == 0 then
				result, saved, failed = attempt(corpus, data, false)
			end
		else
			result, saved, failed = attempt(corpus, data, false)
		end
		if not result.success or #failed == 0 then
			return result
		end

		for _, problem in failed do
			local change = result.changes[problem.at]
			change.status = "failed"
			problem.instancePath, problem.at = change.instancePath, nil
		end
		if data.allOrNone or #saved == 0 then
			return { error = ScriptBatch.nothingChanged(failed) }
		end
		for _, planned in saved do
			planned.path = result.changes[planned.at].instancePath
		end
		for key, value in ScriptBatch.partly(saved, failed, data.dryRun, "Change those with edit_script_lines") do
			result[key] = value
		end
		result.success = nil
		result.scriptsModified, result.scriptsFailed = #saved, #failed
		return result
	end
	return { run = run }
end

return {}
