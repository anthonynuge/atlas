--- Atlas plugin for yazi: safe trash / restore / undo via the atlas CLI.
--- Usage (keymap.toml): run = "plugin atlas -- trash" | "-- undo" | "-- restore"
--- Phase 2 will switch this to the daemon socket; the command surface is stable.

--- @sync entry
local selected_or_hovered = ya.sync(function()
	local tab, paths = cx.active, {}
	for _, u in pairs(tab.selected) do
		paths[#paths + 1] = tostring(u)
	end
	if #paths == 0 and tab.current.hovered then
		paths[1] = tostring(tab.current.hovered.url)
	end
	return paths
end)

local function run_atlas(args)
	local child, err = Command("atlas")
		:arg(args)
		:stdout(Command.PIPED)
		:stderr(Command.PIPED)
		:spawn()
	if not child then
		return nil, "failed to spawn atlas: " .. tostring(err)
	end
	local output, werr = child:wait_with_output()
	if not output then
		return nil, "atlas did not finish: " .. tostring(werr)
	end
	if not output.status.success then
		return nil, output.stderr ~= "" and output.stderr or output.stdout
	end
	return output.stdout, nil
end

local function notify(content, level)
	ya.notify({ title = "Atlas", content = content, timeout = 5, level = level or "info" })
end

local M = {}

function M:entry(job)
	local action = job.args[1]
	if action == "trash" then
		local paths = selected_or_hovered()
		if #paths == 0 then
			return notify("nothing selected", "warn")
		end
		local args = { "trash", "put" }
		for _, p in ipairs(paths) do
			args[#args + 1] = p
		end
		local out, err = run_atlas(args)
		if err then
			return notify(err, "error")
		end
		notify(out)
	elseif action == "undo" then
		local out, err = run_atlas({ "undo" })
		if err then
			return notify(err, "error")
		end
		notify(out)
	elseif action == "restore" then
		local out, err = run_atlas({ "trash", "restore" })
		if err then
			return notify(err, "error")
		end
		notify(out)
	else
		notify("unknown action: " .. tostring(action), "error")
	end
end

return M
