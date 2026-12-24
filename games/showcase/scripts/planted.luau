-- Keeps a character's picture on a slope. A character stands on a slope by its box's corner, so its feet
-- hang in the air. This goes on the child that draws it, and lowers that until its middle meets the
-- `TileMap`'s ground. What stands on something over the ground, such as a lift that came down, stays there.
--
-- - `feet` is where the character's box ends and `stands` where the child is on level ground, both in the
--   character's space. `most` is how far the child goes down.
-- - `slopes` names the tiles that slope, three characters each: the tile's own, then how high its ground is
--   at its left side and at its right, in tenths of a tile, `x` for all ten. `a0xgx5` is a tile `a` that
--   rises whole and a `g` that falls by half.
local Transform = gg.component("Transform")
local Character = gg.component("CharacterController2D")
local Box = gg.component("BoxCollider2D")

local Planted = gg.declare("Planted", { stands = 0, feet = 0, slopes = "", most = 0.5, body = gg.entity })

-- Reads a height's character.
local function height(slopes: string, at: number): number
    local tenths = string.byte(slopes, at)
    return if tenths == 120 then 1 else (tenths - 48) / 10
end

-- How far under its feet a character finds the ground it stands on.
local REACH = 0.05

-- How high the ground is under `x`, looking down from `y`, or nil where there's none within a tile.
local function ground(slopes: string, x: number, y: number): number?
    for down = 0, 1 do
        local tile = gg.tile(vector.create(x, y - down, 0))
        if tile ~= nil and tile ~= " " then
            local foot = math.floor(y - down)
            local at = string.find(slopes, tile, 1, true)
            if at == nil then return foot + 1 end
            local left, right = height(slopes, at + 1), height(slopes, at + 2)
            return foot + left + (right - left) * (x - math.floor(x))
        end
    end
    return nil
end

function Planted.tick(entity)
    local body = entity[Planted.body]
    if not gg.alive(body) then return end
    local at = body[Transform.translation]
    local stands, most = entity[Planted.stands], entity[Planted.most]
    local drop = 0
    if body[Character.grounded] then
        local feet, slopes = at.y + entity[Planted.feet], entity[Planted.slopes]
        local half = body[Box.size].x / 2
        local function under(x: number): number
            local top = ground(slopes, x, feet - 0.001)
            return if top ~= nil then feet - top else math.huge
        end
        local middle = under(at.x)
        local stands_on_it = math.min(middle, under(at.x - half), under(at.x + half)) < REACH
        if stands_on_it and middle < most then drop = math.max(middle, 0) end
    end
    -- Eased, so that it doesn't jump at a slope's foot.
    local place = entity[Transform.translation]
    local y = place.y + (stands - drop - place.y) * 0.5
    entity[Transform.translation] = vector.create(place.x, y, place.z)
end

return Planted
