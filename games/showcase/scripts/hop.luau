-- A hopper: runs its character, a CharacterController2D's, across by the `Walk` action at `speed`
-- units a second, and jumps at `jump_speed` as `Jump` is pressed on the ground. A jump let go of
-- while rising keeps `cut` of its speed up, so a tap hops lower than a hold. `Jump` pressed with
-- `Walk` held down drops through the one-way ledge it stands on.
local Character = gg.component("CharacterController2D")

local Hop = gg.declare("Hop", {
    speed = 6,
    jump_speed = 11,
    cut = 0.5,
})

function Hop.tick(entity)
    local walk = gg.action.axis2("Walk")
    local velocity = entity[Character.velocity]
    local up = velocity.y
    if gg.action.pressed("Jump") ~= nil then
        if walk.y < -0.5 then
            entity[Character.drop_through] = true
        elseif entity[Character.grounded] then
            up = entity[Hop.jump_speed]
        end
    end
    if gg.action.released("Jump") ~= nil and up > 0 then
        up *= entity[Hop.cut]
    end
    entity[Character.velocity] = vector.create(walk.x * entity[Hop.speed], up, 0)
end

return Hop
