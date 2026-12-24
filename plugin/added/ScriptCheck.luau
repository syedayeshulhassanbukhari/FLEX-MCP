-- Keeps every tool from saving a script that no longer compiles, and shows where the problem is.
-- Loaded before the original's handlers, because they keep their own reference to Utils.applyScriptSource.
local Utils = require(script.Parent.Utils)

local write = Utils.applyScriptSource
local previous = setmetatable({}, { __mode = "k" }) -- the text each script had before its last change

local function shown(line)
	line = string.gsub(line, "\r$", "")
	-- Never half a character: the reply could not be sent.
	return if #line > 160 then `{string.gsub(string.sub(line, 1, 160), "[\xC0-\xFF][\x80-\xBF]*$", "")}...` else line
end
local function excerpt(source, from, to, marked)
	local lines, out = string.split(source, "\n"), {}
	for number = math.max(from, 1), math.min(to, #lines) do
		table.insert(out, `{if number == marked then ">" else " "} {number} | {shown(lines[number])}`)
	end
	return table.concat(out, "\n")
end

local function compileError(source)
	local ran, chunk, problem = pcall(loadstring, source, "script")
	return if ran and not chunk then problem or "it does not compile" else nil
end
-- What the change would break. A script that was broken before may stay so.
local function problem(old, new)
	local found = old ~= new and compileError(new)
	if not found or compileError(old) then
		return nil
	end
	local line, text = string.match(found, "^.-:(%d+):%s*(.*)$")
	if not line then
		return `The change would break the script: {found}`
	end
	return `The change would break the script. Line {line}: {text}\n{excerpt(new, tonumber(line) - 2, tonumber(line) + 2, tonumber(line))}`
end

local function pairsOf(text)
	local counts = {}
	for at = 1, #text - 1 do
		local two = string.sub(text, at, at + 1)
		counts[two] = (counts[two] or 0) + 1
	end
	return counts
end
-- The place in the script that looks most like text that was not found, or "".
local function nearest(source, wanted)
	local wantedLines = string.split(wanted, "\n")
	local offset, first = 0, ""
	for index, line in wantedLines do
		first, offset = string.match(line, "^%s*(.-)%s*$"), index - 1
		if first ~= "" then
			break
		end
	end
	if #first < 4 then
		return ""
	end
	local wantedPairs, best, bestLine = pairsOf(first), 0.6, nil
	for number, line in string.split(source, "\n") do
		line = string.match(line, "^%s*(.-)%s*$")
		if line == first then
			bestLine = number
			break
		end
		if #line > #first * 2 or #line * 2 < #first then
			continue
		end
		local same = 0
		for two, count in pairsOf(line) do
			same += math.min(count, wantedPairs[two] or 0)
		end
		local score = 2 * same / (#line + #first - 2)
		if score > best then
			best, bestLine = score, number
		end
	end
	if not bestLine then
		return ""
	end
	local from = math.max(bestLine - offset, 1)
	return `\nThe closest text in the script:\n{excerpt(source, from, from + math.min(#wantedLines, 10) - 1)}`
end

function Utils.applyScriptSource(item, new, expected)
	local read, old = pcall(Utils.readScriptSource, item)
	-- Tools that take back their own change may do so, even to a text that was broken.
	local broken = read and new ~= previous[item] and problem(old, new)
	if broken then
		return { success = false, error = broken }
	end
	local result = write(item, new, expected)
	if read and result.success then
		previous[item] = old
	end
	return result
end

return { problem = problem, nearest = nearest, writeUnchecked = write }
