-- What building takes in `scenes/building.ron`, which the builder (`builder.luau`), blueprints
-- (`blueprint.luau`) and piles (`pile.luau`) share: kinds of item and job, what each wall, door,
-- floor and building costs and takes to build, and piling items on a tile.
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

-- Piles what `cost` names, if anything, on the tile at `column`, `row` of `ground`: what's taken
-- down or replaced comes back as its materials.
function Construction.refund(ground, column, row, cost)
    if cost then
        Construction.put(ground, column, row, cost.kind, cost.count)
    end
end

return Construction
