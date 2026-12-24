-- The "FLEX MCP" panel. Replaces the panel of the original plugin and keeps the functions its other scripts call.
local HttpService = game:GetService("HttpService")
local TweenService = game:GetService("TweenService")
local State = require(script.Parent.State)
local ServerUrlSettings = require(script.Parent.ServerUrlSettings)
local PlayStatus = require(script.Parent.PlayStatus)

-- Blue: on, done, go. Red: off, failed, remove. Amber: waiting. Everything else stays grey.
local C = {
	bg = Color3.fromRGB(11, 14, 21),
	card = Color3.fromRGB(19, 24, 35),
	raised = Color3.fromRGB(33, 40, 56),
	field = Color3.fromRGB(13, 17, 26),
	border = Color3.fromRGB(44, 53, 74),
	text = Color3.fromRGB(242, 245, 252),
	dim = Color3.fromRGB(154, 166, 191),
	blue = Color3.fromRGB(32, 94, 245),
	red = Color3.fromRGB(210, 34, 60),
}
-- Colours of a state: the text, and the dark tint behind it.
local TONES = {
	blue = { text = Color3.fromRGB(132, 176, 255), back = Color3.fromRGB(20, 38, 80) },
	red = { text = Color3.fromRGB(255, 138, 152), back = Color3.fromRGB(62, 21, 33) },
	amber = { text = Color3.fromRGB(255, 200, 97), back = Color3.fromRGB(58, 42, 16) },
	grey = { text = C.dim, back = C.raised },
}
-- Blue and red side by side; a smooth change between them would turn purple.
local SPLIT = ColorSequence.new({ ColorSequenceKeypoint.new(0, C.blue), ColorSequenceKeypoint.new(0.499, C.blue), ColorSequenceKeypoint.new(0.501, C.red), ColorSequenceKeypoint.new(1, C.red) })
local REGULAR, MEDIUM, BOLD = Enum.Font.BuilderSans, Enum.Font.BuilderSansMedium, Enum.Font.BuilderSansBold
local LEFT, RIGHT = Enum.TextXAlignment.Left, Enum.TextXAlignment.Right
local CUT = Enum.TextTruncate.AtEnd
local MAX_ACTIONS = 50
local KEY = "ROBLOX_OPEN_CLOUD_API_KEY"

local elements
local server -- { url, peerId, token } while this Studio is connected
local toolbarButton, toolbarIcons, lastToolbarIcon

-- Children are the numbered entries of props.
local function make(class, props)
	local object = Instance.new(class)
	if object:IsA("GuiObject") then
		object.BorderSizePixel = 0
	end
	if object:IsA("TextLabel") or object:IsA("TextButton") or object:IsA("TextBox") then
		object.Font, object.TextSize, object.TextColor3, object.TextXAlignment = REGULAR, 15, C.text, if class == "TextButton" then Enum.TextXAlignment.Center else LEFT
	end
	for name, value in props do
		if type(name) == "string" then
			object[name] = value
		end
	end
	for _, child in ipairs(props) do
		child.Parent = object
	end
	return object
end
local function corner(radius)
	return make("UICorner", { CornerRadius = UDim.new(0, radius) })
end
local function border(color)
	return make("UIStroke", { Color = color or C.border, ApplyStrokeMode = Enum.ApplyStrokeMode.Border })
end
local function padding(x, y)
	return make("UIPadding", { PaddingLeft = UDim.new(0, x), PaddingRight = UDim.new(0, x), PaddingTop = UDim.new(0, y), PaddingBottom = UDim.new(0, y) })
end
local function list(gap)
	return make("UIListLayout", { Padding = UDim.new(0, gap), SortOrder = Enum.SortOrder.LayoutOrder })
end
-- A line of text as wide as its parent and as high as it needs.
local function label(order, text, props)
	local object = make("TextLabel", {
		Text = text, LayoutOrder = order, Size = UDim2.fromScale(1, 0), AutomaticSize = Enum.AutomaticSize.Y,
		BackgroundTransparency = 1, TextWrapped = true,
	})
	for name, value in props or {} do
		object[name] = value
	end
	return object
end
local function row(order, height, children)
	children.LayoutOrder, children.Size, children.BackgroundTransparency = order, UDim2.new(1, 0, 0, height), 1
	return make("Frame", children)
end
local function hint(order, text)
	return label(order, text, { TextSize = 14, TextColor3 = C.dim })
end
-- Holds its children below each other and is as high as they need.
local function stack(order, gap, children)
	table.insert(children, list(gap))
	children.LayoutOrder, children.Size, children.AutomaticSize = order, UDim2.fromScale(1, 0), Enum.AutomaticSize.Y
	children.BackgroundTransparency = if children.BackgroundColor3 then 0 else 1
	return make("Frame", children)
end
local function card(order, title, children)
	for _, child in { corner(10), border(), padding(14, 14), if title then label(0, title, { Font = BOLD, TextSize = 16 }) else nil } do
		table.insert(children, child)
	end
	children.BackgroundColor3 = C.card
	return stack(order, 10, children)
end
local function line(order)
	return make("Frame", { LayoutOrder = order, Size = UDim2.new(1, 0, 0, 1), BackgroundColor3 = C.border, BackgroundTransparency = 0.4 })
end
local function button(text, color, props)
	local object = make("TextButton", { Text = text, Font = BOLD, BackgroundColor3 = color, corner(6) })
	for name, value in props do
		object[name] = value
	end
	return object
end
-- Blue once there is something to save, grey before.
local function setReady(object, ready)
	object.BackgroundColor3, object.TextColor3 = if ready then C.blue else C.raised, if ready then C.text else C.dim
end
local function chip(props)
	local object = make("TextLabel", { Text = "", Font = MEDIUM, TextSize = 13, Size = UDim2.fromOffset(0, 22), AutomaticSize = Enum.AutomaticSize.X, corner(11), padding(9, 0) })
	for name, value in props or {} do
		object[name] = value
	end
	return object
end
local function setTone(object, text, tone)
	object.Text, object.TextColor3, object.BackgroundColor3 = text, tone.text, tone.back
end
-- Returns the frame and the text box in it. A button inside gets its place on the right.
local function field(order, placeholder, inside)
	local edge = border()
	local box = make("TextBox", {
		Size = UDim2.new(1, if inside then -78 else -20, 1, 0), Position = UDim2.fromOffset(10, 0), BackgroundTransparency = 1, ClearTextOnFocus = false, ClipsDescendants = true,
		Text = "", PlaceholderText = placeholder, PlaceholderColor3 = C.dim,
	})
	if inside then
		inside.Size, inside.Position = UDim2.new(0, 60, 1, -8), UDim2.new(1, -64, 0, 4)
	end
	box.Focused:Connect(function()
		edge.Color = C.blue
	end)
	box.FocusLost:Connect(function()
		edge.Color = C.border
	end)
	return make("Frame", { LayoutOrder = order, Size = UDim2.new(1, 0, 0, 36), BackgroundColor3 = C.field, corner(8), edge, box, inside }), box
end
local function titled(order, title, content)
	content.LayoutOrder = 2
	return stack(order, 4, { label(1, title, { Font = MEDIUM, TextSize = 14, TextColor3 = C.dim }), content })
end
-- Studio has no password boxes: the key is taken out of the box as soon as the box is left. Returns a function that gives the key, or sets it.
local function secret(box)
	local key = ""
	local function hold(value)
		key = string.gsub(value, "%s", "")
		box.Text = string.rep("•", math.min(#key, 24))
	end
	box.Focused:Connect(function()
		hold("")
	end)
	box.FocusLost:Connect(function()
		hold(box.Text)
	end)
	return function(value)
		if value then
			hold(value)
		end
		return key
	end
end
-- Acts on the second click: a removed key cannot be brought back.
local function removeButton(props, action)
	local object = button("Remove", TONES.red.back, props)
	object.TextColor3, object.Font, object.TextSize = TONES.red.text, MEDIUM, 13
	object.Activated:Connect(function()
		if object.Text == "Remove" then
			object.Text, object.TextColor3, object.BackgroundColor3 = "Sure?", C.text, C.red
			task.delay(3, function()
				setTone(object, "Remove", TONES.red)
			end)
		else
			action()
		end
	end)
	return object
end

local function updateToolbarIcon()
	if not toolbarButton then
		return
	end
	local state = PlayStatus.current(State.getActiveConnection())
	local icon = if state == "offline" then toolbarIcons.disconnected elseif state == "online" then toolbarIcons.connected else toolbarIcons.connecting
	if icon ~= lastToolbarIcon then
		toolbarButton.Icon, lastToolbarIcon = icon, icon
	end
end
local function setToolbarButton(newButton, icons)
	toolbarButton, toolbarIcons, lastToolbarIcon = newButton, icons, nil
	updateToolbarIcon()
end

-- Keys ---------------------------------------------------------------------------------------------

local function showSettings(data)
	for _, setting in data.settings do
		local shown = elements.settings[setting.name]
		if shown then
			setTone(shown.badge, if setting.fixed then "Set in Claude's settings" elseif setting.set then "Saved" else "Not set", if setting.set then TONES.blue else TONES.grey)
			shown.remove.Visible = setting.set and not setting.fixed
			shown.saved = setting.value or ""
			if shown.key then
				shown.box.PlaceholderText = if setting.set then "Paste a new key to replace it" else "Paste the key"
			end
			if not shown.key and not shown.box:IsFocused() then
				shown.box.Text = shown.saved
				setReady(shown.save, false)
			end
		end
	end
	for _, child in elements.savedKeys:GetChildren() do
		if child:IsA("Frame") then
			child:Destroy()
		end
	end
	elements.addresses = {}
	for index, saved in data.keys do
		elements.addresses[saved.name] = saved.url
		row(index, 40, {
			make("TextLabel", { Text = string.sub(saved.name, 1, 1), Font = BOLD, TextSize = 17, TextXAlignment = Enum.TextXAlignment.Center, TextColor3 = TONES.blue.text, Size = UDim2.fromOffset(36, 36), Position = UDim2.fromOffset(0, 2), BackgroundColor3 = TONES.blue.back, corner(8) }),
			make("TextLabel", { Text = saved.name, Font = BOLD, Position = UDim2.fromOffset(46, 1), Size = UDim2.new(1, -118, 0, 20), BackgroundTransparency = 1, TextTruncate = CUT }),
			make("TextLabel", { Text = saved.url or "No web address", TextSize = 14, TextColor3 = C.dim, Position = UDim2.fromOffset(46, 20), Size = UDim2.new(1, -118, 0, 18), BackgroundTransparency = 1, TextTruncate = CUT }),
			removeButton({ Size = UDim2.fromOffset(62, 24), Position = UDim2.new(1, -62, 0, 8) }, function()
				elements.send({ remove = saved.name }, `{saved.name} removed.`)
			end),
		}).Parent = elements.savedKeys
	end
	elements.noKeys.Visible, elements.savedKeys.Visible = #data.keys == 0, #data.keys > 0
	elements.savedIn.Text = `Keys are saved only on this PC, in {data.file}. They are never shown again.`
end
-- The message at the bottom edge, so it is seen wherever the page is scrolled to. A click closes it; good news leaves by itself.
local notices = 0
local function notice(text, tone)
	notices += 1
	local mine = notices
	setTone(elements.notice, text, tone or TONES.blue)
	elements.notice.Visible = text ~= ""
	if tone == TONES.blue then
		task.delay(4, function()
			if mine == notices then
				elements.notice.Visible = false
			end
		end)
	end
end
-- Asks our server, and returns its answer when it has the field `wanted`. Otherwise it tells the user why not.
local function request(path, body, wanted)
	if not server then
		notice(if PlayStatus.isClient then "This works again when the playtest has stopped." else "Press Connect on the Home page first.", TONES.amber)
		return nil
	end
	body.peerId = server.peerId
	local sent, response = pcall(HttpService.RequestAsync, HttpService, {
		Url = server.url .. path,
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json", ["X-Studio-Token"] = server.token },
		Body = HttpService:JSONEncode(body),
	})
	local read, data = pcall(function()
		return HttpService:JSONDecode(response.Body)
	end)
	if sent and (response.StatusCode == 404 or response.Success and read and not data[wanted]) then
		notice("Restart Claude first. The running server is older than this panel.", TONES.amber)
	elseif not sent or not read then
		notice("The server did not answer. Check the Home page and try again.", TONES.red)
	elseif not response.Success then
		notice(data.message or "The server refused this.", TONES.red)
	else
		return data
	end
	return nil
end
-- Sends a change, or nothing to only read what is saved. True when it worked.
local function send(change, success)
	local data = request("/settings", change, "keys")
	if data then
		notice(success or "", TONES.blue)
		showSettings(data)
	end
	return data ~= nil
end

-- Check my setup: what the server found, with the problems first.
local FOUND = { bad = { "Fix this", TONES.red }, warn = { "Look at this", TONES.amber }, ok = { "OK", TONES.blue }, info = { "Optional", TONES.grey } }
local function showChecks(checks, results)
	for _, child in results:GetChildren() do
		if child:IsA("Frame") then
			child:Destroy()
		end
	end
	for index, found in checks do
		local state = FOUND[found.state] or FOUND.info
		local badge = chip({ AnchorPoint = Vector2.new(1, 0), Position = UDim2.fromScale(1, 0), Size = UDim2.fromOffset(0, 20), TextSize = 12 })
		setTone(badge, state[1], state[2])
		local item = stack(index, 4, {
			Parent = results,
			row(1, 20, { make("TextLabel", { Text = found.title, Font = BOLD, Size = UDim2.new(1, -100, 1, 0), BackgroundTransparency = 1, TextTruncate = CUT }), badge }),
			label(2, found.text, { TextSize = 14 }),
			-- A text box, so that a path or a name can be copied.
			if found.fix ~= "" then make("TextBox", {
				Text = found.fix, LayoutOrder = 3, TextSize = 14, TextColor3 = state[2].text, TextEditable = false, ClearTextOnFocus = false, TextWrapped = true,
				Size = UDim2.fromScale(1, 0), AutomaticSize = Enum.AutomaticSize.Y, BackgroundTransparency = 1,
			}) else nil,
		})
		if index > 1 then
			line(0).Parent = item
		end
	end
end
local function checkCard(order)
	local start = button("Check my setup", C.blue, { LayoutOrder = 2, Size = UDim2.new(1, 0, 0, 38), TextSize = 16 })
	local summary = label(3, "", { Font = BOLD, Visible = false })
	local results = stack(4, 10, { Visible = false })
	local busy = false
	start.Activated:Connect(function()
		if busy then
			return
		end
		busy = true
		start.Text, start.BackgroundColor3 = "Checking...", C.raised
		local data = request("/check", { panel = "FLEX_VERSION" }, "checks")
		if data then
			local open = 0
			for _, found in data.checks do
				open += if found.state == "bad" or found.state == "warn" then 1 else 0
			end
			summary.Text = if open == 0 then "Everything is fine." elseif open == 1 then "1 thing needs attention." else `{open} things need attention.`
			summary.TextColor3 = if open == 0 then TONES.blue.text else TONES.amber.text
			summary.Visible, results.Visible = true, true
			showChecks(data.checks, results)
			notice("")
		end
		start.Text, start.BackgroundColor3, busy = if data then "Check again" else "Check my setup", C.blue, false
	end)
	return card(order, "Setup", { hint(1, "Looks at your settings file, keys, Studio plugin and AI apps, and says how to fix what is wrong. Keys are never shown."), start, summary, results })
end

local function settingRow(order, name, title, placeholder)
	local save = button("Save", C.raised, { TextSize = 14, TextColor3 = C.dim })
	local frame, box = field(2, placeholder, save)
	local key = if name == KEY then secret(box) else nil
	local badge = chip({ LayoutOrder = 1 })
	setTone(badge, "Not set", TONES.grey)
	local remove = removeButton({ LayoutOrder = 2, Size = UDim2.fromOffset(62, 22), Visible = false }, function()
		send({ settings = { [name] = "" } }, `{title} removed.`)
	end)
	local shown = { box = box, badge = badge, remove = remove, save = save, key = key ~= nil, saved = "" }
	elements.settings[name] = shown
	box:GetPropertyChangedSignal("Text"):Connect(function()
		setReady(save, box.Text ~= "" and box.Text ~= shown.saved)
	end)
	save.Activated:Connect(function()
		local value = if key then key() else box.Text
		if value == "" then
			notice(`Paste the {title} first.`, TONES.amber)
		elseif send({ settings = { [name] = value } }, `{title} saved.`) and key then
			key("")
		end
	end)
	return stack(order, 6, {
		row(1, 22, {
			make("TextLabel", { Text = title, Font = MEDIUM, Size = UDim2.fromScale(1, 1), BackgroundTransparency = 1 }),
			make("Frame", { Size = UDim2.fromScale(1, 1), BackgroundTransparency = 1, badge, remove, make("UIListLayout", { Padding = UDim.new(0, 6), FillDirection = Enum.FillDirection.Horizontal, HorizontalAlignment = Enum.HorizontalAlignment.Right, SortOrder = Enum.SortOrder.LayoutOrder }) }),
		}),
		frame,
	})
end

-- Reads lines like NAME=key, as in an .env file or a terminal. NAME_URL is the web address of NAME's key.
local function readKeys(text)
	local keys, addresses = {}, {}
	for line in string.gmatch(text, "[^\r\n]+") do
		for _, prefix in { "^%s*export%s+", "^%s*set%s+", "^%s*%$env:" } do
			line = string.gsub(line, prefix, "")
		end
		local name, value = string.match(line, "^%s*([%a_][%w_ .-]-)%s*=%s*(.-)%s*$")
		if name then
			value = string.match(value, '^"(.-)"') or string.match(value, "^'(.-)'") or string.gsub(value, "%s+#.*$", "")
			local owner = string.match(string.upper(name), "^(.+)_URL$")
			if owner then
				addresses[owner] = value
			else
				table.insert(keys, { name = name, key = value })
			end
		end
	end
	for owner, url in addresses do
		local found
		for _, entry in keys do
			if string.sub(string.upper(entry.name) .. "_", 1, #owner + 1) == owner .. "_" then
				found = entry
				break
			end
		end
		if found then
			found.url = url
		else
			table.insert(keys, { name = owner, key = "", url = url })
		end
	end
	return keys
end
local function trimmed(box)
	return string.match(box.Text, "^%s*(.-)%s*$")
end
local function countKeyRows()
	local filled = 0
	for _, entry in elements.keyRows do
		filled += if entry.name.Text .. entry.box.Text .. entry.url.Text ~= "" then 1 else 0
	end
	elements.saveKeys.Text = if filled > 1 then `Save {filled} keys` else "Save key"
	setReady(elements.saveKeys, filled > 0)
end
-- A key to add: its name, the key itself and, if Claude should call that service, its web address.
local function addKeyRow(given)
	local nameFrame, name = field(1, "taskBoard")
	local keyFrame, box = field(2, "Paste the key")
	local urlFrame, url = field(2, "https://board.example.com")
	local remove = button("×", C.card, { Size = UDim2.new(0, 24, 1, 0), Position = UDim2.new(1, -24, 0, 0), TextColor3 = C.dim, TextSize = 20 })
	local more = button("+ Web address", C.card, { LayoutOrder = 3, Size = UDim2.fromOffset(96, 18), TextColor3 = TONES.blue.text, Font = MEDIUM, TextSize = 13, TextXAlignment = LEFT })
	nameFrame.Size, keyFrame.Size, keyFrame.Position = UDim2.new(0.45, -18, 1, 0), UDim2.new(0.55, -18, 1, 0), UDim2.new(0.45, -10, 0, 0)
	name.MultiLine = true -- else the line breaks of a pasted list are lost
	urlFrame.Visible = false
	local key = secret(box)
	elements.rowsMade += 1
	local entry = { name = name, box = box, key = key, url = url, urlFrame = urlFrame, more = more, remove = remove }
	entry.frame = stack(elements.rowsMade, 4, { row(1, 36, { nameFrame, keyFrame, remove }), urlFrame, more })
	local function showAddress(address)
		url.Text = address
		urlFrame.Visible, more.Visible = true, false
	end
	-- A key that is replaced keeps its address, in sight. The server saves "taskBoard" as TASKBOARD_TOKEN.
	local function findAddress()
		local saved = string.upper((string.gsub(trimmed(name), "[^%w]", "_")))
		local address = elements.addresses[saved] or elements.addresses[saved .. "_TOKEN"]
		if address and url.Text == "" then
			showAddress(address)
		end
	end
	local function fill(with)
		name.Text = with.name
		key(with.key)
		if with.url then
			showAddress(with.url)
		end
		findAddress()
	end
	local before = ""
	name:GetPropertyChangedSignal("Text"):Connect(function()
		local text = name.Text
		local pasted = #text > #before + 1 and string.find(text, "=") and readKeys(text) or {}
		before = text
		if #pasted > 0 then
			fill(pasted[1])
			for index = 2, #pasted do
				addKeyRow(pasted[index])
			end
		elseif string.find(text, "[\r\n]") then
			name.Text = string.gsub(text, "[\r\n]+", "")
		end
		countKeyRows()
	end)
	name.FocusLost:Connect(findAddress)
	for _, other in { box, url } do
		other:GetPropertyChangedSignal("Text"):Connect(countKeyRows)
	end
	more.Activated:Connect(function()
		showAddress("")
		url:CaptureFocus()
	end)
	remove.Activated:Connect(function()
		table.remove(elements.keyRows, table.find(elements.keyRows, entry))
		entry.frame:Destroy()
		if #elements.keyRows == 0 then
			addKeyRow()
		end
		countKeyRows()
	end)
	table.insert(elements.keyRows, entry)
	entry.frame.Parent = elements.keyList
	if given then
		fill(given)
	end
end
local function saveKeys()
	local keys = {}
	for _, entry in elements.keyRows do
		local name, key, url = trimmed(entry.name), entry.key(), trimmed(entry.url)
		if name == "" and (key ~= "" or url ~= "") then
			return notice("Give every key a name first.", TONES.amber)
		elseif name ~= "" and key == "" then
			return notice(`Paste the key of {name} first.`, TONES.amber)
		elseif name ~= "" then
			table.insert(keys, { name = name, key = key, url = url })
		end
	end
	if #keys == 0 then
		return notice("Type a name and paste its key first.", TONES.amber)
	end
	if send({ keys = keys }, if #keys > 1 then `{#keys} keys saved. Claude can use them now.` else "Key saved. Claude can use it now.") then
		for _, entry in elements.keyRows do
			entry.frame:Destroy()
		end
		elements.keyRows = {}
		addKeyRow()
		countKeyRows()
	end
end

local function keysPage()
	elements.keyRows, elements.rowsMade, elements.addresses = {}, 0, {}
	elements.keyList = stack(3, 10, {})
	elements.addKey = button("+ Add another key", C.raised, { LayoutOrder = 4, Size = UDim2.new(1, 0, 0, 32), Font = MEDIUM, TextSize = 14 })
	elements.saveKeys = button("Save key", C.raised, { LayoutOrder = 5, Size = UDim2.new(1, 0, 0, 38), TextColor3 = C.dim, TextSize = 16 })
	elements.addKey.Activated:Connect(function()
		addKeyRow()
	end)
	elements.saveKeys.Activated:Connect(saveKeys)
	addKeyRow()
	elements.noKeys = hint(1, "None yet.")
	elements.savedKeys = stack(2, 8, { Visible = false })
	elements.savedIn = hint(6, "")
	return {
		checkCard(4),
		card(1, "Add keys", {
			hint(1, "Several at once: paste lines like NAME=key into a name box. The web address is only for services that Claude should call."),
			row(2, 18, {
				label(1, "Name", { Font = MEDIUM, TextSize = 14, TextColor3 = C.dim }),
				label(2, "Key", { Font = MEDIUM, TextSize = 14, TextColor3 = C.dim, Position = UDim2.new(0.45, -10, 0, 0) }),
			}),
			elements.keyList, elements.addKey, elements.saveKeys,
		}),
		card(2, "Saved keys", { elements.noKeys, elements.savedKeys }),
		card(3, "Roblox Open Cloud", {
			hint(1, "For uploads, game passes and places. Create the key at create.roblox.com/dashboard/credentials"),
			settingRow(2, KEY, "API key", "Paste the key"),
			line(3),
			settingRow(4, "ROBLOX_CREATOR_GROUP_ID", "Group ID", "Group that owns uploads"),
			line(5),
			settingRow(6, "ROBLOX_CREATOR_USER_ID", "User ID", "Or the user that owns them"),
		}),
		card(5, "Blender", { settingRow(1, "BLENDER_PORT", "Port", "9876") }),
		elements.savedIn,
	}
end

-- Activity -----------------------------------------------------------------------------------------

local function showCounts()
	local total, failed = elements.total, elements.failed
	elements.totalText.Text, elements.failedText.Text = tostring(total), tostring(failed)
	elements.failedText.TextColor3 = if failed > 0 then TONES.red.text else C.dim
	elements.summary.Text = if total == 0 then "No actions yet" else `{total} {if total == 1 then "action" else "actions"}, {failed} failed`
	elements.noActions.Visible = total == 0
end
-- What Claude did in this Studio, newest first.
local function addActivity(endpoint, failure, seconds)
	if not elements then
		return
	end
	elements.actionCount += 1
	elements.total += 1
	elements.failed += if failure then 1 else 0
	showCounts()
	local name = string.gsub(string.gsub(endpoint, "^/api/", ""), "-", " ")
	local tone = if failure then TONES.red else TONES.blue
	stack(-elements.actionCount, 3, {
		Name = "Action", BackgroundColor3 = if failure then tone.back else C.card, Parent = elements.actions, corner(8), padding(12, 8),
		row(1, 20, {
			make("Frame", { Size = UDim2.fromOffset(8, 8), Position = UDim2.fromOffset(0, 6), BackgroundColor3 = tone.text, corner(4) }),
			make("TextLabel", { Text = string.upper(string.sub(name, 1, 1)) .. string.sub(name, 2), Font = MEDIUM, Position = UDim2.fromOffset(18, 0), Size = UDim2.new(1, -128, 1, 0), BackgroundTransparency = 1, TextTruncate = CUT }),
			make("TextLabel", {
				Text = `{if failure then "Failed" else string.format("%.1f s", seconds)}  ·  {os.date("%H:%M:%S")}`, TextSize = 14, TextColor3 = if failure then tone.text else C.dim,
				Size = UDim2.new(0, 104, 1, 0), Position = UDim2.new(1, -104, 0, 0), BackgroundTransparency = 1, TextXAlignment = RIGHT,
			}),
		}),
		if failure then label(2, string.sub(tostring(failure), 1, 200), { TextSize = 14 }) else nil,
	})
	local oldest = -elements.actionCount + MAX_ACTIONS
	for _, action in elements.actions:GetChildren() do
		if action.Name == "Action" and action.LayoutOrder >= oldest then
			action:Destroy()
		end
	end
end
local function activityPage()
	local clear = button("Clear", TONES.red.back, { Size = UDim2.new(0, 62, 1, 0), Position = UDim2.new(1, -62, 0, 0), TextColor3 = TONES.red.text, Font = MEDIUM, TextSize = 14 })
	elements.summary = make("TextLabel", { Font = BOLD, TextSize = 16, Size = UDim2.new(1, -72, 1, 0), BackgroundTransparency = 1, TextTruncate = CUT })
	elements.noActions = hint(2, "Everything Claude does in this Studio appears here.")
	elements.actions = stack(3, 6, {})
	clear.Activated:Connect(function()
		for _, action in elements.actions:GetChildren() do
			if action.Name == "Action" then
				action:Destroy()
			end
		end
		elements.total, elements.failed = 0, 0
		showCounts()
	end)
	return { row(1, 28, { elements.summary, clear }), elements.noActions, elements.actions }
end

-- Home ---------------------------------------------------------------------------------------------

-- One stop of the way from Studio to Claude, with the line that leads to it.
local function stop(index, text)
	local x = (index * 2 - 1) / 6
	local circle = make("TextLabel", { Font = BOLD, TextSize = 16, TextXAlignment = Enum.TextXAlignment.Center, AnchorPoint = Vector2.new(0.5, 0), Position = UDim2.fromScale(x, 0), Size = UDim2.fromOffset(32, 32), corner(16) })
	local name = make("TextLabel", { Text = text, Font = MEDIUM, TextSize = 14, TextXAlignment = Enum.TextXAlignment.Center, AnchorPoint = Vector2.new(0.5, 0), Position = UDim2.new(x, 0, 0, 38), Size = UDim2.new(1 / 3, 0, 0, 18), BackgroundTransparency = 1 })
	local link = if index > 1 then make("Frame", { Position = UDim2.new(x - 1 / 3, 22, 0, 15), Size = UDim2.new(1 / 3, -44, 0, 2) }) else nil
	return { circle = circle, name = name, link = link }
end
local function paintStop(parts, ok, waiting)
	local tone = if waiting then TONES.amber else TONES.grey
	parts.circle.Text = if ok then "✓" elseif waiting then "…" else ""
	parts.circle.TextColor3, parts.circle.BackgroundColor3 = if ok then C.text else tone.back, if ok then C.blue elseif waiting then tone.text else tone.back
	parts.name.TextColor3 = if ok then C.text else tone.text
	if parts.link then
		parts.link.BackgroundColor3 = if ok then C.blue elseif waiting then tone.text else C.border
	end
end
local function count(index, text)
	local number = label(1, "0", { Font = BOLD, TextSize = 24, TextColor3 = TONES.blue.text })
	return stack(index, 0, { BackgroundColor3 = C.card, number, hint(2, text), corner(10), border(), padding(14, 10) }), number
end
local function homePage()
	local stops = { stop(1, "Studio"), stop(2, "Server"), stop(3, "Claude") }
	elements.stops = stops
	elements.headline = label(2, "", { Font = BOLD, TextSize = 22 })
	elements.detail = label(3, "", { TextColor3 = C.dim })
	elements.connectButton = button("Connect", C.blue, { LayoutOrder = 4, Size = UDim2.new(1, 0, 0, 40), TextSize = 16 })
	elements.connectEdge = border(C.red)
	elements.connectEdge.Parent = elements.connectButton
	elements.glow = make("UIGradient", { Rotation = 90 })
	local connection = card(1, nil, {
		row(1, 60, { stops[1].circle, stops[1].name, stops[2].link, stops[2].circle, stops[2].name, stops[3].link, stops[3].circle, stops[3].name }),
		elements.headline, elements.detail, elements.connectButton, elements.glow,
	})
	connection.BackgroundColor3 = Color3.new(1, 1, 1) -- the glow brings the colour
	local total, failed
	total, elements.totalText = count(1, "Actions")
	failed, elements.failedText = count(2, "Failed")
	total.Size, failed.Size, failed.Position = UDim2.new(0.5, -5, 0, 0), UDim2.new(0.5, -5, 0, 0), UDim2.new(0.5, 5, 0, 0)
	local urlFrame, url = field(1, "http://localhost:58741")
	url.Text = State.getActiveConnection().serverUrl
	url.FocusLost:Connect(function()
		local conn = State.getActiveConnection()
		if conn.isActive then
			return
		end
		local normalized = ServerUrlSettings.normalizeServerUrl(url.Text)
		if normalized ~= "" then
			conn.serverUrl = normalized
			conn.port = ServerUrlSettings.extractPort(normalized) or conn.port
		end
		url.Text = conn.serverUrl
	end)
	elements.urlInput = url
	return {
		connection,
		row(2, 60, { total, failed }),
		checkCard(3),
		card(4, nil, { titled(1, "Server address", urlFrame), hint(2, `{if PlayStatus.isClient then "Stop the playtest" else "Disconnect"} to change it. Most people never need to.`) }),
	}
end

-- Panel --------------------------------------------------------------------------------------------

local function openPage(name)
	for page, parts in elements.pages do
		local open = page == name
		parts.frame.Visible = open
		parts.tab.TextColor3 = if open then C.text else C.dim
		if open then
			TweenService:Create(elements.marker, TweenInfo.new(0.15), { Position = UDim2.new((parts.tab.LayoutOrder - 1) / 3, 12, 0, 38) }):Play()
		end
	end
	elements.notice.Visible = false
	if name == "Keys" then
		send({})
	end
end

local function build(screenGui)
	elements = { screenGui = screenGui, settings = {}, pages = {}, actionCount = 0, total = 0, failed = 0, send = send }
	elements.status = chip({ AnchorPoint = Vector2.new(1, 0), Position = UDim2.new(1, -14, 0, 16), Size = UDim2.fromOffset(0, 24), TextSize = 14 })
	elements.marker = make("Frame", { Size = UDim2.new(1 / 3, -24, 0, 2), Position = UDim2.fromOffset(12, 38), BackgroundColor3 = C.blue })
	elements.notice = make("TextButton", {
		Text = "", Font = MEDIUM, Visible = false, ZIndex = 10, AnchorPoint = Vector2.new(0, 1), Position = UDim2.new(0, 14, 1, -14), Size = UDim2.new(1, -28, 0, 0), AutomaticSize = Enum.AutomaticSize.Y,
		TextWrapped = true, TextXAlignment = LEFT, corner(8), border(), padding(12, 10),
	})
	elements.notice.Activated:Connect(function()
		elements.notice.Visible = false
	end)
	local tabs = make("Frame", { Position = UDim2.fromOffset(0, 58), Size = UDim2.new(1, 0, 0, 41), BackgroundTransparency = 1, elements.marker, make("Frame", { Position = UDim2.fromOffset(0, 40), Size = UDim2.new(1, 0, 0, 1), BackgroundColor3 = C.border }) })
	local main = make("Frame", {
		Size = UDim2.fromScale(1, 1), BackgroundColor3 = C.bg, Parent = screenGui, tabs, elements.status, elements.notice,
		make("Frame", {
			Position = UDim2.fromOffset(14, 12), Size = UDim2.fromOffset(32, 32), BackgroundColor3 = Color3.new(1, 1, 1), corner(8), make("UIGradient", { Color = SPLIT, Rotation = 45 }),
			make("TextLabel", { Text = "F", Font = Enum.Font.BuilderSansExtraBold, TextSize = 22, TextXAlignment = Enum.TextXAlignment.Center, Size = UDim2.fromScale(1, 1), BackgroundTransparency = 1 }),
		}),
		make("TextLabel", {
			Text = '<font color="#84B0FF">FLEX</font> <font color="#FF8A98">MCP</font>', RichText = true, Font = BOLD, TextSize = 19, Position = UDim2.fromOffset(56, 9), Size = UDim2.new(1, -160, 0, 22),
			BackgroundTransparency = 1, TextTruncate = CUT,
		}),
		make("TextLabel", { Text = "Version FLEX_VERSION", TextSize = 13, TextColor3 = C.dim, Position = UDim2.fromOffset(56, 30), Size = UDim2.new(1, -160, 0, 16), BackgroundTransparency = 1 }),
		make("Frame", { Position = UDim2.fromOffset(0, 56), Size = UDim2.new(1, 0, 0, 2), BackgroundColor3 = Color3.new(1, 1, 1), make("UIGradient", { Color = SPLIT }) }),
	})
	for index, page in { { "Home", homePage }, { "Keys", keysPage }, { "Activity", activityPage } } do
		local name, content = page[1], page[2]()
		table.insert(content, list(12))
		table.insert(content, padding(14, 14))
		content.Position, content.Size, content.Visible = UDim2.fromOffset(0, 99), UDim2.new(1, 0, 1, -99), index == 1
		content.BackgroundTransparency, content.ScrollBarThickness, content.ScrollBarImageColor3 = 1, 5, C.border
		content.CanvasSize, content.AutomaticCanvasSize, content.Parent = UDim2.new(), Enum.AutomaticSize.Y, main
		local tab = button(name, C.bg, { LayoutOrder = index, Position = UDim2.fromScale((index - 1) / 3, 0), Size = UDim2.new(1 / 3, 0, 0, 38), BackgroundTransparency = 1 })
		tab.Parent = tabs
		tab.Activated:Connect(function()
			openPage(name)
		end)
		elements.pages[name] = { frame = make("ScrollingFrame", content), tab = tab }
	end
	showCounts()
	openPage("Home")
end
local function init(plugin)
	local gui = plugin:CreateDockWidgetPluginGuiAsync("StudioFlexMCP", DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, false, true, 380, 560, 300, 320))
	gui.Title, gui.Name = "FLEX MCP", "StudioFlexMCP"
	build(gui)
end

local function updateUIState()
	updateToolbarIcon()
	local conn = State.getActiveConnection()
	local diagnostics = State.getTransportDiagnostics(tick())
	local current, playing = PlayStatus.current(conn), PlayStatus.isClient
	local reached = current == "online" or current == "waiting"
	local state, tone, headline, detail
	if current == "offline" then
		server = nil
		state, tone, headline, detail = "Offline", TONES.red, "Not connected", if playing then "Stop the playtest and press Connect." else "Press Connect to let Claude work in this Studio."
	elseif current == "online" then
		state, tone, headline, detail = if playing then "Playing" else "Online", TONES.blue, "Connected", if playing then "Claude can work in this playtest." else "Claude can work in this Studio."
	elseif playing and current == "connecting" then
		state, tone, headline, detail = "Connecting", TONES.amber, "Joining the playtest", "This takes a few seconds."
	elseif current == "waiting" then
		state, tone, headline, detail = "Waiting", TONES.amber, "Waiting for Claude", "The server runs, but Claude has not connected. Restart Claude if this stays."
	else
		state, tone, headline, detail = "Connecting", TONES.amber, diagnostics.status, `{diagnostics.detail}\nIs Claude running? It starts the server.`
	end
	setTone(elements.status, state, tone)
	elements.headline.Text, elements.detail.Text = headline, detail
	elements.glow.Color = ColorSequence.new(tone.back, C.card)
	paintStop(elements.stops[1], true)
	paintStop(elements.stops[2], reached, current ~= "offline")
	paintStop(elements.stops[3], current == "online", reached)
	elements.connectButton.Visible = not playing -- the edit window and the playtest's server connect
	elements.connectButton.Text = if conn.isActive then "Disconnect" else "Connect"
	elements.connectEdge.Enabled = conn.isActive
	elements.connectButton.TextColor3 = if conn.isActive then TONES.red.text else C.text
	elements.connectButton.BackgroundColor3 = if conn.isActive then TONES.red.back else C.blue
	elements.urlInput.TextEditable = not conn.isActive and not playing
	elements.urlInput.TextColor3 = if conn.isActive or playing then C.dim else C.text
end

return {
	init = init,
	build = build,
	updateUIState = updateUIState,
	updateToolbarIcon = updateToolbarIcon,
	setToolbarButton = setToolbarButton,
	addActivity = addActivity,
	-- Called each time Studio has registered; the token is the secret of that registration.
	setServer = function(url, peerId, token)
		server = { url = url, peerId = peerId, token = token }
		if elements.pages.Keys.frame.Visible then
			task.spawn(send, {})
		end
	end,
	getElements = function()
		return elements
	end,
}
