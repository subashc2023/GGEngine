-- The hero of talk.ron: walks by the `Walk` action at `speed` units a second, and talks to the
-- `Townsfolk` within `reach` by `Talk` (E, Enter, a pad's West) or `Jump` (Space, a pad's South).
--
-- What each says is in conversations.luau, by the speaker's `Name`. While talking, the hero
-- stands, and `ui/dialogue.ui` shows the line typed out at `rate` characters a second. A press
-- shows the line whole, then goes on. A line with choices shows them once it's whole, the first
-- focused, and a choice's press goes where it says.
--
-- The conversation is fields, so a snapshot, a replay and a reload keep it: whom the hero talks
-- to, the line's name, how much of it shows, and whether its choices are open. The hero's gold,
-- potions, sword and gifts are what the lines' `run` functions spend and give.
local Conversations = require("./conversations")
local Character = gg.component("CharacterController2D")
local Name = gg.component("Name")
local Transform = gg.component("Transform")

local UI = "dialogue"
local CHOICES = { "choice1", "choice2", "choice3", "choice4" }

-- What the prompt says near each speaker, made once.
local PROMPTS = {}
for name, conversation in Conversations do
    PROMPTS[name] = `E · SPACE   TALK TO {conversation.who}`
end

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

-- Opens line `name` of `conversation`, running its `run`, which may send it to another line. A
-- nil name ends the conversation.
local function open(hero, conversation, name)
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
    gg.ui.set_text(UI, "gold", tostring(hero[Talker.gold]))
    local potions = hero[Talker.potions]
    local bag = if potions == 1 then "1 POTION" else `{potions} POTIONS`
    if hero[Talker.sword] then
        bag = `{bag} · A SWORD`
    end
    gg.ui.set_text(UI, "bag", bag)
end

-- Walks, and offers to talk to whoever is near. A press starts their conversation, shown from the
-- next tick, so the press doesn't also skip its first line.
local function wander(hero)
    local walk = gg.action.axis2("Walk")
    hero[Character.velocity] = vector.create(walk.x, walk.y, 0) * hero[Talker.speed]
    gg.ui.set_visible(UI, "box", false)
    local near, name = nearest(hero)
    gg.ui.set_visible(UI, "prompt", near ~= nil)
    if near == nil then
        return
    end
    gg.ui.set_text(UI, "prompt_text", PROMPTS[name])
    if pressed() then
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
    gg.ui.set_visible(UI, "prompt", false)
    local line = conversation[hero[Talker.line]]
    local text = said(hero, line)
    local length = utf8.len(text)
    local choices = line.choices
    if hero[Talker.choosing] then
        for i, choice in choices do
            if gg.ui.pressed(UI, CHOICES[i]) then
                open(hero, conversation, choice.go)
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
        if shown >= length and choices ~= nil then
            hero[Talker.choosing] = true
            gg.ui.set_focus(UI, CHOICES[1])
        end
    end
    local choosing = hero[Talker.choosing]
    local shown = hero[Talker.shown]
    gg.ui.set_visible(UI, "box", true)
    gg.ui.set_text(UI, "speaker", conversation.who)
    gg.ui.set_text(UI, "line", text)
    gg.ui.set_reveal(UI, "line", shown)
    gg.ui.set_visible(UI, "more", not choosing and shown >= length)
    gg.ui.set_visible(UI, "choices", choosing)
    for i, node in CHOICES do
        local choice = if choosing then choices[i] else nil
        gg.ui.set_visible(UI, node, choice ~= nil)
        if choice ~= nil then
            gg.ui.set_text(UI, node, choice[1])
        end
    end
end

return Talker
