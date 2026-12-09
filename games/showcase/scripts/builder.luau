-- A builder: builds where the mouse points, `aim`, which the showcase's layer sets. `Talk` takes
-- the next tool. `Dig` (the left button) builds it: held, walls, doors and floors drag; a
-- building goes up once a press. `Place` (the right button), held, takes down what's there: a
-- building, else a wall or door, else a floor. The ghost named by the tool shows it where it
-- would go: green where it fits, red where it doesn't. The hint names the tool.
local Transform = gg.component("Transform")
local Footprint = gg.component("Footprint")
local Sprite = gg.component("Sprite")
local Text = gg.component("Text")

local Builder = gg.declare("Builder", {
    aim = vector.create(0, 0, 0),
    tool = 1,
    shown = 0,
    world = "Ground",
    hint = "Hint",
    built = 0,
    taken = 0,
})

-- Walls and doors are tiles, floors a layer under them, and buildings footprints of a prefab.
-- A door turns to the walls either side of it: `D` between walls left and right, `E` up and down.
local TOOLS = {
    { name = "stone wall", tile = "#", ghost = "Ghost" },
    { name = "door", door = true, ghost = "Ghost" },
    { name = "plank floor", floor = "p", ghost = "Ghost" },
    { name = "paving", floor = "=", ghost = "Ghost" },
    { name = "bed", prefab = "prefabs/bed.prefab", columns = 1, rows = 2, ghost = "Ghost bed" },
    { name = "furnace", prefab = "prefabs/furnace.prefab", columns = 2, rows = 2, ghost = "Ghost furnace" },
    { name = "storehouse", prefab = "prefabs/storehouse.prefab", columns = 3, rows = 3, ghost = "Ghost storehouse" },
}

local BUILT = { ["#"] = true, ["D"] = true, ["E"] = true }
local FITS = vector.create(0.55, 1, 0.55, 0.6)
local MISFITS = vector.create(1, 0.35, 0.3, 0.6)
local HIDDEN = vector.create(1, 1, 1, 0)
-- How far nearer than its tile's middle a ghost stands, in tiles, so a building's ghost draws over
-- a building on its tile: of two sprites standing at one place, either may draw last.
local NEARER = 0.001

-- The column and row of the tile holding `at`, and its middle.
local function tile_of(at)
    local column, row = math.floor(at.x), math.floor(-at.y)
    return column, row, vector.create(column + 0.5, -row - 0.5, 0)
end

-- The middle of the tile at `column`, `row`.
local function middle(column, row)
    return vector.create(column + 0.5, -row - 0.5, 0)
end

-- The footprint covering the tile at `column`, `row`, if any.
local function footprint_at(column, row)
    for _, standing in gg.each("Footprint") do
        local at = standing[Transform.translation]
        local left, front = math.floor(at.x), math.floor(-at.y)
        local right = left + standing[Footprint.columns] - 1
        local back = front - standing[Footprint.rows] + 1
        if column >= left and column <= right and row >= back and row <= front then
            return standing
        end
    end
    return nil
end

-- The door that fits the walls round the tile at `column`, `row`, if any.
local function door_for(column, row)
    local wall = function(dx, dy)
        local symbol = gg.tile(middle(column + dx, row + dy))
        return symbol == "#" or symbol == "D" or symbol == "E"
    end
    if wall(-1, 0) and wall(1, 0) then
        return "D"
    elseif wall(0, -1) and wall(0, 1) then
        return "E"
    end
    return nil
end

-- Whether `tool` may go at the tile at `column`, `row`, and the character it puts there.
local function fits(tool, column, row, at)
    if tool.prefab then
        return gg.fits(at, tool.columns, tool.rows)
    elseif tool.floor then
        return footprint_at(column, row) == nil
    elseif tool.door then
        local door = door_for(column, row)
        return door ~= nil and footprint_at(column, row) == nil, door
    end
    local here = gg.tile(at)
    return here ~= tool.tile and gg.fits(at, 1, 1), tool.tile
end

-- Takes down what stands at the tile at `column`, `row`: a building, a wall or door, or a floor.
local function take_down(column, row, at)
    local standing = footprint_at(column, row)
    if standing then
        gg.despawn(standing)
        return true
    elseif BUILT[gg.tile(at) or ""] then
        return gg.set_tile(at, " ")
    end
    return gg.set_floor(at, nil)
end

function Builder.tick(entity)
    if gg.action.pressed("Talk") ~= nil then
        entity[Builder.tool] = entity[Builder.tool] % #TOOLS + 1
    end
    local tool = TOOLS[entity[Builder.tool]]
    local column, row, at = tile_of(entity[Builder.aim])
    local fit, symbol = fits(tool, column, row, at)
    if tool.prefab then
        if fit and gg.action.pressed("Dig") ~= nil then
            local ground = gg.find(entity[Builder.world])
            gg.spawn({ Transform = { translation = at } }, { prefab = tool.prefab, parent = ground })
            entity[Builder.built] += 1
        end
    elseif fit and gg.action.held("Dig") then
        local changed = if tool.floor then gg.set_floor(at, tool.floor) else gg.set_tile(at, symbol)
        if changed then
            entity[Builder.built] += 1
        end
    end
    if gg.action.held("Place") and take_down(column, row, at) then
        entity[Builder.taken] += 1
    end
    -- The tool's ghost where it would go; the others hidden.
    for _, each in TOOLS do
        local ghost = gg.find(each.ghost)
        if ghost ~= nil and each.ghost ~= tool.ghost then
            ghost[Sprite.color] = HIDDEN
        end
    end
    local ghost = gg.find(tool.ghost)
    if ghost ~= nil then
        local z = ghost[Transform.translation].z
        ghost[Transform.translation] = vector.create(at.x, at.y - NEARER, z)
        ghost[Sprite.color] = if fit then FITS else MISFITS
    end
    if entity[Builder.shown] ~= entity[Builder.tool] then
        entity[Builder.shown] = entity[Builder.tool]
        local hint = gg.find(entity[Builder.hint])
        if hint ~= nil then
            hint[Text.text] = "Building: " .. tool.name .. ". The left button builds where the mouse points; "
                .. "the right takes down.\nE takes the next tool. Walk into a room to lift its roof."
        end
    end
end

return Builder
