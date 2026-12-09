-- A builder: places blueprints where the pointer is (`Point`), which colonists haul materials to
-- and build (`blueprint.luau`). `Talk` takes the next tool, and `Turn` turns a building a quarter
-- clockwise, its columns and rows swapped. `Dig` (the left button) places:
--
-- - a door, or a building of several tiles, as it's pressed;
-- - walls along a line and floors over a rectangle, from the tile where it was pressed to the
--   pointer's, as it's released. A line runs the way the pointer went farther.
--
-- `Place` (the right button) takes down a layer on each tile of the rectangle it drags, as it's
-- released: a building, else a wall or door, else a floor, a blueprint before what's built. What
-- was built comes back as its materials, piled on its tile, and a blueprint gives back what was
-- brought to it. Ghosts show the run: green where it fits and red where it doesn't, and red over
-- what a drag takes down. The hint names the tool and its cost.
local Construction = require("./construction")

local Transform = gg.component("Transform")
local Footprint = gg.component("Footprint")
local Sprite = gg.component("Sprite")
local Text = gg.component("Text")
local Name = gg.component("Name")
local Stock = gg.component("Stock")
-- `blueprint.luau` declares it: scripts load in their paths' order, so it loads before this one.
local Blueprint = gg.component("Blueprint")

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
    placed = 0,
    taken = 0,
})

-- Walls and doors are tiles, floors a layer under them, and buildings footprints of a prefab.
-- A door turns to the walls either side of it: `D` between walls left and right, `E` up and down.
-- A building turned `k` quarters is `prefabs/<stem>_<k>.prefab`, shown by the ghost named
-- `Ghost <stem>_<k>`; unturned, it's `<stem>.prefab` and `Ghost <stem>`. `cost` names its cost
-- in `Construction.COSTS`.
local TOOLS = {
    { name = "stone wall", tile = "#", cost = "#" },
    { name = "door", door = true, cost = "D" },
    { name = "plank floor", floor = "p", cost = "p" },
    { name = "paving", floor = "=", cost = "=" },
    { name = "bed", stem = "bed", columns = 1, rows = 2, cost = "Bed" },
    { name = "furnace", stem = "furnace", columns = 2, rows = 2, cost = "Furnace" },
    { name = "storehouse", stem = "storehouse", columns = 3, rows = 3, cost = "Storehouse" },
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
-- How high a tile's ghost stands, over the tiles and what stands on them, and a blueprint's under
-- it: a wall's or door's over a floor's.
local OVER = 0.5
local PLANNED_TILE, PLANNED_FLOOR = 0.4, 0.39
-- A floor's blueprint is drawn smaller than a wall's, so one under the other shows.
local FLOOR_SCALE = vector.create(0.7, 0.7, 1)
-- How far nearer than its tile's middle a building's ghost stands, in tiles, so it draws over a
-- building on its tile: of two sprites standing at one place, either may draw last.
local NEARER = 0.001

-- The key of the tile at `column`, `row` in a table of tiles.
local function key(column, row)
    return `{column},{row}`
end

-- Each footprint standing, blueprints' included: its entity, and its least and most column and
-- row.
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

-- The blueprints of walls and doors, and of floors, each a table by tile's key.
local function plans()
    local tiles, floors = {}, {}
    for _, plan in gg.each("Blueprint") do
        local layer = plan[Blueprint.layer]
        if layer ~= "building" then
            local column, row = gg.tile_at(plan[Transform.translation])
            local plans = if layer == "floor" then floors else tiles
            plans[key(column, row)] = plan
        end
    end
    return { tiles = tiles, floors = floors }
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

-- Whether the tile at `column`, `row` holds a wall or door, built or planned.
local function walled(planned, column, row)
    return BUILT[gg.tile(gg.tile_middle(column, row)) or ""] or planned.tiles[key(column, row)] ~= nil
end

-- The door that fits the walls round the tile at `column`, `row`, if any: built walls or planned.
local function door_for(planned, column, row)
    local wall = function(dx, dy)
        return walled(planned, column + dx, row + dy)
    end
    if wall(-1, 0) and wall(1, 0) then
        return "D"
    elseif wall(0, -1) and wall(0, 1) then
        return "E"
    end
    return nil
end

-- Whether `tool`, a tile's or floor's, may be planned on the tile at `column`, `row`, and the
-- character it puts there. A door may go in place of a wall's blueprint, which it replaces.
local function fits(tool, standing, planned, column, row)
    local at, here = gg.tile_middle(column, row), key(column, row)
    if tool.floor then
        local free = covering(standing, column, row) == nil and planned.floors[here] == nil
        return free and gg.floor(at) ~= tool.floor, tool.floor
    elseif tool.door then
        local door = door_for(planned, column, row)
        local plan = planned.tiles[here]
        local replaces = plan == nil or plan[Blueprint.symbol] == "#"
        local free = door ~= nil and covering(standing, column, row) == nil and replaces
        return free and gg.tile(at) ~= door, door
    end
    local free = planned.tiles[here] == nil and gg.fits(at, 1, 1)
    return free and gg.tile(at) ~= tool.tile, tool.tile
end

-- Whether a building `columns` across and `rows` up fits from the tile at `at`: `gg.fits`, and
-- no wall's or door's blueprint under it.
local function building_fits(planned, at, columns, rows)
    if not gg.fits(at, columns, rows) then
        return false
    end
    local left, front = gg.tile_at(at)
    for row = front - rows + 1, front do
        for column = left, left + columns - 1 do
            if planned.tiles[key(column, row)] then
                return false
            end
        end
    end
    return true
end

-- What a take-down finds on the tile at `column`, `row`: a building or a blueprint, `"tile"` for
-- a wall or door, `"floor"`, or nil.
local function standing_on(standing, planned, column, row)
    local here = key(column, row)
    local building = covering(standing, column, row)
    if building then
        return building
    end
    local at = gg.tile_middle(column, row)
    if planned.tiles[here] then
        return planned.tiles[here]
    elseif BUILT[gg.tile(at) or ""] then
        return "tile"
    elseif planned.floors[here] then
        return planned.floors[here]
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

-- Names the tool, its cost and how a building turns, on the hint.
local function name_tool(entity, tool, turn)
    local shown = entity[Builder.tool] * 4 + (if tool.stem then turn else 0)
    if entity[Builder.shown] == shown then
        return
    end
    entity[Builder.shown] = shown
    local hint = gg.find(entity[Builder.hint])
    if hint ~= nil then
        local turned = if tool.stem then TURNED[turn] else ""
        local cost = Construction.named(Construction.COSTS[tool.cost])
        hint[Text.text] = `Building: {tool.name}{turned}, {cost}. The left button plans it, dragged `
            .. "for walls and floors, and colonists build it; the right, dragged, takes down.\nE "
            .. "takes the next tool, and Q turns a building. Walk into a room to lift its roof."
    end
end

-- Places a blueprint of a wall or door (`layer` `"tile"`) or a floor, `symbol`, on the tile at
-- `column`, `row`, and returns it.
local function plan_tile(entity, layer, symbol, column, row)
    local costs = Construction.COSTS[symbol]
    local floor = layer == "floor"
    local middle = gg.tile_middle(column, row)
    local z = if floor then PLANNED_FLOOR else PLANNED_TILE
    local plan = gg.spawn({
        Blueprint = { layer = layer, symbol = symbol, need = costs.count, work = costs.work },
        Stock = { kind = costs.kind, count = 0 },
        Sprite = { color = HIDDEN },
        Transform = {
            translation = vector.create(middle.x, middle.y, z),
            scale = if floor then FLOOR_SCALE else vector.create(1, 1, 1),
        },
    }, { parent = gg.find(entity[Builder.world]) })
    entity[Builder.placed] += 1
    return plan
end

-- Gives back what was brought to `plan`, a blueprint, piled on its tile, and takes it away with
-- its haul and job: a colonist carrying to it puts its load down where it stands.
local function take_plan(ground, plan)
    local column, row = gg.tile_at(plan[Transform.translation])
    Construction.put(ground, column, row, plan[Stock.kind], plan[Stock.count])
    for _, job in { plan[Blueprint.haul], plan[Blueprint.job] } do
        if gg.alive(job) then
            gg.cancel_job(job)
        end
    end
    gg.despawn(plan)
end

-- Plans the run of `tool`, a wall's or a floor's, that ends at the tile at `column`, `row`.
local function plan_run(entity, tool, standing, planned, column, row)
    run(entity[Builder.from], column, row, tool.tile ~= nil, function(x, y)
        local fit, symbol = fits(tool, standing, planned, x, y)
        if fit then
            local layer = if tool.floor then "floor" else "tile"
            local plans = if tool.floor then planned.floors else planned.tiles
            plans[key(x, y)] = plan_tile(entity, layer, symbol, x, y)
        end
    end)
end

-- Takes down a layer on each tile of the rectangle that ends at the tile at `column`, `row`, and a
-- building once however many of its tiles it covers. What was built comes back as its materials.
local function take_down(entity, standing, planned, column, row)
    local ground = gg.find(entity[Builder.world])
    local found, seen = {}, {}
    run(entity[Builder.from], column, row, false, function(x, y)
        local there = standing_on(standing, planned, x, y)
        -- A building covering several tiles comes down once.
        if there and not seen[there] then
            if type(there) ~= "string" then
                seen[there] = true
            end
            table.insert(found, { x, y, there })
        end
    end)
    for _, it in found do
        local there, x, y = it[3], it[1], it[2]
        local at = gg.tile_middle(x, y)
        local taken = false
        if there == "tile" then
            local was = gg.tile(at)
            taken = gg.set_tile(at, " ")
            if taken then
                Construction.refund(ground, x, y, Construction.COSTS[was])
            end
        elseif there == "floor" then
            local was = gg.floor(at)
            taken = gg.set_floor(at, nil)
            if taken then
                Construction.refund(ground, x, y, Construction.COSTS[was])
            end
        elseif gg.alive(there) and gg.has(there, "Blueprint") then
            take_plan(ground, there)
            taken = true
        elseif gg.alive(there) then
            local left, front = gg.tile_at(there[Transform.translation])
            Construction.refund(ground, left, front, Construction.COSTS[there[Name["0"]]])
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
    local standing, planned = footprints(), plans()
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
            if standing_on(standing, planned, x, y) then
                table.insert(tiles, { x, y, MISFITS })
            end
        end)
    elseif not tool.stem then
        local from = if dragging == BUILD then entity[Builder.from] else here
        run(from, column, row, tool.tile ~= nil, function(x, y)
            local fit = fits(tool, standing, planned, x, y)
            table.insert(tiles, { x, y, if fit then FITS else MISFITS })
        end)
    end
    show(tiles)
    -- A building or a door is planned as `Dig` is pressed. A door replaces a wall's blueprint.
    local at = gg.tile_middle(column, row)
    if tool.door and dug then
        local fit, door = fits(tool, standing, planned, column, row)
        if fit then
            local plan = planned.tiles[key(column, row)]
            if plan then
                take_plan(gg.find(entity[Builder.world]), plan)
            end
            plan_tile(entity, "tile", door, column, row)
        end
    end
    local ghost = nil
    if tool.stem and dragging ~= TAKE then
        local columns, rows = tool.columns, tool.rows
        if turn % 2 == 1 then
            columns, rows = rows, columns
        end
        local fit = building_fits(planned, at, columns, rows)
        if fit and dug then
            local ground = gg.find(entity[Builder.world])
            local plan = gg.spawn({ Transform = { translation = at } }, { prefab = tool.prefabs[turn], parent = ground })
            plan[Footprint.solid] = false
            plan[Sprite.color] = HIDDEN
            local cost = Construction.COSTS[tool.cost]
            gg.add(plan, "Blueprint", { layer = "building", prefab = tool.prefabs[turn], need = cost.count, work = cost.work })
            gg.add(plan, "Stock", { kind = cost.kind, count = 0 })
            entity[Builder.placed] += 1
        end
        ghost = tool.ghosts[turn]
        show_building(ghost, at, if fit then FITS else MISFITS)
    end
    if ghost == nil then
        show_building(nil, at, HIDDEN)
    end
    -- A drag's run is planned or comes down as its button is released.
    if dragging == BUILD and gg.action.released("Dig") ~= nil then
        plan_run(entity, tool, standing, planned, column, row)
        entity[Builder.dragging] = 0
    elseif dragging == TAKE and gg.action.released("Place") ~= nil then
        take_down(entity, standing, planned, column, row)
        entity[Builder.dragging] = 0
    end
end

return Builder
