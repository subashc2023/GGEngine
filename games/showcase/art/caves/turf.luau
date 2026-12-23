-- The surface, `way` of 3: dirt under a thick cap of grass whose round tongues hang over it, with a tuft on one,
-- a flower on another and nothing on the last.
local kit = require("./kit")
local K = kit.K
local TONGUES = { { -0.37, 0.05 }, { -0.12, 0.13 }, { 0.14, 0.04 }, { 0.37, 0.1 } }
return function(way: number)
    return gg.ledge(kit.edge, function(ground)
        local function cap(by, deep)
            local made = ground:grown(by):meet(gg.top(deep, 0))
            for _, at in TONGUES do
                made = made + gg.capsule({ 0, 0, -0.13 }, { 0, 0, 0.08 - deep - at[2] }, 0.1 + by * 0.4):scaled({ 1, 0.35, 1 }, { 0, 0, 0 }):moved{ 0, 0.04 - by, 0 }:strewn{ at = { { at[1], 0 } }, on = "rim", turned = false, inset = 0.03 }
            end
            return made
        end
        -- The dirt goes down to where the dirt's own tiles start.
        local earth = ground:meet(gg.top(0.56, 0)):paint("#9c6b44"):spot(gg.inside(0.08), "#c8996a", 0.05)
        local shade = cap(0.03, 0.24):paint("#a8774c")
        local grass = cap(0.055, 0.17):paint("#7dbb58"):facing({ 0, 0, 1 }, "#9ad572", 0.3, 0.9)
        local blade = K.facets(4, { 0, 0, -0.04 }, 0.055, 0.006, 0.3)
        local tuft = blade + blade:scaled(0.8, { 0, 0, 0 }):turned("y", -30):moved{ -0.06, 0, 0 } + blade:scaled(0.7, { 0, 0, 0 }):turned("y", 32):moved{ 0.07, 0, 0 }
        local parts = { earth, shade, grass }
        if way == 1 then
            table.insert(parts, tuft:paint("#92cc69"):strewn{ at = { { -0.18, 0 } }, on = "top", turned = false })
        elseif way == 2 then
            local bloom = gg.sphere({ 0, 0, 0.2 }, 0.05):paint("#ffc044") + gg.sphere({ 0, 0, 0.2 }, 0.045):scaled({ 1, 0.6, 1 }, { 0, 0, 0.2 }):moved{ 0.07, 0.01, 0 }:around(5, "y", { 0, 0, 0.2 }):paint("#fdfdfe")
            table.insert(parts, (K.facets(4, { 0, 0, -0.04 }, 0.02, 0.016, 0.2):paint("#69a84a") + bloom):strewn{ at = { { 0.2, 0 } }, on = "top", turned = false })
        end
        return parts
    end)
end
