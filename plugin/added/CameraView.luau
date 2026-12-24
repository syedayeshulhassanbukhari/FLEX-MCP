-- capture_screenshot with `view`: shows an object or a place for one picture, then puts the user's camera back.
local Utils = require(script.Parent.Utils)

-- Seen from the object, which looks along -Z. A little from above, because that shows more.
local SIDES = {
	front = Vector3.new(0, 0.15, -1), back = Vector3.new(0, 0.15, 1), left = Vector3.new(-1, 0.15, 0), right = Vector3.new(1, 0.15, 0),
	top = Vector3.new(0, 1, 0.01), corner = Vector3.new(0.8, 0.6, -1),
}
local SETTLE = 0.35 -- seconds until Studio has drawn the new view in full detail
local saved

local function boxOf(item)
	if item:IsA("Model") then
		return item:GetBoundingBox()
	elseif item:IsA("BasePart") then
		return item.CFrame, item.Size
	end
	local low, high = Vector3.one * math.huge, Vector3.one * -math.huge
	for _, part in item:QueryDescendants("BasePart") do
		local reach = Vector3.zero
		for _, axis in { part.CFrame.XVector * part.Size.X, part.CFrame.YVector * part.Size.Y, part.CFrame.ZVector * part.Size.Z } do
			reach += axis:Abs() / 2
		end
		low, high = low:Min(part.Position - reach), high:Max(part.Position + reach)
	end
	if low.X > high.X then
		error(`{item:GetFullName()} has no parts to show.`, 0)
	end
	return CFrame.new((low + high) / 2), high - low
end

-- Where the camera must stand to see the whole box from that side.
local function standBack(camera, box, size, side)
	local look = box.LookVector * Vector3.new(1, 0, 1)
	local facing = if look.Magnitude > 0.1 then CFrame.lookAt(Vector3.zero, look) else CFrame.identity
	local direction = facing:VectorToWorldSpace(SIDES[side]).Unit
	local view = CFrame.lookAt(direction, Vector3.zero)
	local tall = math.tan(math.rad(camera.FieldOfView) / 2)
	local wide = tall * camera.ViewportSize.X / camera.ViewportSize.Y
	local distance = 1
	for x = -1, 1, 2 do
		for y = -1, 1, 2 do
			for z = -1, 1, 2 do
				local edge = view:VectorToObjectSpace(box:VectorToWorldSpace(size / 2 * Vector3.new(x, y, z)))
				distance = math.max(distance, edge.Z + math.max(math.abs(edge.X) / wide, math.abs(edge.Y) / tall))
			end
		end
	end
	return box.Position + direction * distance * 1.1
end

local function goBack()
	local camera = workspace.CurrentCamera
	-- Someone who moved the camera meanwhile keeps it.
	if saved and (camera.CFrame.Position - saved.shown).Magnitude < 0.05 then
		camera.CFrame, camera.Focus = saved.cframe, saved.focus
	end
	saved = nil
end

local function cameraView(data)
	goBack()
	if data.back then
		return { success = true }
	end
	local camera = workspace.CurrentCamera
	local warning
	local target, from = data.to and Vector3.new(unpack(data.to)), data.from and Vector3.new(unpack(data.from))
	if data.path then
		local item = Utils.getInstanceByPath(data.path)
		if not item then
			return { error = `Instance not found: {data.path}` }
		end
		local boxed, box, size = pcall(boxOf, item)
		if not boxed then
			return { error = box }
		end
		target = box.Position
		if Utils.resolveInstancePath(data.path).ambiguity then
			warning = "Several objects have this path; the first one was shown."
		end
		from = from or standBack(camera, box, size, data.side or "front")
	end
	saved = { cframe = camera.CFrame, focus = camera.Focus, shown = from }
	camera.CFrame, camera.Focus = CFrame.lookAt(from, target), CFrame.new(target)
	task.wait(SETTLE)
	return { success = true, from = { from.X, from.Y, from.Z }, to = { target.X, target.Y, target.Z }, pathWarning = warning }
end

return { cameraView = cameraView }
