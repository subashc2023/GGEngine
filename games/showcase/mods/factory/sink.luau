-- A sink, on a line: takes each item that comes to rest at the line's front, of any kind, and
-- counts them. A machine takes only its recipe's inputs, so a line of ore and plates would block
-- one.
local Belt = gg.component("Belt")

local Sink = gg.declare("Sink", { ore = 0, plates = 0 })

local PLATE = gg.item_kind("plate")

-- Takes the item at rest at `line`'s front, if there is one.
local function take(line)
    local kind = gg.belt_take(line, line[Belt.length], 0)
    if kind == PLATE then
        line[Sink.plates] += 1
    elseif kind ~= nil then
        line[Sink.ore] += 1
    end
end

-- An item already at rest as the sink comes doesn't arrive again.
function Sink.added(line)
    take(line)
end

function Sink.arrived(line, _kind)
    take(line)
end

return Sink
