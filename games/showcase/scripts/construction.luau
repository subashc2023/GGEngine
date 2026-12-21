-- What building takes in `scenes/building.ron`, which the builder (`builder.luau`), blueprints
-- (`blueprint.luau`) and piles (`pile.luau`) share: kinds of item and job, what each wall, door,
-- floor and building costs and takes to build, and piling items on a tile.
local Parent = gg.component("Parent")
local PathGrid = gg.component("PathGrid")
local Transform = gg.component("Transform")
local Stock = gg.component("Stock")

local Construction = {}

-- Kinds of item, and of job: colonists haul and build.
Construction.STONE, Construction.WOOD = 1, 2
Construction.HAUL, Construction.BUILD = 0, 1

-- The most items a colonist carries at once.
Construction.CARRY = 6

-- Each kind of item's name, and the prefab its pile is drawn by.
Construction.MATERIALS = {
    [Construction.STONE] = { name = "stone", look = "prefabs/stone_pile.prefab" },
    [Construction.WOOD] = { name = "wood", look = "prefabs/wood_pile.prefab" },
}

-- What each costs, by a tile's or floor's character or a building's name: a kind of item, how
-- many, and the ticks a colonist takes to build it.
Construction.COSTS = {
    ["#"] = { kind = Construction.STONE, count = 2, work = 90 },
    D = { kind = Construction.WOOD, count = 2, work = 120 },
    E = { kind = Construction.WOOD, count = 2, work = 120 },
    p = { kind = Construction.WOOD, count = 1, work = 45 },
    ["="] = { kind = Construction.STONE, count = 1, work = 45 },
    Bed = { kind = Construction.WOOD, count = 4, work = 180 },
    Furnace = { kind = Construction.STONE, count = 6, work = 240 },
    Storehouse = { kind = Construction.WOOD, count = 8, work = 300 },
}

-- Says what `cost` is, as "2 stone".
function Construction.named(cost)
    return `{cost.count} {Construction.MATERIALS[cost.kind].name}`
end

-- Whether `entity` is a pile: a stock lying on the ground, not a blueprint's.
function Construction.is_pile(entity)
    return gg.has(entity, "Stock") and not gg.has(entity, "Blueprint")
end

-- Puts `count` items of `kind` on the tile at `column`, `row` of `ground`: onto the pile of that
-- kind there, else as a new pile. Returns the pile, or nil for none.
function Construction.put(ground, column, row, kind, count)
    if count <= 0 then
        return nil
    end
    for _, pile in gg.each("Stock") do
        local x, y = gg.tile_at(pile[Transform.translation])
        if x == column and y == row and pile[Stock.kind] == kind and Construction.is_pile(pile) then
            pile[Stock.count] += count
            return pile
        end
    end
    local at = gg.tile_middle(column, row)
    return gg.spawn({
        Stock = { kind = kind, count = count },
        Transform = { translation = at },
    }, { parent = ground })
end

local CARDINAL = { { 1, 0 }, { -1, 0 }, { 0, 1 }, { 0, -1 } }

-- Whether `at` lies in an enclosed room whose roof no `Peeks` entity lifts, matching `RoomRoof`.
function Construction.room_hidden(at)
    local room, _, roofed = gg.room_at(at)
    if room == nil or not roofed then
        return false
    end
    local ground = gg.find("Ground")
    if ground == nil or not gg.has(ground, "TileWorld") or not gg.has(ground, "PathGrid") then
        return false
    end
    local doors = ground[PathGrid.doors]
    for _, peeker in gg.each("Peeks") do
        if
            gg.has(peeker, "Transform")
            and gg.has(peeker, "Stands")
            and gg.has(peeker, "Sprite")
            and gg.has(peeker, "Parent")
            and peeker[Parent["0"]] == ground
        then
            local who = peeker[Transform.translation]
            if gg.room_at(who) == room then
                return false
            end
            local tile = gg.tile(who)
            if tile ~= nil and tile ~= "" and string.find(doors, tile, 1, true) ~= nil then
                local column, row = gg.tile_at(who)
                if column ~= nil then
                    for _, step in CARDINAL do
                        if gg.room_at(gg.tile_middle(column + step[1], row + step[2])) == room then
                            return false
                        end
                    end
                end
            end
        end
    end
    return true
end

-- Piles what `cost` names, if anything, on the tile at `column`, `row` of `ground`: what's taken
-- down or replaced comes back as its materials.
function Construction.refund(ground, column, row, cost)
    if cost then
        Construction.put(ground, column, row, cost.kind, cost.count)
    end
end

return Construction
