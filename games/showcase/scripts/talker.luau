-- The hero of talk.ron: walks by the `Walk` action at `speed` units a second, and talks to the
-- `Townsfolk` within `reach` by `Talk` (E, Enter, a pad's West) or `Jump` (Space, a pad's South).
--
-- What each says is in conversations.luau, by the speaker's `Name`. While talking, the hero
-- stands, and `ui/dialogue.ui` shows the line typed out at `rate` characters a second. A press
-- shows the line whole, then goes on. A line with choices shows them once it's whole, and the UI
-- focuses one. A choice's press goes to the line its key names.
--
-- The conversation is fields, so a snapshot, a replay and a reload keep it: whom the hero talks
-- to, the line's name, how much of it shows, and whether its choices are open. The hero's gold,
-- potions, sword and gifts are what the lines' `run` functions spend and give.
local Conversations = require("./conversations")
local Character = gg.component("CharacterController2D")
local Name = gg.component("Name")
local Transform = gg.component("Transform")

local UI = "dialogue"

local Talker = gg.declare("Talker", {
    speed = 5,
    reach = 2.2,
    rate = 40,
    with = gg.entity,
    line = "",
    shown = 0,
    choosing = false,
    gold = 30,
    potions = 0,
    sword = false,
    gifts = 0,
})

-- Whether the player pressed to talk or go on since the last tick.
local function pressed()
    return gg.action.pressed("Talk") ~= nil or gg.action.pressed("Jump") ~= nil
end

-- The townsperson nearest the hero within its reach that has a conversation, and its name.
local function nearest(hero)
    local at = hero[Transform.translation]
    local found, called, best = nil, nil, hero[Talker.reach]
    for _, person in gg.each("Townsfolk") do
        local apart = person[Transform.translation] - at
        local distance = vector.magnitude(vector.create(apart.x, apart.y, 0))
        local name = person[Name["0"]]
        if distance <= best and Conversations[name] ~= nil then
            found, called, best = person, name, distance
        end
    end
    return found, called
end

-- What `line` says to `hero` now.
local function said(hero, line)
    if type(line.text) == "function" then
        return line.text(hero, Talker)
    end
    return line.text
end

-- Opens line `name` of `conversation`, running its `run`, which may send it to another line. `end`
-- or nil ends the conversation.
local function open(hero, conversation, name)
    if name == "end" then
        name = nil
    end
    while name ~= nil do
        local line = conversation[name]
        if line == nil then
            error(`{conversation.who} has no line "{name}"`)
        end
        local instead = if line.run then line.run(hero, Talker) else nil
        if instead == nil then
            break
        end
        name = instead
    end
    hero[Talker.line] = name or ""
    if name == nil then
        hero[Talker.with] = nil
    end
    hero[Talker.shown] = 0
    hero[Talker.choosing] = false
end

local function show_purse(hero)
    gg.ui.set(UI, "gold", hero[Talker.gold])
    gg.ui.set(UI, "potions", hero[Talker.potions])
    gg.ui.set(UI, "sword", hero[Talker.sword])
end

-- Walks, and offers to talk to whoever is near. A press starts their conversation, shown from the
-- next tick, so the press doesn't also skip its first line.
local function wander(hero)
    local walk = gg.action.axis2("Walk")
    -- What stands nearer the bottom of the view is in front: the scene's props have the same z for their y.
    local at = hero[Transform.translation]
    hero[Transform.translation] = vector.create(at.x, at.y, 0.2 - 0.01 * at.y)
    hero[Character.velocity] = vector.create(walk.x, walk.y, 0) * hero[Talker.speed]
    gg.ui.set(UI, "speaker", "")
    local near, name = nearest(hero)
    gg.ui.set(UI, "near", if near ~= nil then Conversations[name].who else "")
    if near ~= nil and pressed() then
        hero[Talker.with] = near
        open(hero, Conversations[name], "start")
    end
end

function Talker.tick(hero, dt)
    show_purse(hero)
    local with = hero[Talker.with]
    local conversation = if with ~= nil and gg.alive(with)
        then Conversations[with[Name["0"]]]
        else nil
    if conversation == nil or hero[Talker.line] == "" then
        hero[Talker.with] = nil
        wander(hero)
        return
    end
    hero[Character.velocity] = vector.create(0, 0, 0)
    local line = conversation[hero[Talker.line]]
    local text = said(hero, line)
    local length = utf8.len(text)
    local choices = line.choices
    if hero[Talker.choosing] then
        local chosen = gg.ui.pressed_item(UI, "choice")
        for _, choice in choices do
            if choice.key == chosen then
                open(hero, conversation, chosen)
                return
            end
        end
    else
        local shown = hero[Talker.shown]
        if pressed() then
            if shown < length then
                shown = length
            elseif choices == nil then
                open(hero, conversation, line.next)
                return
            end
        else
            shown = math.min(length, shown + hero[Talker.rate] * dt)
        end
        hero[Talker.shown] = shown
        hero[Talker.choosing] = shown >= length and choices ~= nil
    end
    local choosing = hero[Talker.choosing]
    local shown = hero[Talker.shown]
    gg.ui.set(UI, "speaker", conversation.who)
    gg.ui.set(UI, "line", text)
    gg.ui.set(UI, "shown", shown)
    gg.ui.set(UI, "more", shown >= length and not choosing)
    gg.ui.set(UI, "choosing", choosing)
    if choosing then
        gg.ui.list(UI, "choices", choices)
    end
end

return Talker
