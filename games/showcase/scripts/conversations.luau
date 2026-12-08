-- What the townsfolk of talk.ron say: a conversation for each, by the speaker's `Name`.
--
-- A conversation is its lines by name, and starts at `start`. `who` is who speaks, unless a line
-- names its own. A line:
--
-- - `text`: what it says, a string, or a function of the hero and `Talker`'s handles giving one.
-- - `next`: the line after it, or nil to end the conversation.
-- - `choices`: in place of `next`, up to four items of `ui/dialogue.ui`'s `choices`. Each goes to
--   the line that its `key` names, and `end` ends the conversation.
-- - `run`: a function of the hero and `Talker`'s handles, run as the line opens. It may return
--   another line's name to show that one instead, as a shop does for a purse too light.

-- A purchase of `price` gold: takes the gold, or returns the line for a purse too light.
local function buy(hero, Talker, price)
    if hero[Talker.gold] < price then
        return "poor"
    end
    hero[Talker.gold] -= price
    return nil
end

return {
    Mira = {
        who = "Mira",
        start = {
            text = "Welcome to my stall, traveller! Everything here came in on this morning's cart, fresh from the coast.",
            next = "menu",
        },
        menu = {
            text = function(hero, Talker)
                return `What'll it be? You've {hero[Talker.gold]} gold to spend.`
            end,
            choices = {
                { key = "potion", label = "A potion, 10 gold" },
                { key = "sword", label = "A sword, 25 gold" },
                { key = "sell", label = "Sell a potion back, 6 gold" },
                { key = "bye", label = "Nothing today" },
            },
        },
        potion = {
            run = function(hero, Talker)
                local poor = buy(hero, Talker, 10)
                if poor == nil then
                    hero[Talker.potions] += 1
                end
                return poor
            end,
            text = "One potion, still fizzing. Don't drink it all at once.",
            next = "menu",
        },
        sword = {
            run = function(hero, Talker)
                if hero[Talker.sword] then
                    return "have_sword"
                end
                local poor = buy(hero, Talker, 25)
                if poor == nil then
                    hero[Talker.sword] = true
                end
                return poor
            end,
            text = "A fine blade. Keep the sharp end pointed away from yourself, and from me.",
            next = "menu",
        },
        have_sword = {
            text = "You already carry my only sword. One is plenty for anybody.",
            next = "menu",
        },
        sell = {
            run = function(hero, Talker)
                if hero[Talker.potions] == 0 then
                    return "nothing_to_sell"
                end
                hero[Talker.potions] -= 1
                hero[Talker.gold] += 6
                return nil
            end,
            text = "Six gold for it. A pleasure doing business.",
            next = "menu",
        },
        nothing_to_sell = {
            text = "You've no potions to sell me, friend!",
            next = "menu",
        },
        poor = {
            text = "Ah... you're a few coins short. Come back when your purse is heavier.",
            next = "menu",
        },
        bye = {
            text = "Safe travels! And tell your friends about Mira's.",
        },
    },

    Oak = {
        who = "Elder Oak",
        start = {
            text = "Ah, a new face. Few come through the old town since the mines went quiet, and fewer still stop to talk to an old man.",
            next = "slimes",
        },
        slimes = {
            text = "They say the deep tunnels are full of slimes now. Nasty things, but slow. A quick pair of feet will see you past them.",
            next = "ask",
        },
        ask = {
            text = "Tell me, what brings you here?",
            choices = {
                { key = "adventure", label = "Adventure!" },
                { key = "trade", label = "Trade." },
                { key = "lost", label = "I'm lost." },
            },
        },
        adventure = {
            text = "Then see Mira at her stall. No hero goes far without a potion or two.",
        },
        trade = {
            text = "Mira's your woman. Sharp as her swords, and twice as fair.",
        },
        lost = {
            run = function(hero, Talker)
                if hero[Talker.gifts] > 0 then
                    return "lost_again"
                end
                hero[Talker.gifts] += 1
                hero[Talker.gold] += 5
                return nil
            end,
            text = "Lost? Then you've found the old town, and that's a start. Here, five gold for the road.",
        },
        lost_again = {
            text = "Still lost? I'm afraid my purse is lighter than my advice.",
        },
    },

    Pip = {
        who = "Pip",
        start = {
            text = "Mrrp.",
            next = "pet",
        },
        pet = {
            text = "Pip looks at you, then at your hand.",
            choices = {
                { key = "purr", label = "Pet Pip" },
                { key = "end", label = "Leave Pip be" },
            },
        },
        purr = {
            text = "Prrrrrrrrrrrrrrrrr.",
        },
    },
}
