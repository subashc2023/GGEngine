-- A backdrop's layer that repeats: things of `gg.flat`, each drawn round its own foot and then put along it.
--
-- `gg.flat` draws within 4 metres of the middle, so a layer is made of things narrower than 8.
local flat = gg.flat
local strip = {}

strip.WIDE = 24 * 70 -- pixels, after which every layer repeats

-- A layer. `layer.put(x, z, draw)` lays what `draw(art)` draws with its foot there, over what's laid
-- already. What reaches past a side is drawn on the other side too.
function strip.layer()
    local layer = { parts = {} }
    local deep = 0
    function layer.put(x: number, z: number, draw, reach: number?)
        local art = flat.art()
        draw(art)
        for _, round in { 0, -strip.WIDE, strip.WIDE } do
            if round == 0 or math.abs(x + round) < strip.WIDE / 2 + (reach or 280) then
                for _, part in art.parts do
                    table.insert(layer.parts, part:moved({ (x + round) / 70, -deep, z / 70 }))
                end
            end
        end
        deep += (#art.parts + 1) * 0.04
        return layer
    end
    return layer
end

-- An outline from `{x, z}` places over the ground at z = `foot`, its first and last carried down to it.
function strip.over(foot: number, places)
    local all = { { places[1][1], foot } }
    for _, place in places do table.insert(all, place) end
    table.insert(all, { places[#places][1], foot })
    return flat.outline(all)
end

return strip
