-- The heroes' helpers for what lies about a floor: which hero is near, a player's hero, and the
-- camera that follows a hero. Each player has a hero, as `Owner.player` says: player 0's is the
-- floor's, and player 1's joins in a session (`hero.luau`).
local Transform = gg.component("Transform")
local Owner = gg.component("Owner")
local Follow = gg.component("CameraFollow")
local Shake = gg.component("CameraShake")

local function flat(a, b)
    local d = a - b
    return vector.magnitude(vector.create(d.x, d.y, 0))
end

local Things = {}

-- Whether `hero` is up, not downed (`downed.luau`).
function Things.up(hero)
    return not gg.has(hero, "Downed")
end

-- The nearest hero to `entity` that's up, and its distance, flat; nil and huge without one.
function Things.hero_near(entity)
    local at = entity[Transform.translation]
    local nearest, distance = nil, math.huge
    for _, hero in gg.each("Hero") do
        if Things.up(hero) then
            local d = flat(hero[Transform.translation], at)
            if d < distance then
                nearest, distance = hero, d
            end
        end
    end
    return nearest, distance
end

-- Whether any hero is up.
function Things.any_up()
    for _, hero in gg.each("Hero") do
        if Things.up(hero) then
            return true
        end
    end
    return false
end

-- The player whose hero `hero` is.
function Things.player_of(hero)
    return if gg.has(hero, "Owner") then hero[Owner.player] else 0
end

-- Player `player`'s hero, or nil.
function Things.hero_of(player)
    for _, hero in gg.each("Hero") do
        if Things.player_of(hero) == player then
            return hero
        end
    end
    return nil
end

-- The camera that follows `hero`, or nil.
function Things.camera_of(hero)
    for _, camera in gg.each("CameraFollow") do
        if camera[Follow.target] == hero then
            return camera
        end
    end
    return nil
end

-- Shakes the view of the camera that follows `hero` by `trauma`, at least.
function Things.shake(hero, trauma)
    local camera = Things.camera_of(hero)
    if camera and gg.has(camera, "CameraShake") then
        camera[Shake.trauma] = math.max(camera[Shake.trauma], trauma)
    end
end

return Things
