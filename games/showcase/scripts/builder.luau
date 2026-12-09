-- A builder: builds where the pointer is (`Point`). `Talk` takes the next tool, and `Turn` turns a
-- building a quarter clockwise, its columns and rows swapped. `Dig` (the left button) builds:
--
-- - a door, or a building of several tiles, as it's pressed;
-- - walls along a line and floors over a rectangle, from the tile where it was pressed to the
--   pointer's, as it's released. A line runs the way the pointer went farther.
--
-- `Place` (the right button) takes down a layer on each tile of the rectangle it drags, as it's
-- released: a building, else a wall or door, else a floor. Ghosts show the run: green where it
-- fits and red where it doesn't, and red over what a drag takes down. The hint names the tool.
local Transform = gg.component("Transform")
local Footprint = gg.component("Footprint")
local Sprite = gg.component("Sprite")
local Text = gg.component("Text")

-- What a drag does, in `dragging`: 0 is none.
local BUILD, TAKE = 1, 2

local Builder = gg.declare("Builder", {
    tool = 1,
    turn = 0,
    shown = 0,
    world = "Ground",
    hint = "Hint",
    -- `BUILD`, `TAKE` or 0, and the column and row in `x` and `y` of the tile the drag began on.
    dragging = 0,
    from = vector.create(0, 0, 0),
    built = 0,
    taken = 0,
})

-- Walls and doors are tiles, floors a layer under them, and buildings footprints of a prefab.
-- A door turns to the walls either side of it: `D` between walls left and right, `E` up and down.
-- A building turned `k` quarters is `prefabs/<stem>_<k>.prefab`, shown by the ghost named
-- `Ghost <stem>_<k>`; unturned, it's `<stem>.prefab` and `Ghost <stem>`.
local TOOLS = {
    { name = "stone wall", tile = "#" },
    { name = "door", door = true },
    { name = "plank floor", floor = "p" },
    { name = "paving", floor = "=" },
    { name = "bed", stem = "bed", columns = 1, rows = 2 },
    { name = "furnace", stem = "furnace", columns = 2, rows = 2 },
    { name = "storehouse", stem = "storehouse", columns = 3, rows = 3 },
}
for _, tool in TOOLS do
    if tool.stem then
        tool.prefabs, tool.ghosts = {}, {}
        for turn = 0, 3 do
            local stem = if turn == 0 then tool.stem else `{tool.stem}_{turn}`
            tool.prefabs[turn] = `prefabs/{stem}.prefab`
            tool.ghosts[turn] = `Ghost {stem}`
        end
    end
end
local TURNED = { [0] = "", ", turned a quarter", ", turned a half", ", turned three quarters" }

-- The most tiles a run reaches each way, the tile its drag began on included.
local MOST = 16

local BUILT = { ["#"] = true, ["D"] = true, ["E"] = true }
local FITS = vector.create(0.55, 1, 0.55, 0.6)
local MISFITS = vector.create(1, 0.35, 0.3, 0.6)
local HIDDEN = vector.create(1, 1, 1, 0)
-- How high a tile's ghost stands, over the tiles and what stands on them.
local OVER = 0.5
-- How far nearer than its tile's middle a building's ghost stands, in tiles, so it draws over a
-- building on its tile: of two sprites standing at one place, either may draw last.
local NEARER = 0.001

-- Each footprint standing: its entity, and its least and most column and row.
local function footprints()
    local standing = {}
    for _, building in gg.each("Footprint") do
        local left, front = gg.tile_at(building[Transform.translation])
        table.insert(standing, {
            entity = building,
            left = left,
            right = left + building[Footprint.columns] - 1,
            back = front - building[Footprint.rows] + 1,
            front = front,
        })
    end
    return standing
end

-- The building of `standing` that covers the tile at `column`, `row`, if any.
local function covering(standing, column, row)
    for _, it in standing do
        if column >= it.left and column <= it.right and row >= it.back and row <= it.front then
            return it.entity
        end
    end
    return nil
end

-- The door that fits the walls round the tile at `column`, `row`, if any.
local function door_for(column, row)
    local wall = function(dx, dy)
        return BUILT[gg.tile(gg.tile_middle(column + dx, row + dy)) or ""]
    end
    if wall(-1, 0) and wall(1, 0) then
        return "D"
    elseif wall(0, -1) and wall(0, 1) then
        return "E"
    end
    return nil
end

-- Whether `tool`, a tile's or floor's, may go on the tile at `column`, `row`, and the character it
-- puts there.
local function fits(tool, standing, column, row)
    if tool.floor then
        return covering(standing, column, row) == nil, tool.floor
    elseif tool.door then
        local door = door_for(column, row)
        return door ~= nil and covering(standing, column, row) == nil, door
    end
    local at = gg.tile_middle(column, row)
    return gg.tile(at) ~= tool.tile and gg.fits(at, 1, 1), tool.tile
end

-- What a take-down finds on the tile at `column`, `row`: a building, `"tile"` for a wall or door,
-- `"floor"`, or nil.
local function standing_on(standing, column, row)
    local building = covering(standing, column, row)
    if building then
        return building
    end
    local at = gg.tile_middle(column, row)
    if BUILT[gg.tile(at) or ""] then
        return "tile"
    end
    return if gg.floor(at) ~= nil then "floor" else nil
end

-- Calls `each` with the column and row of each tile from the tile at `from` to the one at
-- `column`, `row`: a line along the way it went farther, else a rectangle.
local function run(from, column, row, line, each)
    local across = math.clamp(column - from.x, 1 - MOST, MOST - 1)
    local up = math.clamp(row - from.y, 1 - MOST, MOST - 1)
    if line and math.abs(across) >= math.abs(up) then
        up = 0
    elseif line then
        across = 0
    end
    local right, down = if across < 0 then -1 else 1, if up < 0 then -1 else 1
    for y = from.y, from.y + up, down do
        for x = from.x, from.x + across, right do
            each(x, y)
        end
    end
end

-- Shows a ghost on each tile of `tiles`, each `{ x, y, color }`, spawning those it lacks, and
-- hides the rest.
local function show(tiles)
    local ghosts = gg.each("BuildGhost")
    for at = #ghosts + 1, #tiles do
        ghosts[at] = gg.spawn({ BuildGhost = {}, Sprite = { color = HIDDEN }, Transform = {} })
    end
    for at, ghost in ghosts do
        local tile = tiles[at]
        if tile then
            local middle = gg.tile_middle(tile[1], tile[2])
            ghost[Transform.translation] = vector.create(middle.x, middle.y, OVER)
            ghost[Sprite.color] = tile[3]
        else
            ghost[Sprite.color] = HIDDEN
        end
    end
end

-- Shows the building ghost named `name` on the tile at `at` in `color`, and hides the others.
local function show_building(name, at, color)
    for _, tool in TOOLS do
        for _, each in tool.ghosts or {} do
            local ghost = gg.find(each)
            if ghost ~= nil and each == name then
                local z = ghost[Transform.translation].z
                ghost[Transform.translation] = vector.create(at.x, at.y - NEARER, z)
                ghost[Sprite.color] = color
            elseif ghost ~= nil then
                ghost[Sprite.color] = HIDDEN
            end
        end
    end
end

-- Names the tool, and how a building turns, on the hint.
local function name_tool(entity, tool, turn)
    local shown = entity[Builder.tool] * 4 + (if tool.stem then turn else 0)
    if entity[Builder.shown] == shown then
        return
    end
    entity[Builder.shown] = shown
    local hint = gg.find(entity[Builder.hint])
    if hint ~= nil then
        local turned = if tool.stem then TURNED[turn] else ""
        hint[Text.text] = `Building: {tool.name}{turned}. The left button builds, dragged for walls `
            .. "and floors; the right, dragged, takes down.\nE takes the next tool, and Q turns a "
            .. "building. Walk into a room to lift its roof."
    end
end

-- Builds the run of `tool`, a wall's or a floor's, that ends at the tile at `column`, `row`.
local function build_run(entity, tool, standing, column, row)
    run(entity[Builder.from], column, row, tool.tile ~= nil, function(x, y)
        local fit, symbol = fits(tool, standing, x, y)
        if not fit then
            return
        end
        local at = gg.tile_middle(x, y)
        local changed = if tool.floor then gg.set_floor(at, symbol) else gg.set_tile(at, symbol)
        if changed then
            entity[Builder.built] += 1
        end
    end)
end

-- Takes down a layer on each tile of the rectangle that ends at the tile at `column`, `row`, and a
-- building once however many of its tiles it covers.
local function take_down(entity, standing, column, row)
    local found = {}
    run(entity[Builder.from], column, row, false, function(x, y)
        local there = standing_on(standing, x, y)
        if there then
            table.insert(found, { x, y, there })
        end
    end)
    for _, it in found do
        local there, at = it[3], gg.tile_middle(it[1], it[2])
        local taken = false
        if there == "tile" then
            taken = gg.set_tile(at, " ")
        elseif there == "floor" then
            taken = gg.set_floor(at, nil)
        elseif gg.alive(there) then
            gg.despawn(there)
            taken = true
        end
        if taken then
            entity[Builder.taken] += 1
        end
    end
end

function Builder.tick(entity)
    if gg.action.pressed("Talk") ~= nil then
        entity[Builder.tool] = entity[Builder.tool] % #TOOLS + 1
        entity[Builder.dragging] = 0
    end
    if gg.action.pressed("Turn") ~= nil then
        entity[Builder.turn] = (entity[Builder.turn] + 1) % 4
    end
    local tool, turn = TOOLS[entity[Builder.tool]], entity[Builder.turn]
    name_tool(entity, tool, turn)
    local point = gg.action.point("Point")
    if point == nil then
        return
    end
    local column, row = gg.tile_at(point)
    local here = vector.create(column, row, 0)
    local standing = footprints()
    local dug, placed = gg.action.pressed("Dig") ~= nil, gg.action.pressed("Place") ~= nil
    if entity[Builder.dragging] == 0 and (dug and not tool.stem and not tool.door or placed) then
        entity[Builder.dragging] = if placed then TAKE else BUILD
        entity[Builder.from] = here
    end
    local dragging = entity[Builder.dragging]
    -- The run's ghosts: what a drag takes down, the wall's line or floor's rectangle, or the door.
    local tiles = {}
    if dragging == TAKE then
        run(entity[Builder.from], column, row, false, function(x, y)
            if standing_on(standing, x, y) then
                table.insert(tiles, { x, y, MISFITS })
            end
        end)
    elseif not tool.stem then
        local from = if dragging == BUILD then entity[Builder.from] else here
        run(from, column, row, tool.tile ~= nil, function(x, y)
            table.insert(tiles, { x, y, if fits(tool, standing, x, y) then FITS else MISFITS })
        end)
    end
    show(tiles)
    -- A building or a door goes down as `Dig` is pressed.
    local at = gg.tile_middle(column, row)
    if tool.door and dug then
        local fit, door = fits(tool, standing, column, row)
        if fit and gg.set_tile(at, door) then
            entity[Builder.built] += 1
        end
    end
    local ghost = nil
    if tool.stem and dragging ~= TAKE then
        local columns, rows = tool.columns, tool.rows
        if turn % 2 == 1 then
            columns, rows = rows, columns
        end
        local fit = gg.fits(at, columns, rows)
        if fit and dug then
            local ground = gg.find(entity[Builder.world])
            gg.spawn({ Transform = { translation = at } }, { prefab = tool.prefabs[turn], parent = ground })
            entity[Builder.built] += 1
        end
        ghost = tool.ghosts[turn]
        show_building(ghost, at, if fit then FITS else MISFITS)
    end
    if ghost == nil then
        show_building(nil, at, HIDDEN)
    end
    -- A drag's run goes up or comes down as its button is released.
    if dragging == BUILD and gg.action.released("Dig") ~= nil then
        build_run(entity, tool, standing, column, row)
        entity[Builder.dragging] = 0
    elseif dragging == TAKE and gg.action.released("Place") ~= nil then
        take_down(entity, standing, column, row)
        entity[Builder.dragging] = 0
    end
end

return Builder
