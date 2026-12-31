# Luau scripting reference

Everything Luau scripts and mods can use. The design is in
[ARCHITECTURE.md](../ARCHITECTURE.md#game-code). The Rust side, `Scripts` and `Mods`, is in
[luau/](../crates/gg-engine/src/luau/mod.rs).

The unit test `luau::reference` checks this file against the code. It fails when:

- a `gg` function or a script's diagnostic code has no entry here;
- this file names a `gg` function that doesn't exist.

Write a function as `gg.<name>` and a code as `` `script.bad` ``.

A `.model` file is Luau too, with a `gg` of its own that makes shapes, bodies and the kits of seven styles, and reaches no world. The
[gg-model skill](../.agents/skills/gg-model/SKILL.md) is its reference, and the [gg-art skill](../.agents/skills/gg-art/SKILL.md) lists the styles.

## A script

A script is a `.luau` file that declares one component type and returns it. Adding that component
to an entity (in a scene's RON, by `gg.add`, in a prefab) runs the script's `tick` for it.

A game's layer loads its scripts in Rust. `Scripts::load_folder` loads every script in a folder,
usually `scripts/`, and a development build loads a script added there as it's saved. So a new
script needs no Rust. `Scripts::load` loads one file.

```lua
local Shard = gg.component("Shard")                    -- a Rust component's field handles
local Spin = gg.declare("Spin", { speed = 1.5 })       -- this script's component

function Spin.tick(entity, dt)
    entity[Shard.angle] = (entity[Shard.angle] + entity[Spin.speed] * dt) % (2 * math.pi)
end

return Spin
```

Lifecycle, in order:

1. **Compile.** The compiler refuses these:

   | Refused | Code |
   | :- | :- |
   | `--!optimize` and `--!native` | `script.header` |
   | text that doesn't compile | `script.bad` |
   | a function that assigns a local of the chunk | `script.state` |

   `@native` function attributes compile, but the engine ignores them so scripts always compile at
   its fixed optimization level.

2. **Chunk.** The file's top level runs at load, at each reload, and when a lockstep joiner or a
   run restored from a snapshot loads it.
   - It must call `gg.declare` once and return the result, else `script.bad`.
   - It may read, and call `gg.component`, `gg.declare`, `gg.quat`, `gg.srgb`, `gg.hex` and
     `require` ([Modules](#modules)).
   - `gg.component` finds types already registered, plus types sibling scripts declare in the same
     `Scripts::load_folder` or `Scripts::load_files` batch. Register Rust component types before
     loading a script that names them, else `script.bad`.
   - The chunk runs again where its changes are already made. So these fail in it with
     `script.loading`, refusing the script: `gg.spawn`, `gg.despawn`, `gg.send`, `gg.add`,
     `gg.remove`, `gg.teleport`, `gg.tween`, `gg.play`, `gg.set_param`, `gg.play_sound`, `gg.rumble`,
     `gg.change_scene`, `gg.open_level` and the calls beside it, `gg.set_time_scale`,
     `gg.time_scale`, `gg.ui`'s and `gg.action`'s calls, `math.random`, `gg.clock`,
     `gg.set_clock`, `gg.strike`, the factory and colony calls that change the world, and field
     writes.
   - Once the chunk has run, every table it keeps is frozen, globals included.
   - A chunk is refused (`script.state`) if what it keeps holds any of these. It keeps its
     globals, its tables and the locals its functions use.
     - a coroutine or a buffer;
     - a `string.gmatch` iterator;
     - a function that assigns a local it holds, or makes a function that does, such as a counter
       a function made: `local next_id = counter()`.
   - A function may assign a local that lives only for one call. So a tick may make a counter and
     use it, and the chunk may keep `counter` itself.
   - The check errs toward refusing. A kept function that assigns a local it holds is refused even
     if it assigns before it reads, as scratch. Give it a local of its own instead.
   - Keep state in components' fields.
3. **Hooks.** A script assigns its hooks to its component's table. Each is optional, and anything
   but a function is `script.bad`.

   | Hook | Runs |
   | :- | :- |
   | `tick(entity, dt)` | Once per entity with the component each tick. `dt` is the fixed step, 1/64 s. |
   | `added(entity)` | Once per entity, as the script first comes to it, just before that entity's first `tick`. |
   | `removed(entity, last)` | Once per entity the script came to, after the component leaves it, at the script's next pass. |
   | `received(entity, name, event)` | Once per event sent to an entity with the component, in the tick after the send ([Events](#events)). |
   | `crafted(entity)`, `arrived(entity, kind)`, `job_done(entity, worker)` | Once per craft finished, item arrived or job done on an entity with the component, in the tick after ([Factories and colonies](#factories-and-colonies)). |

   - A script's pass runs each tick, before physics; the layer's tick chooses where. Scripts run in
     their components' name order.
   - A pass runs `removed` first, for each component that left since the last pass, in the order
     they left. Then `received`, for each event in the order sent, then `crafted`, `arrived` and
     `job_done`, for each in the order it happened, each with `added` first if the script hasn't
     come to its entity. Then it comes to each entity with the component, ordered as a query lists
     them: `added` if it hasn't before, then `tick`.
   - Each pass runs over the entities listed as it starts. It skips any entity despawned or without
     the component by its turn.
   - An entity a script spawns or gives a component gets that component's `added` and `tick` from
     the next pass.
   - A component leaves as its entity is despawned or deleted, a parent's despawn included, or as
     the component is removed. Rust code, scripts and edits all count. A world cleared, as a scene
     change clears it, runs no `removed`.
   - A component given and taken before its script came to it gets neither `added` nor `removed`.
   - In `removed`, `entity` is despawned unless only the component was removed (`gg.alive` says
     which). `last` holds the component's fields as they were, by the script's handles
     (`last[Enemy.worth]`), and `last.position`, where the entity was in the world. A field a
     reload has since dropped or changed in kind isn't there.
   - The world keeps which entities each script came to, and what left, so snapshots, rollback
     and lockstep joiners keep them. A reload that adds `added` doesn't run it for entities the
     script already came to.
   - A failing hook warns `script.error` once per script until the script reloads. Other calls
     still run.

   ```lua
   function Enemy.removed(entity, last)
       gg.spawn({ Transform = { translation = last.position }, Coin = { worth = last[Enemy.worth] } })
   end
   ```

4. **Reload** (development builds, on save, between ticks). The chunk runs again.
   - The component's name can't change (`script.renamed`).
   - Fields migrate by name:
     - a kept field keeps its value;
     - a new field takes its default;
     - a dropped field goes;
     - a field whose kind changed takes its default and warns `script.field_reset`.
   - A failed reload leaves the script as it was.
   - A restart from a snapshot loads each script from its file. If the file, or a module it
     requires, fails, the script and its modules load as the snapshot held them, with a warning
     of the failure's code. So does a script whose file now returns nothing, because the file may
     be read as it's written. If its old text fails too, that file loads as a module. The game then
     reads the files again, so a fixed file reloads as it would on save.
   - Files saved together load in the order they need each other: a module before what requires it,
     and a script before one that names its component. New files that need each other load once the
     game starts again.
   - A save refused for what another file lacked is tried again as that file is saved.
   - A script added to a loaded folder loads the same way, between ticks. One that fails loads at
     its next save. A script taken out runs on until the game starts again.
   - So a changed default reaches only components made after the reload. A number to tune as the
     game runs goes in a local of the chunk, which every entity's tick reads, or in a module that
     scripts share.

## Modules

A module is a `.luau` file whose chunk returns what scripts share, such as numbers to tune or
functions, and declares no component. `require` returns it.

```lua
-- scripts/tuning.luau
return {
    speed = 4,
    near = function(a, b) return vector.magnitude(a - b) < 2 end,
}
```

```lua
-- scripts/critter.luau
local Tuning = require("./tuning")
local Critter = gg.declare("Critter", { speed = Tuning.speed })
```

- **Paths.** `require` takes a string literal: a path from the requiring file's folder, starting
  `./` or `../`. `.luau` may be left off. A module not there is `script.no_module`.
- **Where modules load from.** A script loads the modules it requires, and those they require,
  before its chunk runs. A folder of scripts may hold modules too: `Scripts::load_folder` loads a
  file that declares no component as a module. It becomes a script at a save that declares one,
  unless a script or another module requires it. A script there becomes a module at a save that
  declares no component and returns something. Entities keep the component it had, without its
  hooks.
- **The chunk.** A module's chunk runs like a script's, with the same refusals, once a VM until its
  text changes.
  - Calling `gg.declare` is `script.bad`.
  - What it returns, and its globals, freeze once it has run.
  - Modules that require each other are `script.module_cycle`.
  - `require` runs only in a chunk: a hook that calls it fails.
- **Reload** (development builds, on save, between ticks). Each script that requires the module,
  directly or through other modules, reloads with it from the next tick.
  - The module runs alone first. If it fails, the module and its scripts run as they did.
- Mods go without `require`.

## Types

| In Luau | Is |
| :- | :- |
| entity | Light userdata of the entity's 64 bits. It is compared, and used as a table key, by those bits. `tostring` gives `entity <ID>`. Its metatable is frozen. `gg.entity` is "no entity". |
| field handle | Light userdata, one per field, in a `gg.component` or `gg.declare` table. It is only a key of `entity[...]`. It is not an entity: `reflect.wrong_kind` where one is expected. |
| number | Every number field, integers too, as an `f64`. An integer past 2^53 loses its low bits. |
| boolean, nil | Bool fields. nil is an absent `Option<Entity>`, `Option<Vec3>` (a nav agent's destination) or `Option<f32>` (a light's range). |
| vector | Luau's native four-wide `vector`, made by `vector.create(x, y, z, w)`, w optional. A `Vec2` reads as `(x, y, 0, 0)` and writes from `x`, `y`. A `Vec3` reads as `(x, y, z, 0)`. A `Vec4` reads and writes whole. A `DVec3` position, such as a `Transform`'s `translation`, reads as a `Vec3`, each part rounded to the nearest `f32`. It writes from `x`, `y`, `z` as they are. So positions, the casts' included, step 2 mm at 16 km from the origin and 6 cm at 1,000 km. `vector.angle` is gone. |
| quaternion | A vector `(x, y, z, w)`, as `gg.quat` makes. Identity is `(0, 0, 0, 1)`. |
| string | A `String` field, such as a `Text`'s `text`, and a declared field whose default is a string. Reading one makes a Luau string. |
| enum | An enum field whose variants have no fields, such as a body's kind, as its variant's name: `entity[Body.kind] = "Static"`. A name the enum hasn't is `reflect.no_variant`, naming its variants. |

Scripts can't reach structs, lists and enums whose variants have fields: these fields have no
handle. A component a script makes (`gg.spawn`, `gg.add`) takes their defaults: giving one is
`reflect.wrong_kind`.
Script state is numbers, bools, vectors, entities and strings. A script keeps one of a few states
as a string, by its name.

## Components and fields

| Call | Returns | Does |
| :- | :- | :- |
| `gg.component(name)` | table | Returns a read-only table of type `name`'s field handles, by field name (`Shard.angle`). A tuple struct's fields are named `0`, `1` and so on (`Tint["0"]`). Call it once, in the chunk. An unknown name is `reflect.unknown_type`, naming the types. The player runs a package's scripts without its game, so it lacks the types only the game registers, such as the engine's `Look`: a script takes one of those by `pcall(gg.component, name)`. In a mod, a type the mod may neither read nor write fails with `mod.ungranted`. |
| `gg.declare(name, fields, options?)` | table | Declares this script's component. Call it only in the chunk. `fields` maps name to default, and the default sets the field's kind: a number (`1.5`), a bool (`true`), a vector as a `Vec3` (`vector.create(1, 2, 3)`), a string (`"idle"`), or an entity or none (`gg.entity`). `options` is `{ on = "OtherType" }`, which makes the component ride on that type. Each entity with one gets this component, at its defaults, before the tick, and each without one loses it, running `removed`. Returns the table of its handles (`Spin`), which the script assigns its hooks to. `script.bad` for a default of another kind, a field named after a hook (`tick`, `added`, `removed`, `received`, `crafted`, `arrived` or `job_done`), a non-string name, or a second call. `reflect.name_taken` for a name a Rust type or another script has. A reload keeps the name (`script.renamed`). |

Reading a handle a table lacks, such as a misspelt `Player.nitro`, fails with `reflect.no_field`,
naming the type's fields. So does a field of a kind scripts can't reach, such as a list, which has
no handle. In `gg.declare`'s table, a hook not yet assigned reads as nil.
| `gg.entity` | | Not a function: the entity-valued "none". Use it as a field's default, to clear an optional entity field (like `nil`), or as a cast's `exclude` for none. `gg.alive` says it's dead. `gg.despawn` refuses it (`ecs.no_entity`). |

`entity[handle]` reads that field of that entity, and `entity[handle] = value` writes it. A write
is checked against the field's description first, so a refused write changes nothing:

- `reflect.wrong_kind`: a value of another kind.
- `reflect.out_of_range`: a number outside the field's bounds, or not finite. For an integer field,
  also a non-integer, or a negative number where the field has no sign.
- `reflect.not_normalized`: a quaternion that isn't a unit.
- `reflect.read_only`: the world's own fields (`Parent`, `ModelNode`, `PrefabRoot`, `Fired`).

Reads and writes fail with `ecs.no_entity` for a despawned entity. They fail with
`reflect.missing_component` for an entity without the component. A key that isn't a handle, such
as `entity.speed` in place of `entity[Spin.speed]`, is `script.bad_argument`. Reads and writes
don't allocate, except a string's: a read makes a Luau string, and a write the field's own. A
`Sand` grid's `cells` is written as text, and its read is `reflect.wrong_kind`: `gg.sand` reads a
cell.

## Changing entities

These calls change the world at once, mid-tick, like Rust calls do. They allocate like Rust's do,
so don't call them thousands of times per tick.

- Components go by type name, and fields by name.
- Fields not given take their defaults.

Errors are the engine's, with its codes, naming the entity and the component:

- `script.bad_argument`: an argument of another kind.
- `script.loading`: called in a chunk.
- `reflect.unknown_type`: no such type.
- `reflect.no_field`: no such field.
- `reflect.read_only`: a type the world keeps (`Parent`, `ModelNode`, `PrefabRoot`, `ModelRoot`,
  `Fired`).
- `reflect.wrong_kind`: a value of another kind, or a field of a kind scripts don't reach. A string
  field takes a string, and an enum field a variant's name.
- `reflect.no_variant`: a variant's name the field's enum hasn't.
- `reflect.no_default`: a field with no default that wasn't given.
- `mod.spawns`: a mod's calls spawned past 512 entities in the tick, prefabs' trees and jobs
  included ([the sandbox](#the-sandbox)).

| Call | Returns | Does |
| :- | :- | :- |
| `gg.spawn(components?, options?)` | entity | Spawns an entity. `components` maps type name to a table of fields. A tuple struct's fields are `0`, `1`, and so on; a tuple struct of one field also takes that field's value bare: `{ Name = "Lift", Tint = vector.create(1, 0, 0, 1) }`. `options`: `parent = entity` makes it that entity's last child. `prefab = "id or path"` spawns that prefab's instance with it as the root: the components given replace the prefab's, and `Transform` is the identity if not given. The prefab must be one the game loaded, by Rust's `Context::add_prefab`, its folder's `Context::add_prefabs` or a scene naming it, else `asset.no_prefab`. Any other option is `script.bad_option`. |
| `gg.despawn(entity)` | | Despawns it and its descendants. |
| `gg.add(entity, component, fields?)` | | Gives it a component it doesn't have. If it has one already, `reflect.has_component`. `fields` is a table, or, for a tuple struct of one field, that field's value. |
| `gg.remove(entity, component)` | | Takes the component away. If it has none, `reflect.missing_component`. |
| `gg.teleport(entity, position)` | | Moves it to `position` at once, in its parent's space, as at a door or a respawn. Written to `Transform.translation`, a move draws on its way there for a tick, and a camera that follows it glides over. Teleported, it's drawn there with no blur, and a `CameraFollow` goes along. An entity without a `Transform` is `reflect.missing_component`. |
| `gg.alive(entity)` | boolean | Whether the handle's entity is still in the world. False for `gg.entity` and nil. A handle to a despawned entity stays dead: a later entity in its slot is a different entity. |

```lua
local kid = gg.spawn({ Transform = { translation = p }, Spin = {} }, { parent = entity })
```

## Finding entities

| Call | Returns | Does |
| :- | :- | :- |
| `gg.each(component)` | `{ entity, ... }` | The living entities with component type `component`, a Rust type or a script's, ordered by ID. Allocates the array. |
| `gg.has(entity, component)` | boolean | Whether `entity` has component type `component`. False for a despawned entity, `gg.entity` and nil. |
| `gg.find(name)` | entity or nil | The living entity whose `Name` is `name`, or nil. Of several, the one with the least ID. |

IDs order entities the same way on every peer, in a replay and after a restart, regardless of the
components they gained.

- A type that doesn't exist is `reflect.unknown_type`.
- A name that isn't a string is `script.bad_argument`.
- `gg.has` and `gg.find` allocate nothing once their VM keeps the name ([names](#the-sandbox)).
- Calling them from every entity's `tick` is cheap. Each VM keeps what they found, so they don't
  look at every entity each call.
  - `gg.each` sorts its list again only once an entity has spawned, despawned or changed
    components since. It still fills a new array each call.
  - `gg.find` looks up an index of the named entities. It sorts them again once a named entity
    spawned, despawned, changed components or was renamed, at the next call that checks the
    index: a pass's first, and the next after each such change.
  - They pay as if what their VM keeps were made afresh at each pass of its scripts, so every peer
    pays alike: for a sort, at a call that would make it so ([budget](#the-sandbox)). So a loop
    that spawns or renames and then finds pays for a sort each time.
  - A sort by name pays for the bytes its comparisons may compare: at most every name's
    ⌈log2 n⌉ times among n named entities, however alike their starts.
  - A call into a game's script has budget for either among a million entities, sorts included.
  - A mod's budget for a tick holds `gg.each` of fewer than 50,000 entities, and of fewer than
    about 20,000 where it pays for a sort. It holds a `gg.find` that pays for a sort among fewer
    than about 30,000 named entities of names a few bytes long, and 28,000 of 16-byte names. Past
    those, each pass's first such call fails, however much the VM keeps.

```lua
local Transform = gg.component("Transform")

local function nearest(from)
    local found, best = nil, math.huge
    for _, enemy in gg.each("Enemy") do
        local d = vector.magnitude(enemy[Transform.translation] - from)
        if d < best then found, best = enemy, d end
    end
    return found
end
```

## Events

An event is a name and values sent to an entity. In the next tick, each script whose component the
entity has then receives it in its `received` hook. Rust code sends one with `World::send`.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.send(entity, name, event?, options?)` | | Sends `entity` the event `name`. `event` is a table of fields: booleans, numbers, vectors, strings and entities. Another kind is `script.bad_argument`, and a despawned entity is `ecs.no_entity`. `options` is `{ after = seconds }`, which delays it: Rust's `World::send_after`. Another option, or an `after` that isn't a number from 0, is `script.bad_option`. |

- Each event is received once, in the tick after it's sent, in the order sent. That holds for
  scripts' sends and Rust's alike, so the order scripts run in doesn't change what they receive.
  One sent between ticks is received in the next tick.
- An event sent with `after` is received in the tick that many seconds later, rounded to the
  nearest tick (a 64th of a second), at least the next. That tick gives it after the events sent
  without a delay. So a timer is an event a script sends itself: a cooldown, a wave, "do X in 2 s".
- An entity despawned, or without the component by the script's pass, doesn't receive it.
- In `received(entity, name, event)`, `event` is a new table each call. A Rust event's struct fields
  are its keys. Numbers are numbers, vectors and quaternions vectors, an option its value or nil,
  a list an array, and an enum's variant its name. Rust's `World::send` of a value that isn't a
  struct puts it under `value`.
- The world keeps the events sent, so snapshots, rollback and lockstep joiners keep them.
- A mod receives events only with `read` of the whole world ([Mods](#mods)).
- A mod's send counts its event against the world's room ([the sandbox](#the-sandbox)), paying the
  call's budget an interrupt for each of its pairs as it counts them. So a send refused has paid
  for its walk.

```lua
-- Rust sent it: world.send(fight, "FightEnded", &FightEnded { won: true })
function Effects.received(entity, name, event)
    if name == "FightEnded" then
        print(if event.won then "Fight won" else "Fight lost")
    end
end

-- A wave every 10 seconds: each wave sends the next.
function Waves.added(entity)
    gg.send(entity, "Wave", nil, { after = 10 })
end

function Waves.received(entity, name)
    if name == "Wave" then
        gg.spawn({ Enemy = {} }, { prefab = "prefabs/enemy.prefab" })
        gg.send(entity, "Wave", nil, { after = 10 })
    end
end
```

## Scenes

A script moves a game on: from its menu to a level, from level to level, or to a level again from
its start. So a game made only of scenes and scripts, as the player runs one, goes past its first
scene.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.change_scene(scene)` | | Asks for the scene file `scene` to replace every entity once the layer's tick returns, like Rust's `World::change_scene`. `scene` is its path from the asset root, as `"scenes/level2.ron"`. A level restarts by naming its own scene. |
| `gg.open_level(scene)` | | Takes the player to the level at `scene` behind the front end's fade, once the tick has run, like Rust's `World::open_level`. |
| `gg.restart_level()` | | The same for the level there is, from its start, as after the player died. |
| `gg.leave_level()` | | Takes the player to the front end's main menu. |
| `gg.roll_credits()` | | Rolls the front end's credits, which lead to its main menu, as a game ends. |
| `gg.unlock_level(scene)` | | Unlocks the locked level at `scene` in the front end's menus, for the player's later runs too. Reaching a level unlocks it, so this is for one that the player may choose before that. |
| `gg.set_unsaved(unsaved)` | | Says whether leaving the level now would lose something the player did, true or false. The pause menu and a closed window then ask first. A level starts with nothing to lose. |

`gg.change_scene` changes the scene with no fade. The others ask the game's front end
(`App::front_end`), and of `gg.open_level`, `gg.restart_level`, `gg.leave_level` and
`gg.roll_credits` a tick's last counts. Where the game's menus don't show, as under `gg run`, the
scene opens at once.

Of `gg.change_scene`:

- The scripts after the call, in the same tick, still run on the scene as it was.
- The tick changes the scene at most once, to the last scene it asked for.
- Every entity goes, without `removed`, as a scene change clears the world. Resources stay.
- A scene that isn't there or doesn't load changes nothing. Once the tick is final, the run logs its
  error: `scene.not_found`, `scene.bad_path`, `scene.case` or the scene's own. The line quotes the
  path's first 64 bytes, in the message too, and the message's first 4,096.
- A name that isn't a string is `script.bad_argument`.

```lua
local Run = gg.component("Run")
local Rules = gg.declare("Rules", {}, { on = "Run" })

function Rules.tick(entity)
    if entity[Run.lives] == 0 then
        gg.change_scene("scenes/game_over.ron")
    end
end

return Rules
```

## Time scale

A script slows the game for slow motion, or nearly stops it for a moment as a hit lands.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.set_time_scale(scale)` | | Runs ticks `scale` times as fast as real time from the next frame on, like Rust's `World::set_time_scale`: 0.25 for slow motion, 1/8 for a tick or two of hit-stop. It's clamped to 1/64 to 4. A scale that isn't a number, or NaN, is `script.bad_argument`. |
| `gg.time_scale()` | number | The scale ticks run at: 1 is real time. |

- Each tick still steps 1/64 s of the game, so a tick does the same at any scale. Only how many
  ticks a real second runs changes.
- The world holds the scale, so snapshots, rollback and lockstep peers keep it.
- Sounds play at the scale, pitch included. Music plays at its own rate.
- A tick that slows the game must set the scale back itself, as with `gg.send(entity, "Resume",
  nil, { after = 0.1 })`. `after` counts the game's seconds, so it lasts longer in real time while
  slowed.

## Math

`gg.quat` is a read-only table of rotations, as vectors. Angles are in radians.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.quat.identity` | quaternion | The identity; a value, not a function. |
| `gg.quat.from_rotation_x(angle)`, `gg.quat.from_rotation_y(angle)`, `gg.quat.from_rotation_z(angle)` | quaternion | A rotation about that axis. |
| `gg.quat.from_axis_angle(axis, angle)` | quaternion | A rotation about `axis`. `axis` may be any length; it is normalized. `script.bad_argument` for an axis with a component that isn't finite, an axis with no component of magnitude 1e-6 or more, or an angle that isn't finite. |
| `gg.quat.mul(a, b)` | quaternion | The rotation that does `b`, then `a`. |
| `gg.quat.rotate(q, v)` | vector | `v` turned by `q`. |

The engine's colors are linear red, green, blue and alpha, as vectors. Designs and CSS give colors
in sRGB, where linear 0.5 shows as 188 of 255, not 128. These convert them:

| Call | Returns | Does |
| :- | :- | :- |
| `gg.srgb(r, g, b, a?)` | vector | The linear color of an sRGB color, each channel from 0 to 1. Alpha is 1 if not given, and stays as given. A channel that isn't a number is `script.bad_argument`. |
| `gg.hex(text)` | vector | The linear color of a hex color as CSS writes it: `"#rgb"`, `"#rgba"`, `"#rrggbb"` or `"#rrggbbaa"`. Any other text is `script.bad_argument`. |

```lua
gg.ui.set("hud", "tint", gg.hex("#ffd933"))
```

`math` is Luau's. Its functions whose precision depends on the platform are libm's instead, so
results match on every platform. `x ^ y` and `x ^= y` give what `math.pow(x, y)` gives, whether `y`
is a constant or a variable.

`math.random` draws from a stream the world holds. It doesn't use Luau's stream, which the clock
seeds. So every peer, replay and restored run draws the same numbers:

| Call | Returns |
| :- | :- |
| `math.random()` | a number from 0 up to 1, 1 left out, in steps of 2^-53 |
| `math.random(m)` | a whole number from 1 to `m` |
| `math.random(m, n)` | a whole number from `m` to `n` |

- Bounds must be whole numbers within 2^53 of 0, the first no more than the last, else
  `script.bad_argument`.
- Every VM, mods' included, draws from the one stream, in call order.
- The world gets the stream at a script's first draw, seeded from its entity IDs' stream.
  - Runs seeded alike, like a recording and its replay, draw alike.
  - An unseeded run draws its own.
- Snapshots carry the stream, so a restored run and a lockstep joiner go on from where it was.
- A chunk draws none (`script.loading`). `math.randomseed` is gone: the seed is the run's.

## Physics

These calls need 2D or 3D physics to have stepped. They read the world as the last step left it.
2D colliders and 3D ones never meet, so each cast hits one kind. In a world whose bodies are all of
the other kind, it fails with `script.bad_argument` and names the cast to call.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.contacts(entity)` | `{ { other = entity, sensor = bool }, ... }` | The entities whose colliders touch `entity`'s, 2D's then 3D's, ordered by ID. `sensor` is true where either collider is a sensor (an overlap, not a push). Allocates its tables. It finds `entity`'s contacts by binary search, so a call costs that entity's contacts, not the world's, like Rust's `World::contacts_of`. |
| `gg.contact_events(entity)` | `{ { other, sensor, started = bool }, ... }` | The contacts that started (`started` true) or stopped at the last step, found like `gg.contacts` finds them. Scripts run before physics, so a tick reads them the tick after. An entity gone since then is in the events of its contacts stopping. |
| `gg.cast_ray_2d(origin, direction, distance?, exclude?)` | entity, point, normal, distance | For 2D games: the first 2D collider or solid tile a ray hits, except sensors. Takes and returns what `gg.cast_ray` does, but reads x and y alone, and its point and normal have z 0. Tiles of a `TileMap`, a `TileWorld` and a `Sand` grid stop it, a `TileWorld`'s up to 1,024 tiles away and as they are now. A one-way box stops it from every side. Swarmers don't: `gg.nearest_swarmer` finds those. |
| `gg.cast_circle_2d(radius, origin, direction, distance?, exclude?)` | as `gg.cast_ray_2d` | A circle swept along the line. One that only touches a collider hits it if it goes into it. Physics rests a body about 0.0001 units into its floor, which is inside: to sweep a body's own shape from where it rests, make it 0.01 smaller. |
| `gg.cast_box_2d(size, rotation, origin, direction, distance?, exclude?)` | as `gg.cast_ray_2d` | A box as wide and tall as `size` (a vector), turned about Z by `rotation`, a quaternion such as `gg.quat.identity` or a `Transform`'s, swept. |
| `gg.cast_ray(origin, direction, distance?, exclude?)` | entity, point, normal, distance | For 3D games: the first 3D collider a ray hits, except sensors. Returns the entity, the point, the surface's normal there, and the distance along the ray; four nils for no hit. `direction` is any length except zero. A nil `distance` has no end. `exclude` is an entity whose colliders the ray passes through (`gg.entity` or nil for none). A ray that starts inside a collider hits it at distance 0. |
| `gg.cast_sphere(radius, origin, direction, distance?, exclude?)` | as `gg.cast_ray` | A sphere swept along the line. |
| `gg.cast_box(size, rotation, origin, direction, distance?, exclude?)` | as `gg.cast_ray` | A box as wide, tall and deep as `size` (a vector), turned by `rotation`, swept. |
| `gg.cast_capsule(height, radius, rotation, origin, direction, distance?, exclude?)` | as `gg.cast_ray` | A capsule upright along Y, turned by `rotation`, swept. |
| `gg.carve(at, radius, with?)` | integer | Destroys terrain: puts `with`, one character and a space by default, in place of each solid tile of every `TileMap` and `TileWorld` whose middle is within `radius` of `at`'s x and y. Returns how many tiles it replaced. Physics rebuilds a carved map's or world's colliders at its next step. Needs no step. |
| `gg.tile(at)` | string or nil | The character at `at`'s x and y on the `TileMap` whose rows reach it or the `TileWorld`, which reaches everywhere: of several, the one of the lowest entity ID. A space past a map's row's end, and nil where no map's rows reach and there's no tile world. Reads the tiles as they are now. `at` is 32-bit, so it names a tile exactly only within 16,777,216 units of the origin. |
| `gg.set_tile(at, symbol)` | boolean | Digs or builds: puts `symbol`, one character, at `at` on the map or tile world `gg.tile` reads, and returns whether it changed. A short row fills out with spaces as far as the map's widest. Physics takes the change in at its next step, rebuilding only the colliders of the 32-tile chunks it changed. Needs no step. |
| `gg.tile_at(at)` | number, number | The column and row of the tile holding `at`'s x and y, as a tile world counts them: columns right from x 0, rows down from y 0, so the tile at column 3 and row 4 runs from x 3 to 4 and y -4 to -5. Two nils past 2^53 tiles or for a point that isn't a number. Reads nothing of the world. |
| `gg.tile_seen(at)` | number, number | The column and row of the tile drawn at `at`'s x and y on the `TileWorld` of the lowest entity ID as its levels raise it (Rust's `TileWorld::tile_seen`), or `gg.tile_at(at)` where the world has no tile world. |
| `gg.tile_middle(column, row)` | vector | The middle of the tile at `column` and `row`, as `gg.tile_at` counts them, at z 0: where `gg.tile`, `gg.set_tile` and the others read that tile. A column or row that isn't a whole number within 2^53 is `script.bad_argument`. Reads nothing of the world. |
| `gg.floor(at)` | string or nil | The floor laid at `at`'s x and y on the `TileWorld` of the lowest entity ID, or nil where none is laid. Floors are ground laid over a tile world's tiles, under its walls and furniture: `TileWorld`'s docs. |
| `gg.set_floor(at, symbol?)` | boolean | Lays `symbol`, one character, as the floor at `at` on the tile world `gg.floor` reads, or takes the floor up for nil, and returns whether it changed. Drawing reads floors; collision and paths don't. Needs no step. |
| `gg.fits(at, columns, rows)` | boolean | Whether a `Footprint` `columns` across and `rows` up fits from the tile at `at`, its front left, on the map or tile world `gg.tile` reads: every tile open, on the map, flat and on one level, and under no other footprint. False where there's no map or tile world. |
| `gg.room_at(at)` | string, number, boolean or nil | The room of the tile at `at`, on the map or tile world `gg.tile` reads, as its `PathGrid` floods it (Rust's `World::room_at`): its name, how many tiles it holds, and whether its tile world draws a `RoomRoof`. A room is open tiles that walls and doors enclose, at most the grid's `room_most`. Its name is alike for each of its tiles and on every peer; a change to its walls may change it. Three nils for a wall, a door, outdoors, or a map or tile world without a path grid. |
| `gg.field_at(name, at)` | number or nil | Field `name` at the tile at `at`'s x and y on the `TileWorld` with `TileFields` of the lowest entity ID: `"temperature"` in degrees, `"gas"`, `"liquid"` in levels deep, or `"fire"`, the fuel a burning tile has left, 0 where none burns. Nil where no tile world has fields. Another name is `script.bad_argument`. Fields flow and burn as Rust's `step_fields` steps them: `TileFields`' docs. |
| `gg.add_field(name, at, amount)` | boolean | Adds `amount` to field `name` at the tile at `at` on the tile world `gg.field_at` reads: heat that warms open ground by `amount` degrees, gas, or liquid `amount` levels deep. Returns whether it changed. Gas and liquid stop at none. It wakes the tile's chunk, so the next step spreads it. Fire is lit by heat: adding temperature to a tile whose matter burns, up to its matter's `ignites`, lights it, and `"fire"` here is `script.bad_argument`. Needs no step. |
| `gg.room_field(name, at)` | number, number or nil | The mean of field `name` over the room of the tile at `at`, on the tile world `gg.field_at` reads, and how many tiles it holds: the room `gg.room_at` answers. Two nils for a wall, a door, outdoors, or a tile world without a path grid. |
| `gg.sand(at)` | string or nil | The name of the material at `at`'s x and y on the `Sand` grid whose cells reach it: of several, the one of the lowest entity ID. Nil where no grid's cells reach. Reads the grid as it is now. |
| `gg.paint_sand(at, radius, material, over?)` | integer | Pours, digs and builds: puts `material`, a name, in each cell of every `Sand` grid whose middle is within `radius` world units of `at`'s x and y, and returns how many cells changed. With `over`, only cells of that material change, so `"air"` pours without burying. A grid without materials of those names is left as it is, and `"air"` names its first material only if that is its name. The next step moves what it painted, and physics rebuilds only the colliders of the 64-cell chunks it changed. Needs no step. |
| `gg.strike(at, radius, damage, knockback?, by?)` | integer | Hits each `Swarmer2D` whose circle touches the circle of `radius` round `at`'s x and y: takes `damage` from its health and pushes it away from `at` at `knockback` units a second. `by` is the attacker its events name. Returns how many it hit. A swarmer left without health dies at the step's end. A radius, damage or knockback that isn't a finite number of at least 0 is `script.bad_argument`. Needs no step. |
| `gg.nearest_swarmer(at, within?)` | entity or nil | The `Swarmer2D` whose middle is nearest `at`'s x and y, within `within` units, or anywhere without; the lower ID of two as near. Needs no step. |

```lua
for _, event in gg.contact_events(entity) do
    if event.started then entity[Zone.entered] = entity[Zone.entered] + 1 end
end
```

A collider's `sensor`, `membership` and `filter` are fields of its component:
`entity[gg.component("BoxCollider2D").sensor] = true`. A body's `velocity` is a field of its
`RigidBody2D` or `RigidBody3D`. Each step slows it to the world's speed cap, 400 units a second
unless the game sets `max_speed` on `Physics2D` or `Physics3D`. A script that sets a kinematic
body's `Transform`, or tweens it, moves it as its velocity would, so it carries what stands on it.
A character's `velocity` and `grounded` are fields of its `CharacterController2D` or
`CharacterController3D`.

Bullets are entities with a `Bullet2D`, which 2D physics flies and sweeps, thousands at once. A
`BulletEmitter2D` fires volleys of them, and a script fires one by setting its `firing`. A bullet
that hits a collider despawns and sends the collider's entity the event `BulletHit`, with
`owner`, `point`, `velocity` and `damage`:

```lua
function Tally.received(entity, name, event)
    if name == "BulletHit" then
        entity[Tally.hits] += event.damage
    end
end
```

An emitter's bullets show its `texture`. Its `cell` picks one cell of a sheet that `gg art` made, so all
of a game's bullets come from one sheet, and a `sampler` of `NearestClamp` keeps pixel art crisp:

```lua
entity[Emitter.cell] = if charged then 3 else 0
```

A `PlatformerMotor` beside a `CharacterController2D` moves a platformer's hero from its actions,
`Walk`, `Jump`, `Dash` and `Roll` by default. Its tuning and its state are fields a script reads
and sets: `grounded`, `wall` (-1, 0 or 1), `dashes_left`, `dashing`, `invulnerable` and the rest.
It sends its entity the events `Jumped`, `WallJumped`, `Landed`, `Dashed` and `Rolled`, each with
the `velocity` it had then. A landing's `velocity` is the fall's, so a script can judge a hard one:

```lua
function Hero.received(entity, name, event)
    if name == "Landed" and event.velocity.y < -14 then
        entity[Hero.camera][gg.component("CameraShake").trauma] += 0.4
    end
end
```

A horde's foes are entities with a `Swarmer2D`, which 2D physics steps first, tens of thousands at
once, without a collider each. A bullet stops at the first swarmer it meets and hits it. A
swarmer within reach of its target sends the target `SwarmContact`, with `swarmer`, `point` and
`damage`. With its `events` on, a swarmer's hits send it `SwarmHit`, and its death sends its last
attacker `SwarmKill`, each with `swarmer`, `by`, `point`, `damage` and `push`. A `Strike2D` hits
the swarmers round its entity every few ticks, as an aura or a blade does. A `SwarmSpawner2D`
spawns them round a view's edge, and its `rate` and `most` are fields a script raises wave by wave.

## Navigation

| Call | Returns | Does |
| :- | :- | :- |
| `gg.find_path(from, to)` | `{ vector, ... }` or nil | The corners of the shortest path over the world's navmesh, from `from` to `to`. nil without a navmesh volume, for an end off the mesh, or where no path joins them. |

An agent's destination steers it: `entity[NavAgent.destination] = to`, nil to stop. The agent moves
at ticks where a layer runs `step_navigation`.

The world's `Clock` keeps the game's day and time of day, and a `Schedule` walks its entity's agent
to places at times of day. Scripts read and set the clock:

| Call | Returns | Does |
| :- | :- | :- |
| `gg.clock()` | table or nil | The world's clock: `day` from 1, `hour`, `minute`, `hours` with their fraction, `weekday`, `season`, `day_of_season` from 1, and `daylight`, the color its curve gives now. nil without a clock. A new table each call. |
| `gg.set_clock(day, hour, minute?)` | boolean | Sets the clock to `hour` and `minute` of `day`, as sleeping to the morning does: `gg.set_clock(gg.clock().day + 1, 6)`. Returns false without a clock. A day that isn't a whole number from 1, or an hour or minute that isn't a finite number, is `script.bad_argument`. |

- Both are refused in a chunk (`script.loading`).
- A schedule's entity receives `Arrived` on reaching an entry's place, with `hour`, the entry's,
  `place`, the name it went to or "" for a point, and `at`, the point.

```lua
function Villager.received(entity, name, event)
    if name == "Arrived" and event.place == "Shop" then
        entity[Villager.open] = true
    end
end
```

## Factories and colonies

gg-engine's factories and colonies run in Rust: machines, lines, networks, workers, hauls and
needs (ARCHITECTURE.md's Simulation at scale and Colonies). Scripts hear what they did, and reach
them through these calls and fields.

| Hook | Hears |
| :- | :- |
| `crafted(entity)` | A `Machine` finished a craft. |
| `arrived(entity, kind)` | An item of `kind` came to rest at a `Belt`'s front. |
| `job_done(entity, worker)` | `worker` did the `Job` that is `entity`. |

- Each is heard once, in the tick after it happened, in the order it happened: the order of the
  systems the tick ran, and within one, by ID. So every peer hears alike.
- A world starts recording them once a script with one of these hooks has run in it.
- The world keeps them, so snapshots, rollback and lockstep joiners keep them.
- A mod's `crafted` runs only with `read:Machine`, `arrived` with `read:Belt` and `job_done` with
  `read:Job`; without, the hook never runs. A component riding on the type has that read.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.belt_front(line)` | number or nil | The kind of the item at rest at `line`'s front. |
| `gg.belt_count(line)` | number | How many items `line` holds; 0 without a `Belt`. |
| `gg.belt_insert(line, at, kind)` | boolean | Puts an item of `kind` `at` steps from `line`'s start (256 a unit), where the items either side are far enough. Returns whether it went on. |
| `gg.belt_take(line, at, reach)` | number or nil | Takes the item nearest `at` steps from `line`'s start, within `reach` steps, and returns its kind. `gg.belt_take(line, length, 0)` takes the item at rest at the front. |
| `gg.sleep(entity, ticks?)` | | Puts `entity` to sleep (`Asleep`) for `ticks` ticks, at least 1, or until woken for nil. Machines and colonists asleep skip their ticks; scripts still tick it. |
| `gg.wake(entity)` | boolean | Wakes `entity`, and ends a machine's rest. Returns whether it slept or rested. |
| `gg.post_job(column, row, kind, options?)` | entity | Spawns a `Job` of `kind`, 0 to 63, at that tile. `options` may hold `priority` and `work`, whole numbers, `touch` and `repeat`, booleans, and `grid`, an entity. Another option is `script.bad_option`. |
| `gg.post_haul(from, into, count, kind, options?)` | entity | Spawns a `Job` of `kind` with a `Haul`: its worker carries up to `count` items from `from`'s `Stock` to `into`'s. Each end is an entity with a `Stock` and a `Transform`, at the tile its translation is on, in its parent's space; another is `script.bad_argument`. `options` are `gg.post_job`'s; its `work` is the ticks the load takes to put down. |
| `gg.cancel_job(job)` | boolean | Despawns `job`, so its worker lets it go and puts down what it carries. Returns whether it had a `Job`. An entity with children is `script.bad_argument`. |
| `gg.job_at(job)` | number, number or nil | The column and row of `job`'s tile. |
| `gg.need(entity, name)` | number or nil | The level of `entity`'s need `name` this tick. |
| `gg.set_need(entity, name, level)` | boolean | Sets the need to `level`, a whole number, at most its `full`, from this tick. Returns whether `entity` has it. |

- Places, reaches, kinds, counts, ticks and levels are whole numbers; another is
  `script.bad_argument`.
- Calls that change the world are refused in a chunk (`script.loading`); the reads aren't.
- A mod's `gg.post_job` and `gg.post_haul` count toward its 512 spawns a tick
  ([the sandbox](#the-sandbox), `mod.spawns`).
- A machine's, a line's, a job's and a network's other values are fields: `entity[Machine.made]`,
  `entity[Belt.wakes]`, `entity[Job.claimant]`, `network[PowerNetwork.satisfied]`.
- A machine set to another `entity[Machine.recipe]` drops the items it holds and its craft under
  way, and starts on the new recipe at the next tick. One set to `""` keeps them for the recipe it
  had, and starts at the next tick once it has a recipe again.
- Items are fields too: a stock's `entity[Stock.count]` and `entity[Stock.kind]`, a haul's
  `job[Haul.from]` and `job[Haul.count]`, and what a worker carries, `entity[Worker.load]` of
  `entity[Worker.load_kind]`. A worker that lets a haul go while it carries puts its load down
  where it stands, as a new entity with a `Stock`, a child of its grid, which the game draws.
- A job's worker with a `Gait` plays the clip the job names while it works there:
  `gg.add(job, "JobClip", { name = "dig" })`. It faces the job, or the way `facing` says.
- A haul is open while its source holds items and its destination is a stock of their kind. A
  haul that can't go on is left for the game to cancel, as a done job is.
- Item kinds are the mods' data's ([Reading data](#reading-data)): `gg.item_kind("plate")`. A game
  can number its items itself instead, in a world without `ItemNames`.

```lua
-- Counts each smelter's plates, and rests it 32 ticks while its network can't keep up.
local Machine = gg.component("Machine")
local Power = gg.component("Power")
local PowerNetwork = gg.component("PowerNetwork")
local Smelting = gg.declare("Smelting", { plates = 0 }, { on = "Machine" })

function Smelting.crafted(entity)
    entity[Smelting.plates] += 1
    local network = entity[Power.network]
    if network and network[PowerNetwork.satisfied] < 1 then
        gg.sleep(entity, 32)
    end
end

return Smelting
```

## Cameras

A camera follows and shakes through its components, at ticks where a layer runs `step_cameras`,
after physics. `CameraFollow` moves its entity after `target`, by `offset`, `lag` and `pull_in`.
`CameraShake` shakes the drawn view: `entity[CameraShake.trauma] = 1` as a hit lands, and it decays.

The view sees through the primary `Camera`. A run in a session sees through the camera its player
owns instead, the one whose `Owner.player` is its player, if it owns one. So each player's camera
can follow that player's own character, while every run simulates every camera alike.

## Animation

Tweens, clips and state machines move only at ticks where a layer runs `step_animation`, after the
scripts. A game `gg new` made runs it. Where no layer ever has, the scripts' next pass after a
`gg.tween`, `gg.play` or `gg.set_param` warns `script.unanimated`, once.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.tween(entity, field, to, duration, options?)` | | Eases a field from its value to `to` over `duration` seconds. `field` is the field's handle. It replaces any tween of that field. The field is a number, a vector or a rotation, and `to` is of its kind. `options`: `curve` (`"Linear"`, `"Sine"`, `"Quad"`, `"Cubic"`, `"Back"`, `"Elastic"`, `"Bounce"`), `ease` (`"In"`, `"Out"`, `"InOut"`), `playback` (`"Once"`, `"Loop"`, `"PingPong"`), and `delay`, seconds before it starts. |
| `gg.play(entity, clip, fade?)` | | Plays the clip named `clip` of the model whose root is `entity`. It cross-fades from what it plays over `fade` seconds, or cuts to the clip without `fade`. A clip the model hasn't fails with `animation.no_clip`, naming the model's clips. |
| `gg.set_param(entity, name, value)` | | Sets parameter `name` of the entity's `AnimationStates`. A number sets a float. A boolean sets a bool or a trigger; a transition that fires on a trigger consumes it. Allocates nothing once its VM keeps `name` ([names](#the-sandbox)). |

```lua
gg.tween(entity, Shard.angle, 3.14, 0.5, { curve = "Back", ease = "Out", playback = "PingPong" })
```

## Sound

| Call | Returns | Does |
| :- | :- | :- |
| `gg.play_sound(name, at?, options?)` | | Plays the sound a layer added as `name` (Rust's `Context::add_sound`, or `Context::add_sounds`, which names `sounds/coin.wav` as `coin` and, in a development build, adds one saved to the folder later), once the tick has run. `at` says where it plays from: an entity, which it follows; a vector, a point; or nowhere, for nil or `gg.entity`, like a UI's sounds. `options` is `{ volume = 0.5, pitch = 1.2 }`, each 1 if not given: the volume scales its place's, and the pitch is a rate, 2 an octave up. Another option, a volume that isn't finite or a pitch that isn't above 0 is `script.bad_option`. |
| `gg.play_music(name?, fade?)` | | Plays the music a layer added as `name` (Rust's `Context::add_music`, or `Context::add_music_folder`, which names `music/boss.ogg` as `boss`), looping, in place of what plays, once the tick has run. nil plays silence. The old music fades out over `fade` seconds as the new fades in from its start. Asking for what already plays changes nothing, so a tick may ask each time it runs. |
| `gg.set_volume(bus, volume, fade?)` | | Fades bus `"main"`, `"music"`, `"sounds"` or `"interface"` (the menus' sounds) to `volume` over `fade` seconds, once the tick has run. 1 is full, 0.5 about -6 dB, 0 or less silent. Each bus starts at 1. The player's own volumes, from their settings, come on top. Another bus, or a volume that isn't a finite number, is `script.bad_argument`. |

What plays never feeds the world, so a tick runs alike with or without sound, headless included.
Rust ticks queue music and volumes the same way, with `World::play_music` and `World::set_volume`.

- So a name no sound has plays nothing and doesn't fail. It warns `audio.no_sound` once, listing
  the sounds. A name no music has warns `audio.no_music` once, listing the music. A run warns of
  the first 64 such names of each, quoting each name's first 64 bytes; later ones play nothing
  unwarned. Names alike in their first 64 bytes and their length warn as one.
- A tick's last `gg.play_music`, and its last `gg.set_volume` of each bus, win.
- A call allocates nothing once its VM keeps the name ([names](#the-sandbox)).
- The world holds what a tick queues until the tick has run, so a mod's sound or music counts its
  name against the world's room ([the sandbox](#the-sandbox)).
- Each sound started logs `Sound started` at the debug level. None starts while the run is paused,
  as in the ticks `gg step` runs.

A sound that goes on and on, such as a fire's, is a component, `SoundLoop`, so no script has to
start or stop it. It plays from its entity for as long as the entity has it:

```lua
local SoundLoop = gg.component("SoundLoop")

gg.spawn({
    Transform = { translation = vector.create(3, 0, 0) },
    SoundLoop = { sound = "fire", volume = 0.5 },
})
entity[SoundLoop.pitch] = 1 + speed / 20 -- an engine's hum, rising with its speed
```

```lua
-- A settings slider sets the music's volume; the boss brings its own music.
function Menu.tick(entity)
    local volume = gg.ui.changed("settings", "Music")
    if volume then
        gg.set_volume("music", volume)
    end
end

function Boss.added(entity)
    gg.play_music("boss", 2)
end
```

## Rumble

| Call | Returns | Does |
| :- | :- | :- |
| `gg.rumble(low, high, duration, player?)` | | Shakes the player's gamepad for `duration` seconds of real time, once the tick has run. `low` is the strength of its low motor, a heavy shake, and `high` of its high one, a light buzz. Each is kept within 0 and 1. A strength that isn't a finite number, a duration that isn't one from 0, or another kind is `script.bad_argument`. |

- `player` is 0 if left out. A player is 0 outside a session, else `Context::player`'s number. Only
  that player's run feels it.
- It goes to the gamepad the player last used, and to none while they're on the keyboard and mouse.
- Where rumbles overlap, each motor runs at the strongest of them. The player's own setting,
  `vibration`, multiplies every one.
- All stop as the world holds or the run pauses, as the window loses focus, and as the gamepad
  disconnects. They don't go on after.
- Like sound, it never feeds the world, so a tick runs alike with or without a gamepad.
- A tick queues at most 256, and the rest are left out. A call allocates nothing.

```lua
-- The hero's player feels each hit, as hard as it was.
function Hero.received(entity, name, event)
    if name == "Hit" then
        gg.rumble(event.damage / 20, 0.2, 0.15, entity[Owner.player])
    end
end
```

## Saves and quitting

A script keeps what outlives a scene or a run, such as a high score, unlocks or settings, as a
save: a table under a name.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.save(name, table)` | | Keeps `table` as save `name`, in place of what it held, and writes the saves to the player's disk once the tick has run. `name` is a string of 1 to 64 bytes. The table holds booleans, numbers, vectors, strings and tables, 8 deep at most: an array (keys 1 to n) is kept as one, any other table by its string keys. Another kind is `script.bad_argument`. |
| `gg.load(name)` | table or nil | A new table of save `name`, as the last `gg.save` of it left it, or nil if nothing was saved. |
| `gg.quit()` | | Ends the run once the tick has run, like Rust's `Context::exit`. A game's Quit button calls it. Embedded in the editor, it stops the play instead. |

- The world keeps the saves, so a scene change keeps them, and snapshots, rollback and lockstep
  joiners have them. A save is how a script carries state from one scene to the next.
- A save holds at most 1,000,000 values, tables included, and 64 MiB of strings, its keys and name
  included. A table or string held in two places counts twice. A game with more splits it over
  several names.
  - A save past either is `script.bad_argument`, naming the save.
  - A mod's save is refused too where it would take all saves together, the game's included, past
    either, unless it holds no more than the save it replaces. A game's own saves have no such
    pool, so nothing a mod saves keeps a game from saving.
  - `gg.load` pays first for what it makes, as `gg.data` does: 32 interrupts a value, tables
    included, and an interrupt for 16 bytes of strings ([budget](#the-sandbox)). A call into a
    game's script has budget for the largest save. A mod loads no save of more than about 30,000
    values: the load runs past the mod's budget before it makes any of it.
  - Reading a table to save costs the call about an interrupt a value ([budget](#the-sandbox)):
    one for each table and each of its pairs, one for each 16 slots of its room, and one for each
    value of a table held again. A save refused has paid for what it read.
  - A save reads each of a table's keys before any of its values, and its values in their keys'
    order. So what a refused save pays doesn't follow `pairs`' order, which follows tables'
    addresses for keys that are tables, and is alike on every peer.
- The saves are written whole, as the file `scripts.saves` in the app's per-user data folder
  (Rust's `Context::read_state`). Headless runs and tests write and read none. A run reads the file
  as it starts. A file that can't be read warns `script.bad_saves`, one that can't be written warns
  `engine.state`, and the run goes on.
  - What the file holds outlasts the editor's Stop, a restart from an older snapshot and a
    `Rewind`'s playback, so `gg.load` still gives it.
  - A thread writes the file, so a save never holds up a frame.
  - A rollback host waits for the tick to settle and writes the last confirmed world's saves.
  - One that can't be read is never written over. The run starts with its backup, the saves as the
    last run that saved found them, and the next `gg.save` moves the file aside, as
    `scripts.saves.unread`. The front end's main menu tells the player.
- A recording holds the saves its run started with, so a replay starts from them.
- A lockstep joiner's world takes its host's saves, and a server's client's its server's, so each
  run's scripts load alike. Such a run writes no saves file for the rest of the run: the player's
  own file stays as it was. Nor does a run restored from a snapshot of its world, as `gg run`
  restarts it. If the run keeps state, its first save logs `script.unsaved`.

```lua
local Run = gg.component("Run")
local Score = gg.declare("Score", {}, { on = "Run" })

-- Rust or a script sends "GameOver" as the run ends.
function Score.received(entity, name)
    if name ~= "GameOver" then
        return
    end
    local best = gg.load("best") or { score = 0 }
    if entity[Run.score] > best.score then
        gg.save("best", { score = entity[Run.score] })
    end
end

function Score.tick(entity)
    if gg.ui.pressed("menu", "Quit") then
        gg.quit()
    end
end

return Score
```

## A game's UI

A script sets the data that a game's UI files read, and reads what players press and change in them.
It never sets a node: the file says what shows the data, how it looks and how it moves.
[gg-ui's root](../crates/gg-ui/src/lib.rs) is the reference of the files' language.

A UI goes by the name a layer added it as (Rust's `Context::add_ui`). `Context::add_uis` adds a
folder's UIs, naming `ui/hud.ui` as `hud`, and a development build adds one saved to the folder
later.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.ui.set(ui, name, value)` | | Sets `name` of the data that the UI's file declares. `value` is a number, a boolean, a string or a vector, which is a linear color. A string names an image too, by asset ID or path from the asset root. |
| `gg.ui.set(ui, values)` | | Sets each name of the table `values` to its value: `{ gold = 3, hp = 7 }`. |
| `gg.ui.list(ui, name, items)` | | Writes a list of the data whole. `items` is an array of tables. Each has a `key` that no other item has, a whole number from 0 or a string, and its fields. A field left out takes its value from the first item in the file. |
| `gg.ui.focus(ui, node)` | | Moves the focus to a button or widget, scrolled into view. For a container, it goes to the control there that last had it, else to the first. |
| `gg.ui.show(ui, shown)` | | Shows the whole UI, its nodes entering, or hides it, its nodes leaving. A hidden UI takes no input, and keeps its data and its focus. |
| `gg.ui.pressed(ui, node)` | number or nil | The player who pressed the button since the last tick, or nil. If several did, the host's. Enter in a text field presses it. |
| `gg.ui.pressed_item(ui, node)` | key, number; or nil | The key of the list's item whose button `node` was pressed since the last tick, and the player who pressed it. A key that reads as a whole number comes as a number. |
| `gg.ui.changed(ui, node)` | value, number; or nil | What a widget holds after the players' changes since the last tick, and the player who made the last: a slider's number, a toggle's boolean, the choice of a stepper or a drop-down from 0, or a text field's string. nil if none changed it. |
| `gg.ui.of(player)` | table | `set`, `list`, `focus` and `show`, whose sets only `player`'s run applies. A run outside a session is player 0's. |

- A node that a `for` makes is named with its item's key: `pressed("fight", "card:7")`, or
  `pressed_item("fight", "card")` for whichever was pressed.
- A set applies once the tick has run, in the calls' order, to every UI added under the name.
  - Setting what the data holds already changes nothing, so a tick may set it every time.
  - A widget bound to a name writes it, as the player changes it. So setting a name to its old value
    each tick undoes the player: take the player's from `changed` first.
  - The set is kept when the file reloads, while the file declares the name with the same type.
  - A table or a list with a value that the data can't take sets nothing of it
    (`script.bad_argument`).
- `focus` finds the nodes that the UI has now, or defers until the next update when data or a list
  changed in the same tick (such as opening a page or toggling an `if` branch). If the node is still
  absent after the update, `ui.no_node` warns once.
- What a UI shows belongs to the run, never the world.
  - Each lockstep peer shows what its own ticks set.
  - A script can't read it, so a tick runs alike with or without a UI, headless included.
- `gg.ui.of(player)` shows each player its own state, such as a HUD of its own hero's health.
  Every run's ticks set every player's, and each run applies only its own player's.
- A set that can't apply sets nothing, and warns once:

  | Code | When |
  | :- | :- |
  | `ui.no_ui` | no UI has the name |
  | `ui.unbound` | the file's `data`, or the list's first item, has no such name |
  | `ui.wrong_type` | the value is of another type than the file's |
  | `ui.duplicate_key` | two items have one key; the second isn't shown |
  | `ui.no_node`, `ui.wrong_kind` | `focus` names no node, or one that takes no focus |
  | `asset.no_texture` | an image it names doesn't load |

- A set of a number, a boolean or a color allocates nothing once its VM keeps the names
  ([names](#the-sandbox)).

`ui/hud.ui`:

```ui
data {
    gold: 0
    over: false
    slots: empty [ { key: 1, icon: "ui/sword.png", count: 1 } ]
}

column { anchor: start end; margin: $space.l; gap: $space.s
    Stat { label: "Gold"; value: "{gold}" }
    row { gap: $space.xs
        for slot in slots {
            button slot { image { source: {slot.icon}; width: 48 }; text "{slot.count}" }
        }
    }
}
text "GAME OVER" { style: title; show: {over} }
```

The script that fills it, and acts on a slot's press:

```lua
local Run = gg.component("Run")
local Hud = gg.declare("Hud", {}, { on = "Run" })

function Hud.tick(entity)
    gg.ui.set("hud", { gold = entity[Run.gold], over = entity[Run.lives] == 0 })
    gg.ui.list("hud", "slots", {
        { key = "sword", icon = "ui/sword.png", count = entity[Run.swords] },
        { key = "rope", icon = "ui/rope.png", count = entity[Run.ropes] },
    })
    if gg.ui.pressed_item("hud", "slot") == "rope" then
        entity[Run.ropes] -= 1
    end
end

return Hud
```

Presses and changes are input, like a layer's commands.

- Each reaches the tick after it, and only that tick. Every script and layer of the tick reads it.
- A recording keeps it, a replay gives it back, and both lockstep peers get both players'.
- A player is 0 outside a session, else `Context::player`'s number.
- The layer that drives the UI still gets each press from `GameUi::event`. A game may act on it in
  Rust, in a script, or both.
- Back, the tabs' next and previous, alt, focus moves, and the steps of a widget whose value is
  code's aren't input a tick reads. Only the layer hears them. A button with `shortcut: back` is
  pressed by Back, which a tick reads.
- The calls read the tick's input, not the UIs, because a headless run or replay may have no UIs.
  So a misspelled UI or node gives nil, and so does `pressed` on a widget or `changed` on a button.
- A run with UIs checks each UI and node a VM's scripts read, once, after the tick. A name no UI
  has warns `ui.no_ui`, and a node its UIs lack warns `ui.no_node`, once per UI and node. A run
  without UIs checks none. A warning never feeds the world.
- A toggle switched off gives `false`, so test what `changed` gives with `~= nil`.

```lua
local Run = gg.component("Run")
local Menu = gg.declare("Menu", {}, { on = "Run" })

function Menu.tick(entity)
    if gg.ui.pressed("menu", "restart") then
        entity[Run.lives] = 10
    end
    local volume = gg.ui.changed("menu", "volume")
    if volume ~= nil then
        entity[Run.volume] = volume
    end
    local music = gg.ui.changed("menu", "music")
    if music ~= nil then
        entity[Run.music] = if music then 1 else 0
    end
end

return Menu
```

## Actions

A script reads what players do with the game's actions: the keys, buttons and sticks a layer binds
(Rust's `Actions`). It names an action as `Debug` writes it, such as `"Jump"` for `Act::Jump`. The
layer shares its actions by feeding events to `Actions::event_shared` in place of `Actions::event`.

A data file can bind them, so a new key needs no Rust: `Context::load_actions` reads a file such as
the `actions.ron` of a game `gg new` made, and names each action by the file's string
(`ActionFile`). A development build binds the file again as it's saved.

| Call | Returns | Does |
| :- | :- | :- |
| `gg.action.held(action, player?)` | boolean | Whether the player's action is away from rest: a button held, an axis not 0. |
| `gg.action.axis(action, player?)` | number | An axis's value from -1 to 1, a button's 1 or 0, or a pair of axes' across. |
| `gg.action.axis2(action, player?)` | vector | A pair of axes' value, of length at most 1: across in `x`, up in `y`. |
| `gg.action.point(action, player?)` | vector or nil | Where a point's action has the player's pointer in the world, on the plane z = 0, at z 0. Nil before it first moved. |
| `gg.action.pressed(action, player?)` | number or nil | The player who moved the action from rest since the last tick, or nil. If several did, the lowest. Given `player`, that player if it did. |
| `gg.action.released(action, player?)` | number or nil | The player who brought the action back to rest since the last tick, or nil. If several did, the lowest. Given `player`, that player if it did. |

- `player` is 0 if left out. A player is 0 outside a session, else `Context::player`'s number.
- An action's changes are input, like UI presses.
  - Each reaches the tick after it. A recording keeps it, and both lockstep peers get both
    players'.
  - The value holds from change to change, so a tick reads it every time. The world keeps it, so a
    snapshot, a rollback and a lockstep joiner have it.
  - A press and its release between two ticks give both `pressed` and `released` in the next.
- A point's action is bound to the pointer (Rust's `Binding::Pointer`, an actions file's
  `kind: point, bindings: [[pointer]]`). It's where the cursor meets the plane z = 0 through the
  view: `gg.tile_seen` gives the tile drawn there, and `gg.tile_at` the tile on the ground plane.
  - The engine reads it as each frame starts, before the frame's ticks, so a camera moving under a
    still cursor moves it too. A stick standing in for the mouse moves it (Rust's
    `Context::set_stick_as_mouse`).
  - It's each player's own, read through their own camera, and carried like any action's change.
  - It stays where it last was while the cursor is grabbed or off the view. A headless run, which
    has no cursor, has none.
  - `gg.action.held`, `axis` and `axis2` read it as a pair of axes, and its `pressed` and
    `released` mean nothing.
- An action that never changed is at rest, as is a misspelled one.
- A development build checks each action a VM's scripts read, once, against the actions the layers
  share. A name none has warns `action.unknown` once, listing them. It checks once a layer has
  shared actions, so a headless run or a replay warns of none. A warning never feeds the world.
- A world brought back between ticks lets go of the run's player's actions at the next tick, like
  losing focus. That's after a restart, a restore from a snapshot, and the tool API's `stop`.
- Actions fed to `Actions::event` reach no script. Feed those that only move the run's own view
  there, such as a camera's.
- A call allocates nothing once its VM keeps the name ([names](#the-sandbox)).

```lua
local Player = gg.component("Player")
local Walk = gg.declare("Walk", {}, { on = "Player" })

function Walk.tick(entity, dt)
    entity[Player.heading] = gg.action.axis2("Steer")
    if gg.action.pressed("Jump") then
        entity[Player.jumps] += 1
    end
    -- Builds a wall on the tile under the pointer.
    local at = gg.action.point("Point")
    if at and gg.action.pressed("Build") then
        gg.set_tile(gg.tile_middle(gg.tile_seen(at)), "#")
    end
end

return Walk
```

## The sandbox

A VM has the base library, `coroutine`, `table`, `string`, `utf8`, `bit32`, `math`, `buffer` and
`vector`. A game's VM has `require` for [modules](#modules); a mod's goes without. Gone: `os`,
`io`, `debug`, `loadstring`, `getfenv`, `setfenv`, `newproxy`, `collectgarbage`, `gcinfo`,
`math.randomseed` and `vector.angle`. `math.random` draws from the
world's stream ([Math](#math)). Globals and libraries are read-only. A script's own globals freeze
once its chunk has run.

- **Same everywhere.** These rules keep results alike on every platform.
  - `^` is libm's `pow`, as `math.pow` is. So `x ^ 3` can differ from `x * x * x` in its last bits,
    the same way everywhere.
  - A NaN's sign and payload are the platform's. Only `buffer` and `string.pack` show them, as they
    write its bytes.
  - Library functions that make an integer of a number fail on a number past the integer's range
    or not finite. They are `string.sub`'s positions, `bit32`'s and `buffer`'s arguments, and
    `string.format`'s conversions.
  - `string.format` also fails on a float it would write as NaN or infinity.
  - `tostring` and `print` write a table, function, thread, buffer or userdata as its type's name,
    never an address.
- **`print(...)`** logs at info.
  - It writes its arguments as `tostring` writes them, between tabs.
  - It cuts at 4096 bytes with `[cut at 4096 bytes of N]`.
  - A mod's lines carry `"mod"`.
  - Past 32 lines a second of ticks, a mod's lines go unprinted and `mod.unprinted` warns.
- **Budget.** A call into a game's script takes at most 64,000,000 of Luau's interrupts. A mod's
  calls in a tick share 1,000,000.
  - A call is one entity's tick, or a chunk as it loads.
  - Interrupts come at each call, return and turn of a loop. A game's call also fails past
    1,000,000 of those, whatever each costs, so a loop that never ends fails as soon as a mod's.
  - Luau's own work pays too, by its size, as the engine's patch of Luau charges it. Each kind of
    work is priced so that a million interrupts of it last about as long as a million turns of an
    empty loop: some 2 ms in a release build, so a game's whole budget lasts some 130 ms. A rehash
    of a large hash part lasts far longer ([DEFECTS.md](DEFECTS.md)).

    | Work | Costs |
    | :- | :- |
    | a Lua function's code, as a call enters it, and a loop's body, at each turn | 3 interrupts for 8 instructions |
    | `pairs`' loop and `next`, which pass a table's empty slots | an interrupt for 16 slots passed |
    | `table.maxn`, `table.clear`, `table.clone` | the table's room: 3 interrupts for 16 slots, 3 for 32, and one for 4 |
    | `table.foreach` | 8 interrupts a pair, and its walk as `next`'s |
    | `<`, `<=`, `>` and `>=` of strings | 3 interrupts for 256 bytes compared past their first 64, paid in chunks before they're compared |
    | a string made a number: arithmetic on it, `tonumber`, a numeric `for`'s bounds, and a number a library function reads, such as a `utf8.codes` iterator's place, as often as the engine's checks and the function convert it | 3 interrupts for 8 bytes |
    | `..`, a `%*` or interpolated string's `__tostring` result, and the message `error`, `assert` or a wrapped coroutine adds where it was raised to | an interrupt for 16 bytes |
    | `...` given again, and values given or returned as another call's results, or copied so into a table, as `{...}` does | 3 interrupts for 16 values |
    | an error `pcall`, `xpcall` or a coroutine's resume catches | 1,400 interrupts |
    | each C call an error unwinds past as it's caught: a metamethod's, a library function's call of a Lua function | 400 interrupts, owed |
    | a rehash, as a write finds no free slot in a table's hash part: the slots it scans, the table's room for an integer key, the hash part's for another | an interrupt for 16 slots, owed |
    | each table an `__index` or `__newindex` chain passes through past its first metatable's | 2 interrupts, owed |

    - Work that the engine's own reads and writes of a table may also reach is owed: it's taken
      from the budget without failing there. A script's read or write of a table that owed fails
      past the budget once it's done, as does each value's move by `table.move`, `table.insert`
      or `table.remove`. So does the next call, return or loop turn.
    - A call pays for its callee's whole code as it enters, however little of it runs. So the
      calls of a mod's tick, which share one budget, spend it at their entries: 3,000 calls of a
      function of 1,000 instructions cost about 1.1 million interrupts, past the budget. A mod's
      chunk of more than about 2.7 million instructions can't load, as its entry alone costs the
      budget ([DEFECTS.md](DEFECTS.md)).
  - A library call pays for its work too, by its arguments' sizes, priced alike.

    | Work | Costs |
    | :- | :- |
    | `buffer.fill`, `buffer.create` | an interrupt for 256 bytes |
    | `buffer.copy`, `buffer.writestring` | an interrupt for 64 bytes |
    | `string.rep`, `string.sub`, `buffer.readstring`, `buffer.fromstring`, `buffer.tostring`, what `string.unpack` reads | an interrupt for 16 bytes made |
    | `string.lower`, `string.upper`, `string.reverse`, `utf8.len` | an interrupt for 2 bytes |
    | `string.pack`, `string.packsize` | an interrupt a byte; `string.unpack`'s format 2 |
    | a `utf8.codes` iterator's step | an interrupt for 4 bytes stepped over |
    | `string.find`, `string.match`, `string.gmatch`, `string.gsub`, `string.split`, `utf8.offset` | an interrupt for 4 steps, counted as they go (below) |
    | `table.unpack`, `string.byte`, `utf8.codepoint`, `select` | an interrupt a value |
    | `string.char`, `utf8.char`, `bit32.band`, `bor`, `bxor` and `btest`, `string.pack`'s values, `table.pack` | 2 interrupts a value given; `utf8.char` 3 |
    | `table.move`, `table.insert`, `table.remove`, `table.concat`, `table.find` | 2 interrupts a value moved, joined or passed; `table.concat` 16 more a number, and its strings and separators as made; `table.move`'s growth of its destination's array nothing more ([DEFECTS.md](DEFECTS.md)) |
    | `table.create` | an interrupt for 2 slots, or for 4 without a value |
    | `table.foreachi` | 8 interrupts a value |
    | `table.sort` of n values, with a comparator or of no strings | 2 interrupts for each of n·⌈log2 n⌉ comparisons; without a comparator, an interrupt a value read first; strings as below |
    | `string.format` | its text as `string.lower`; 32 interrupts a conversion, a float's 16 more for each power of ten of its magnitude, one for `%f` under 1, and one for each digit of its precision; its strings and `%*`'s `__tostring` output as made, `%q`'s 2 a byte |

  - The searches pay as they go, and fail where the budget runs out. So a call that finds its match
    early pays for little of a long text, and a loop that searches on from where its last match
    ended pays for each byte about once.
    - A pattern's match counts 4 steps for each place it tries, 2 for each item of the pattern it
      steps through, 7 for each back-reference (`%1` to `%9`), 3 for each byte of a set it scans for
      the set's end, and for each byte matched against a class 2 more than the class's bytes. `%b`
      counts half a step for each byte it scans. A copy, of a capture or into what `string.gsub`
      makes, and a back-reference's comparison count a step for 4 bytes, and each `%` of a
      replacement 4 more. A call of a replacement function counts 128, besides the function's own
      interrupts, and a read of a replacement table 32. A malformed pattern's error comes once
      what was counted is paid for.
    - `string.find` not asked to be plain reads its whole pattern to tell whether it holds special
      characters: a step for 2 bytes.
    - A plain find searches in linear time. Where the text is as long as what it seeks, it counts
      3 steps for each byte of that, then a step for each comparison and each place it moves to,
      however far. It seeks a byte alone as `memchr` does, in chunks that double from 32 to 4,096
      bytes: a step for each 16 bytes of the chunks it looks through, and a step for each 2 bytes
      up to the byte it finds.
    - `string.split` finds each separator as a plain find does. Each piece counts 24 steps, and its
      copy's.
    - `utf8.offset` counts a step for each byte it steps to or over.
  - `table.sort` with a comparator, or of a list of no strings, pays first for n·⌈log2 n⌉
    comparisons. Luau's sort makes about as many for values in random order: up to a tenth more on
    average, and up to about a quarter more for a few orders in a thousand. In its worst order it
    makes a few times as many.
  - `table.sort` of strings without a comparator sorts in the engine, which pays for each
    comparison as it's made: 4 interrupts, and an interrupt for each 64 bytes it compares, those
    the two strings share at their start and the first that differs. A string compared with itself
    compares no bytes. Putting the sorted strings back costs an interrupt a value. So a sort of long
    strings that differ early, or of a few repeated, fits a budget, and one of 2,000 strings in
    random order that share 4 KiB starts doesn't.
  - A list that mixes strings with other values fails, as Luau's sort fails it, in its first pass.
    Each comparison before then costs 14 interrupts, and its strings' bytes as above.
  - `string.unpack` pays for what it read, from where it starts to where its next read would
    start. One that fails, past the data's end or at a `z` without its zero, pays for the data
    from where it starts to its end, so a loop that catches such failures runs past its budget.
  - The engine's own functions pay for their arguments, before they read them, and for what they
    read of the world, from what it holds, so every peer pays alike, except for the work the list
    of unpaid work below names: making a tile world's `TerrainGen`'s maker and solving its sites
    are among it. The prices:

    | Work | Costs |
    | :- | :- |
    | the strings `gg`'s functions read, copy or name in an error: names, texts, paths | an interrupt for 8 bytes |
    | a string an entity's field is set to, which the world copies | an interrupt for 32 bytes |
    | each key and value of the tables `gg.send`, `gg.spawn`, `gg.add`, `gg.declare`, `gg.ui.set` and `gg.ui.list` read, and of `gg.tween`'s and `gg.play_sound`'s options, with their strings' bytes | 32 interrupts |
    | the room of those tables, their slots empty or not, paid before they're walked | 3 interrupts for 16 slots |
    | the room of a save's tables and `gg.post_job`'s and `gg.post_haul`'s options | an interrupt for 16 slots |
    | a newtype's value `gg.add` is given bare: its bytes, as names | an interrupt for 8 bytes |
    | a string given where a call reads a number, as `gg.fits`' sides, `gg.quat`'s angles, a cast's distance, and `math.random` and the `math` functions the engine gives in place of Luau's (`sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `sinh`, `cosh`, `tanh`, `exp`, `log`, `log10`, `pow`) do: its bytes, which it converts once | an interrupt for 2 bytes |
    | each value `print` is given | 32 interrupts, and its string's bytes, a printed line's at most |
    | each tile of `gg.fits`' footprint, at most 64 a side | 2 interrupts |
    | each tile of the room `gg.room_at` answers, or its grid's `room_most` for outdoors; twice for `gg.room_field`, which reads each | 2 interrupts |
    | the names a table of handles' error lists or counts, for a key it lacks: its type's and fields'; and the world's types', for a name `gg.component` lacks | an interrupt for 8 bytes |
    | the error for a type the world lacks, of `gg.each`, `gg.has`, `gg.add`, `gg.remove` and `gg.spawn`: the world's types it lists, and every type's fields it looks among for one of that name | an interrupt for 3 fields, and for 8 bytes: of the types' names, 4 more a type, and of the name for each field whose name is as long |
    | each table of handles `gg.component` and `gg.declare` make | 384 interrupts, and 96 a handle, a field's, and its name's bytes as names |
    | a string field's read, and the name `gg.item_name` gives | an interrupt for 16 bytes made |
    | each value `gg.data` makes, and `gg.load` of a save, `received`'s event and name, `removed`'s table of a component's last fields, each table `gg.contacts` and `gg.contact_events` make, and each field of a type `gg.add` and `gg.spawn` make at its default | 32 interrupts, and an interrupt for 16 bytes of text, a field's name included |
    | each of the entity's tweens `gg.tween` compares; each need `gg.need` and `gg.set_need` look among; each field `removed`'s table reads its handle by, and, for a type a reload changed since, each comparison of a sort of the type's fields and of a search among them for each field | an interrupt, and its names' bytes as names: of a tween, the type's and field's, compared with each |
    | each event of the tick a mod's type with `received` passes over, and each happening one with `crafted`, `arrived` or `job_done` does, which its walk pays first | an interrupt for 4 |
    | each item of a line `gg.belt_insert` and `gg.belt_take` reach | an interrupt for 4 items |
    | each entity `gg.each` sets in its array | 20 interrupts |
    | each named entity a `gg.find` checks its index against | an interrupt |
    | a sort of them by `gg.each` or `gg.find`, of n entities | 2 interrupts for each of n·⌈log2 n⌉ comparisons |
    | a `gg.find` the pass's last find checked, of n named entities, nothing changed since | 4 interrupts for each of ⌈log2 n⌉ halvings |
    | the bytes of names a sort by name may compare, at most every name's ⌈log2 n⌉ times for n names: `gg.find`'s sort of the named entities, and the sort of a type's fields a `removed` hook's table makes after a reload; and those a search may compare, the name sought once for each halving and once more | an interrupt for 64 bytes |
    | each step of `gg.find_path`'s search: a navmesh's column and cell looked at for an end, a polygon closed, a portal tried, a gate passed | 4 interrupts |
    | each swarmer `gg.nearest_swarmer` walks, and `gg.strike` three times; each `SwarmHit` or `SwarmKill` a strike sends | an interrupt; 32 interrupts |
    | each map, tile world and grid the tile and sand calls and the 2D casts look among, for each walk of them: one walk for the 2D casts, tile worlds alone, and for `gg.tile`, `gg.set_tile`, `gg.fits`, `gg.room_at`, `gg.floor`, `gg.field_at`, `gg.room_field` and `gg.sand`; two for `gg.set_floor` and `gg.add_field`; three for `gg.paint_sand` and `gg.carve` | 6 interrupts |
    | the bytes of a map's row `gg.tile`, `gg.set_tile` and `gg.fits` step over to a tile's column, up to 4 a character: once for `gg.tile`, three times for `gg.set_tile`, and for each tile of `gg.fits`' footprint | an interrupt for 4 bytes |
    | past a row's end, the map's every row, twice, which `gg.set_tile` reads for the widest; and its bytes, twice | an interrupt a row; an interrupt for 64 bytes |
    | each child of the map or tile world `gg.fits` fits a footprint on, which it reads for a footprint that stands there, counted no further than its budget pays for | 6 interrupts |
    | `gg.carve`: each map's rows in reach; the bytes of those rows it steps over, from each row's start; the bytes it may move, a row's for each tile in reach; each tile world's tiles in reach | an interrupt; an interrupt for 4 bytes; for 64 bytes; 2 interrupts a tile |
    | each entry of a legend or of a grid's materials a call reads: each legend `gg.carve` looks its tiles up in, a map's whose rows it reaches and every tile world's, once and 128 more, and whole for each tile it looks at; the legend `gg.fits` looks its footprint's tiles up in, once and 128 more, and whole for each tile of its footprint; the legend a temperature or fire of `gg.field_at` or `gg.room_field` reads, once and 128 more, and each character of its fields' matter, plus one a matter, for the tile, or for 128 and each tile of the room; each grid's materials `gg.paint_sand` looks its names up in, three times, and for each cell it changes, an entry for each 16 materials, which it looks at to wake the cells round it | an interrupt for 2 |
    | each word of a `TerrainGen`'s digest, which a call on a tile world reads to find its generator's maker: each of its numbers, its lists' and strings' lengths, and each byte of its strings; the tile world's for `gg.tile`, `gg.set_tile`, `gg.fits` and a temperature or fire of `gg.field_at` and `gg.room_field`, and every tile world's for `gg.carve` and the 2D casts | 2 interrupts |
    | `gg.paint_sand`: each grid's shapes; the bytes of its names its grids' materials may compare, in each of its three lookups, of the shapes of the grids it paints and of their names, once for each of the grid's materials, which it digests twice, and of the names a grid's making compares | an interrupt; an interrupt for 8 bytes |
    | each tile of a tile world a 2D cast reads on its way, paid once they're read | 2 interrupts |
    | each cell of `gg.paint_sand`'s grids in reach; where the paint makes a grid's cells, each cell, and each cell of each shape's bounds, a polygon's once for each of its points | 2 interrupts |
    | each prototype `data.extend` puts in `data.raw` | 160 interrupts |

  - Past the budget, the call fails: a chunk with `script.bad`, a tick with `script.error`.
    Those that pay for what they read of the world pay first, so a call past the budget changes
    nothing. A delivery to `received` or `removed` past it doesn't call the hook. A mod's type
    whose walk of the tick's events or happenings runs past the mod's budget hears none of them
    that tick.
  - A number given as a string reads as the number it is. Where a call reads a whole number, as
    `gg.fits`' sides are, a string of a fraction, such as `"1.5"`, fails as `1.5` does. Luau's own
    `math` functions, such as `math.floor`, pay for a string as a library function's number
    (above).
  - A tick's scripts find every `Sand` grid and every map a `TileGen` or `TerrainGen` generates
    made: they're made before the scripts run, as a frame shows them, so a headless run, a replay
    and every peer find them alike. A paint pays to make a grid only after a write of the same
    pass changed it, such as of its seed, size or shapes.
  - `gg.find_path`'s search stops where its budget runs out, and the call fails. A game's search
    sees every static collider where it is now. Of a mod's, a pass's first brings the navmesh up to
    date: later searches in the pass plan on the navmesh it left, though the mod moved a static
    collider since.
  - `gg.find` and `gg.each` pay as if what their VM keeps were made afresh at each pass of its
    scripts (a tick's, a chunk's): what a joiner's VM, a restored run or a rollback's rerun keep
    differs. A find pays for a sort of the named entities, unless the pass's last find checked
    them and no entity spawned, despawned, changed components or was renamed by a script since. A
    list pays for a sort, unless the pass listed the type, as one of its last 16 types, since such
    a change.
  - A mod's calls in a tick share one budget. As it loads, its data scripts share one, and its
    scripts' chunks another.
  - These still cost one interrupt at any size, or less than their work, so a loop of them can
    last far longer than its budget should ([DEFECTS.md](DEFECTS.md)). A game's can hang the run
    for minutes. A mod's ends at its deadline (below):
    - a table's reads and writes, `next`'s find of the key it's given, and a string's making, which
      walk the keys or strings that share a slot, as many as a mod can make share one;
    - the casts, whose search tests each collider the physics world gives it along the way, so a
      cast through a crowd of colliders tests each;
    - a table of handles that makes handles its VM hasn't made, each of which moves the VM's
      handles past its bits;
    - a mod's grant, which each call that checks it scans, so a grant of many capabilities costs
      each such call that many;
    - the walks of the tick's events and happenings by a game's types with `received`,
      `crafted`, `arrived` or `job_done`, which pass over each, a mod's included: only a mod's
      types pay for their walks;
    - the world's tables, each of which a call walks to count a kind's entities, as the engine
      walks them to find those entities: empty tables too, and a mod's k own types can make up to
      2^k of them;
    - a map, tile world or grid's parents, which the tile and sand calls walk to place it,
      however deep it is;
    - a tile world's generator's maker, which a call makes where the process keeps none of that
      generator, learning each site's example: it keeps the last 8 asked for, and `gg.carve`
      and the 2D casts make every tile world's;
    - a site of a tile world's `TerrainGen`, which `gg.tile`, `gg.set_tile`, `gg.fits`, `gg.carve`
      and the 2D casts solve, at a plain tile's price, where they read a tile of it the maker
      hasn't solved: the maker keeps 1,024 solved sites, then forgets them all.
- **Deadline.** A mod's calls in a tick take at most 1 s by the clock, or 10 s in a build with
  debug assertions, which runs scripts about ten times slower. A mod that pays for its work never
  nears it.
  - Past it, the call under way fails, even inside a `pcall`, and the mod is off for the rest of the
    run: no hook of it runs again. `mod.deadline` warns once, naming the mod and the tick.
  - Its components, its types and its data stay as they are. Other mods run on.
  - The clock is read at some interrupts and as some engine and library calls return, more often
    once a tenth of the deadline has gone. So a call that takes long isn't cut short, and a mod may
    make up to 64 calls more, or spend 1,024 interrupts, before it's off.
  - Clocks differ between runs, so a lockstep or rollback peer leaves its session as that tick ends,
    and plays on alone (`net.mod_deadline`). It can't host or join again until the game starts again
    (`net.mod_off`). A server and a client play on without the mod, and the server's states correct
    its clients.
  - A recording notes it, and a replay stops before that tick (`replay.deadline`). A replay, a
    `--sync-test` run and a mod's load have no deadline.
- **Memory.** A game's VM holds at most 1 GiB. A load of mods has a separate 1 GiB across its
  VMs. An allocation past a VM's limit fails. The world is counted separately.
  - The shared data VM gets 64 MiB. In load order, the first eight accepted mods get 64 MiB
    each for control scripts. Each later mod gets 8 MiB. Refused mods take no place.
  - An engine call's error is a string in the VM, so the limit counts it. Its message names a
    script's strings, the types and fields scripts declare, and the path of a file loading or past
    its budget by their first 64 bytes. A list in it shows the names that fit in 2 KiB. A mod's
    errors name the mod whole, at most 128 bytes.
  - A VM keeps each field's handle its scripts reach as long as it lives, with one copy of each
    field's name a type's handles share, and one list of each type's names for its tables of
    handles. These lower the limit as they're made.
- **Spawns.** A mod's calls in a tick spawn at most 512 entities together across `gg.spawn`,
  `gg.post_job` and `gg.post_haul` (`mod.spawns`). A game's own scripts have no spawn cap.
  - A prefab's instance counts every entity in its tree. Where an instance would pass 512, the
    whole instance is undone and no spawns remain for that tick.
  - Calls refused before they spawn take none of the 512, and the next tick starts at 512 again.
- **The world.** What a mod's scripts put in the world fails past 1 GiB of world, as
  `script.world_full`, the way a call past the budget fails. A game's own scripts put in what they
  like, as Rust code does.
  - A mod's run measures the world from its content as it first adds to it: entities, components,
    events, saves, tile edits, fields' chunks touched (16 KiB each), the types scripts declared, and
    the sounds, music and scene change the tick asked for.
    - Each table of the world counts 256 bytes and 128 a column, empty or not. A table keeps room
      for the most rows it held lately. Once the tables' room passes 64 MiB together, every 8
      ticks a table that held at most a quarter of its room keeps room for twice its rows.
    - Each 2D body, collider, character controller and joint counts 1 KiB beside its component for
      what the physics engine keeps of it, and each 3D one 2 KiB.
    - A script's components that left their entities count their fields until the script's
      `removed` takes them.
  - The measure counts the most the engine makes of these types beside their fields: a sand grid's
    cells, a belt's room for items, the chunks a tile world or path grid keeps, and a generated
    map's tiles at 4 bytes each.
    - An emitter counts a volley of `count` for each of its bullets' `ticks`, or 640 volleys of
      bullets that fly until they hit (`ticks` 0). It fires no volley past that many of its bullets
      alive. Its bullets count by their `Fired`, which scripts read but can't give, write or take
      away, so a bullet a mod stops, parents or strips of its `Bullet2D` still counts. Its bullets
      count again as they fly, so the world counts them alive and to come, up to twice what can be
      alive.
    - A spawner keeps the world's swarmers, or the instances of the spawners' prefabs where those
      are more, to its `most`, and so does each spawner its instances hold. Each instance keeps its
      `PrefabRoot`, which scripts can't take away, so a spawner whose instances hold no `Swarmer2D`
      or lose theirs still stops at its `most`. So it counts each prefab they spawn at the most
      `most` of its spawners, or, where that's less, as many of the largest instance as the most of
      all their `most`s. A prefab whose spawners spawn it again counts so too. A spawner keeping
      none counts nothing.
    - A swarmer counts what its `drop` makes as it dies: an instance of the prefab, with what that
      instance's swarmers drop and its spawners make. So does a spawner's instance as its spawner
      counts it. A death of a spawner's instance drops its prefab only while the world holds fewer
      than 65,536 instances of it, or than the most `most` of that instance's spawners where that's
      more. Drops past the spawners' `most` count once they lie.
    - Each spawner counts apart, so a spawner in a spawned instance counts what it spawns again: a
      hive of K spawners alive, each keeping M swarmers, counts K times M instances.
  - Each call counts what it adds before copying it: entities, components and their defaults, texts
    set, events, saves, tweens, clips played, sounds and music by name, a scene change's path, a
    strike's events, tiles set or carved, floors laid, jobs and belts' items. A text counts what it
    makes, so sand's cells count the grid their text calls for. A tile set past a map's row's end
    counts the spaces it fills the row out with. A call that moves an entity to another table,
    `gg.add`, `gg.remove`, a rider, `gg.sleep`, `gg.tween` or `gg.play`, counts that table where
    none holds those types yet, and a spawn counts the tables it made.
  - What a call made past that count, such as a prefab's instance or the room a number calls for,
    counts once made. Where that takes the world past the bound, the call is undone and fails.
  - A call the bound refuses leaves its count out. A call counted that then fails for another
    reason, such as `gg.play` of a clip the entity lacks or `gg.add` of a component it has, keeps
    its count for the run. So does a count of what a call made, though the call is undone. So the
    run's later calls fail before they copy.
  - These calls count nothing, so they pass even where the world has no room:
    - a text that makes no more than the field holds, a number that makes no more, and a save no
      larger than the one it replaces;
    - `gg.set_floor` taking a floor up, by nil or a space, or laying one over another, and a tile
      set where a tile world's tile is changed already, which replaces the change or takes it back;
    - calls that only take away, such as `gg.despawn`, `gg.belt_take`, and `gg.remove` to a table
      made already.
  - A carve counts the most it could add. So with a tile world, it fails where the world has no
    room, though it would only take edits away. So does a `gg.remove` whose entity would move to a
    table none holds yet.
  - These moves to a table count nothing first, so the next run's measure counts the table:
    `gg.wake`, a rider's removal, and the engine taking away a finished tween or `Asleep`. Each
    takes away what a counted call gave, so a run makes at most about as many tables again as it
    counted.
  - The counts above read only integers, text and prefabs, which tweens don't ease.
  - The world counts once, whatever a `Rewind` keeps. A `Rewind`'s copies count at most 1 GiB
    together, and the oldest go past it, alike on every peer. A copy counts its content without
    what the engine may make later, the slots entities left, and a constant for the rest of the
    world it holds. So a `Rewind`'s fields count as any component's: a mod's `Rewind`, a raise of
    its seconds and a tween of them pass as other writes do.
  - A script's declared fields and defaults count as it loads. Past the bound, it's refused with
    `script.world_full`.
  - What the world frees counts at the mod's next run.
  - Other things the engine makes count only once made, or not at all ([DEFECTS.md](DEFECTS.md)).
    - A fog's explored tiles grow to its map's size, counted once made. The world's navmesh isn't
      counted.
    - A tick resolves at most 1,024 hits of fighters' boxes, the rest waiting for the next tick,
      and a swing strikes at most 256 entities. The hits' events count once sent.
- **Garbage.** It is collected at set points between calls, not by Luau's clock, so weak tables
  hold alike everywhere.
- **Names.** A VM keeps up to 1024 names that scripts give calls taking one: components, UIs, their
  data and nodes, actions, sounds and parameters. A call naming a kept name allocates nothing.
  - Past 1024, each call naming another allocates its text, and `script.names` warns once.
  - Names built as the game runs, such as `"Wave " .. n`, each take one.
  - A script's load or reload lets every kept name go, so renamed ones don't fill the VM.
- **Debugging.** A development build serving the tool API debugs scripts: breakpoints by path and
  line, pauses and steps. Debugging doesn't change what runs.

## Mods

A mod is a folder in the game's per-user `mods` folder, or in the folder `--mods` names. It holds
`mod.ron` and the `.luau` scripts it lists, as source:

```ron
(
    name: "smelting",
    version: "1.0.0",
    game: "Shards",
    capabilities: ["read:Shard", "write:Sprite"],
    dependencies: ["base"],     // optional: mods it loads after
    data: ["data.luau"],        // optional: its data stage's scripts
    scripts: ["control.luau"],  // optional: its scripts
)
```

A mod loads in two stages, as Factorio's do: its `data` scripts declare prototypes, and its
`scripts` run in the game.

- A mod's `name` is at most 128 bytes, because its errors and its lines in the log name it. The
  manifest's checks name a mod, and quote what its manifest gives, by their first 64 bytes. A
  manifest that doesn't read shows RON's error by its first 512 bytes.
- Mods load after the mods their `dependencies` name, and otherwise in the order of their names.
- A mod is kept to its `capabilities`: `read` and `write`, of the whole world or of one type
  (`read:Shard`).
  - Shards allows `read:Shard` and `write:Sprite`. The showcase allows `read:Belt` and
    `write:Belt`. Both refuse a manifest that asks for whole-world `read` (`mod.ungranted`).
- The game must register its Rust component types before it loads mods (`ecs.registered_late`).
- A game may ship mods in its code (`GameMod`), which load before those installed. The showcase
  ships `games/showcase/mods/factory`: its factory's recipes and machines, and a sink.
- Mods load as the run starts, so an edit of a mod reaches the game at its next start. A mod that a
  restart from a snapshot refuses loads as the snapshot held it, with a warning of the refusal's
  code. So the world keeps the mod's components. The other mods load from their files, or as held
  too where one of them fails beside it. A mod taken out stays out.
- A run that a mod hangs ends itself (`engine.hung`): after a tick of 15 s, minutes of ticks of over
  2 s each, or a load of mods of 30 s. Builds with debug assertions give 5 times as long. A player's
  game then starts again.
- A player's game that crashed, hung or was killed while installed mods ran asks about them in a
  message box at its next start. Mods the player starts without are held: each is refused with
  `mod.held`, and the next start asks again.
  - Where nobody answers, the mods are held for that run only. That's so on Linux without `zenity`,
    which shows the box.
  - `mods-in-play.ron`, beside the `mods` folder, names the mods. Development builds, headless runs
    and servers hold none.

### The data stage

Every mod's `data` scripts run first, in load order, in one VM of their own. Each sees the global
`data`:

- `data.raw[kind][name]` is a prototype, a table. A kind is any name: the engine reads `item`,
  `recipe` and `machine`.
- `data.extend(list)` puts each prototype of `list` in `data.raw` by its `type` and `name`,
  replacing one of the same.

A later mod reads and changes what earlier ones left:

```luau
-- base/data.luau
data.extend({
    { type = "item", name = "ore", color = vector.create(0.8, 0.5, 0.25) },
    { type = "item", name = "plate" },
    { type = "recipe", name = "plate", time = 0.8, inputs = { ore = 1 }, outputs = { plate = 1 } },
    { type = "machine", name = "smelter", power = 60, recipes = { "plate" } },
})
-- smelting/data.luau, depending on base
data.raw.recipe.plate.time = 0.4
```

- **Values.** A prototype's values are booleans, finite numbers, strings, vectors, and tables of
  those, nested at most 16 deep. A table is a list (keys 1 to its length) or keyed by strings.
- **Size.** The data holds at most a million values, tables and prototypes included, and 64 MiB of
  strings, keys included. A table or string held in two places counts twice. A table's room, its
  slots empty or not, counts a value for each 16 slots once a read, as the read passes each. The
  mod whose data passes either fails with `data.bad`.
- **The engine's kinds.** These keys are checked; other keys are the game's.

  | Kind | Key | Holds |
  | :- | :- | :- |
  | `item` | `color` | a vector: its color on belts |
  | `recipe` | `time` | seconds above 0, at a machine's speed of 1 |
  | `recipe` | `inputs`, `outputs` | at most 4 items' names, each to a whole count from 1 to 65535 |
  | `machine` | `power` | the power it draws as it crafts, a whole number from 0 |
  | `machine` | `speed` | how fast it crafts, above 0; 1 if absent |
  | `machine` | `recipes` | a list of the recipes' names it crafts |
  | `machine` | `fields` | what it trades with the fields of the tile world it's on as it crafts, through its `FieldSource`: `temperature`, `gas` and `liquid`, each to a second's rate, below 0 to take, or to a table of `rate` and `floor`, the value taking leaves |

- **Sandboxed.** Each mod's data scripts share one interrupt budget. All mods share the data VM
  and have no world. A call that would change the world fails with `script.loading`,
  one needing a capability with `mod.ungranted`, and `gg.declare` with `data.bad`.
- **Frozen.** What `data.raw` holds when every mod's data has run is frozen as the run's data.
  Nothing changes it until the game loads mods again.
- **Digested.** The data's digest is in each lockstep hello and server hello. A host refuses a
  peer whose data differs, as it refuses another build. So a joiner needs mods declaring its host's
  data installed. A joiner whose mods declare no data still joins, and runs its host's mods.

A mod whose data fails is refused, with the mods that depend on it, and the stage runs again
without them. `data.bad` names the mod and the key.

Broken mods don't take down working ones: after each refusal, the load goes on with the mods left.

- A refusal runs the load again only if the refused mod, or a mod refused with it, lists data
  scripts. Without them, the data stays as it was, and the load goes on.
- Those reruns spend at most 16 budgets together, however many they are. A mod's stage in a rerun
  gets what they have left, if less than a budget.
- After each mod with data scripts, the engine reads all of `data.raw`. A load's reads, in all its
  runs, make at most 16 full reads' values and strings together: 16 million values and 1 GiB of
  strings. A mod without data scripts leaves the data unread.
- Past either, every installed mod left is refused with `mod.budget`: those the load hasn't
  settled, and those its last run had loaded, because they read data of mods now refused.
- The game's own mods (`GameMod`) then load again without those installed, as if none were. They're
  refused with `mod.budget` only if that load passes either too. The run then has no mods.
- A refused mod's component types go with it, so a later mod may declare their names, and can't ride
  on them.
- Each file compiles once a load, however many times the load runs it. Its bytecode is kept by
  its mod and its path, so two mods' files never share it, and a refused mod's goes.
- A load compiles at most 16 MiB of its mods' files together, the game's own mods' first. A mod
  whose files would pass that is refused with `mod.budget`, and later mods that fit still load. An
  installed mod whose files' sizes would pass it isn't read. Each byte read of a mod's files
  takes its part, though the mod is refused, such as for a file that isn't UTF-8 or for another
  game's.
  Compiling takes about a second at most, on the main thread ([DEFECTS.md](DEFECTS.md)).

### Reading data

Any script, a game's or a mod's, reads the frozen data. These calls need no capability, and work in
a chunk too.

| Call | Returns |
| :- | :- |
| `gg.data(kind, name)` | prototype `name` of `kind`, as a new read-only table, or nil |
| `gg.data(kind)` | every prototype of `kind`, by name, as a new read-only table |
| `gg.item_kind(name)` | the kind number of item `name` on a belt, or nil: its place among the items in name order, from 0 |
| `gg.item_name(kind)` | the name of the item of kind number `kind`, or nil |

`gg.data` makes its tables as it's called, so read prototypes in a chunk and keep them.

An item's number changes as the data gains or loses an item, such as by a mod a player installs. So
a scene whose belts, stocks or workers hold items lists their names, by number, in an `ItemNames`:
`ItemNames: (["ore", "plate"])`. As each tick starts, the engine renumbers them, the looks in
`ItemLooks` and the names themselves to the data's numbers. An item the data no longer declares
stays, with no recipe that takes it, and warns `items.gone`. Keep an item's name, not its number, in
a script's own fields and in `gg.save`.

### Control

A mod's `scripts` are game scripts in a VM of the mod's own.

A mod is refused with a warning, and the game runs without it, for:

| Refused | Code |
| :- | :- |
| a manifest that doesn't read, is past 1 MiB, or lists a file twice or more than 256 files | `mod.bad` |
| a dependency not installed, refused, or depending back on it | `mod.dependency` |
| data that doesn't read | `data.bad` |
| files that can't be read, or scripts past 16 MiB together | `mod.unreadable` |
| running as the game last ended badly, unless the player starts with it | `mod.held` |
| scripts past 16 MiB together, from a snapshot, a recording or another run | `mod.bad` |
| files that would take the load's past 16 MiB together | `mod.budget` |
| mods past a load's 64th, whose one warning names the first | `mod.bad` |
| the load's reruns spending 16 budgets, or its reads of the data passing 16 full reads, before it settled the mod; a game's own mod, only in a load without those installed | `mod.budget` |
| a script path that isn't a `.luau` file's inside the folder | `mod.bad` |
| a name past 128 bytes, or one another mod has | `mod.bad` |
| a capability of the tool API's | `mod.bad` |
| a capability there isn't | `grant.unknown` |
| another game's manifest | `mod.wrong_game` |
| more than the game grants, or a chunk reaching past what it asked for | `mod.ungranted` |
| a script declaring a type another script has | `reflect.name_taken` |
| any failure of a script's load | that failure's own |

What a mod's scripts need:

| Call | Needs |
| :- | :- |
| `gg.component(T)` | `read` or `write` of `T` |
| `entity[T.f]` read, write | `read:T`, `write:T` (write doesn't read) |
| `gg.declare` | nothing: its types are its own, read and write; `on = T` needs `read:T`; a name another script has is `reflect.name_taken` |
| a `received` hook | `read` of the whole world, because events tell of every entity sent one, with values of any type; without it, the hook never runs |
| `last.position` in a `removed` hook | `read:Transform`; without it, `last` has no `position` |
| `gg.add`, `gg.remove` of `T` | `write:T` |
| `gg.teleport` | `write:Transform` |
| `gg.spawn` | `write` of some type, and of each type it gives; with no components, under a `parent`, or of a `prefab`, `write` of the whole world |
| `gg.despawn` | `write` of the whole world |
| `gg.send` | `write` of the whole world, because the game's scripts receive it |
| `gg.change_scene`, `gg.open_level`, `gg.restart_level`, `gg.leave_level`, `gg.roll_credits`, `gg.unlock_level`, `gg.set_unsaved` | `write` of the whole world, because the level is every script's |
| `gg.set_time_scale` | `write` of the whole world, because the scale paces every script's ticks |
| `gg.time_scale`, `gg.srgb`, `gg.hex` | nothing |
| `gg.data`, `gg.item_kind`, `gg.item_name` | nothing: data is every mod's to read |
| `gg.belt_front`, `gg.belt_count` | `read:Belt` |
| `gg.belt_insert`, `gg.belt_take` | `write:Belt` |
| `gg.sleep`, `gg.wake` | `write:Asleep` |
| `gg.post_job` | `write:Job` |
| `gg.post_haul` | `write:Job`, `write:Haul`, `read:Stock` and `read:Transform` |
| `gg.cancel_job` | `write:Job`, and `write` of each other type its entity has, because it despawns it |
| `gg.job_at` | `read:Job` |
| `gg.need` | `read:Needs` |
| `gg.set_need` | `write:Needs` |
| a `crafted`, `arrived` or `job_done` hook | `read:Machine`, `read:Belt` or `read:Job`: without it, the hook never runs |
| `gg.cast_ray`, `gg.cast_sphere`, `gg.cast_box`, `gg.cast_capsule`, `gg.cast_ray_2d`, `gg.cast_circle_2d`, `gg.cast_box_2d`, `gg.find_path`, `gg.contacts`, `gg.contact_events` | `read` of the whole world |
| `gg.each(T)`, `gg.has(entity, T)` | `read:T` |
| `gg.find` | `read:Name` |
| `gg.play_sound`, `gg.play_music`, `gg.set_volume`, `gg.rumble` | nothing: what plays never feeds the world |
| `gg.save`, `gg.quit` | `write` of the whole world, because the game's scripts load the saves, and the run ends for every script |
| `gg.load` | `read` of the whole world, because the game's scripts save |
| `gg.ui.set`, `gg.ui.list`, `gg.ui.focus`, `gg.ui.show`, `gg.ui.of`, `gg.ui.pressed`, `gg.ui.pressed_item`, `gg.ui.changed` | refused: no grant reaches the game's UIs |
| `gg.action.held`, `gg.action.axis`, `gg.action.axis2`, `gg.action.point`, `gg.action.pressed`, `gg.action.released` | refused: no grant reaches the game's input |
| `math.random` | nothing |
| `gg.tween` | `write:T` of the field's type, and `write:Tweens` |
| `gg.play` | `write:AnimationPlayer` |
| `gg.carve` | `write:TileMap`, and `write:TileWorld` in a world with a `TileWorld` |
| `gg.set_param` | `write:AnimationStates` |
| `gg.tile` | `read:TileMap`, and `read:TileWorld` in a world with a `TileWorld` |
| `gg.set_tile` | `write:TileMap`, and `write:TileWorld` in a world with a `TileWorld` |
| `gg.tile_at`, `gg.tile_middle` | nothing: they read nothing of the world |
| `gg.tile_seen` | `read:TileWorld` in a world with a `TileWorld` |
| `gg.floor` | `read:TileWorld` in a world with a `TileWorld` |
| `gg.set_floor` | `write:TileWorld` in a world with a `TileWorld` |
| `gg.fits` | `read:TileMap`, and `read:TileWorld` in a world with a `TileWorld` |
| `gg.room_at` | `read:TileMap` and `read:PathGrid`, and `read:TileWorld` in a world with a `TileWorld` |
| `gg.field_at` | `read:TileFields`, and `read:TileWorld` in a world with a `TileWorld` |
| `gg.add_field` | `write:TileFields`, and `read:TileWorld` in a world with a `TileWorld` |
| `gg.room_field` | `read:TileFields` and `read:PathGrid`, and `read:TileWorld` in a world with a `TileWorld` |
| `gg.sand` | `read:Sand` |
| `gg.paint_sand` | `write:Sand` |
| `gg.clock` | `read:Clock` |
| `gg.set_clock` | `write:Clock` |
| `gg.strike` | `write:Swarmer2D` |
| `gg.nearest_swarmer` | `read:Swarmer2D` |

A call without what it needs fails with `mod.ungranted`, naming the capability.

- In a tick, the code shows as the `cause` of the tick's `script.error`.
- In a chunk, it refuses the mod.

A mod reaches the game's entities through its own component riding on the game's. A run's mods go
whole into snapshots and recordings, each granted no more than its game grants. A mod's limits are
in [the sandbox](#the-sandbox).

## Editors

luau-lsp, Luau's language server, types scripts by
[gg-api's definitions](../crates/gg-api/src/gg.d.luau) of the calls on this page.

- `gg run` writes a game's copy, `gg.d.luau` beside its `project.ron`, as the game starts. `gg types
  --luau` writes it again, as after a script declares a new component. Git ignores it.
- The copy types `gg.component("Shard")` by the fields of `Shard`, any component type the game
  has. It types `gg.declare("Spin", ...)` by the fields and hooks of `Spin`, a type a game's script
  declared. Another name gets a table of any handles.
- A game's `.luaurc` makes its scripts `strict`, where a misspelt field or hook is an error. A
  `nonstrict` script doesn't check them.
- A game's `.vscode/settings.json` sets VS Code's luau-lsp: standard Luau, typed by `gg.d.luau`.
  `gg new` writes all three files.
- `entity[handle]` reads as `any`: a handle doesn't carry its field's kind. An entity is typed as a
  table keyed by handles.
- `vector` is four-wide and has no `angle`, as the engine's. luau-lsp still knows the libraries
  the sandbox removes, such as `os`.

The unit test `luau::reference` checks that the definitions declare each key of `gg` and `vector`
the VM has, and no other.

## Diagnostics

Each has a stable `code` and names its subject. The scripts' own:

| Code | When |
| :- | :- |
| `script.unreadable` | a script file or a folder of scripts can't be read, or a script isn't a regular file or isn't UTF-8 |
| `script.header` | the text sets `--!optimize` or `--!native` (`@native` is ignored, not refused) |
| `script.bad` | it doesn't compile, fails as its chunk runs, declares none or two components, returns other than its component, or has a bad hook or field; a module declares a component |
| `script.state` | a function assigns a local of the chunk, or the chunk keeps a coroutine, a buffer, a `string.gmatch` iterator, or a function that assigns a local it holds |
| `script.vm` | Luau can't start, its bytecode can't be read, or a chunk keeps a function of a chunk the VM didn't run, which only an engine bug gives |
| `script.renamed` | a reload declares another component name |
| `script.unknown` | a save of a script at a path no layer loaded, nor a folder holding it |
| `script.no_module` | `require` names a module not there, or by a path not starting `./` or `../` |
| `script.module_cycle` | modules require each other |
| `script.loading` | in a chunk, a call that changes the world (field writes included) or the scene, plays a sound or music, sets a volume, shakes a gamepad, sets or reads the time scale, sets or reads a UI, reads an action, draws a random number, saves, loads or quits, or reads or sets the clock |
| `script.bad_argument` | an argument of the wrong kind to `gg.spawn`, `gg.despawn`, `gg.send`, `gg.add`, `gg.remove`, `gg.teleport`, `gg.alive`, `gg.each`, `gg.has`, `gg.find`, `gg.tween`, `gg.play_sound`, `gg.play_music`, `gg.set_volume`, `gg.rumble`, `gg.change_scene`, `gg.open_level`, `gg.unlock_level`, `gg.set_unsaved`, `gg.set_time_scale`, `gg.srgb`, `gg.hex`, `gg.save`, `gg.load`, `gg.strike`, `gg.paint_sand`, `gg.ui`'s or `gg.action`'s calls, `gg.set_tile`, `gg.tile_middle`, `gg.set_floor`, `gg.set_clock`, the [factory and colony calls](#factories-and-colonies); a key of `entity[...]` that isn't a field's handle; bounds `math.random` refuses; or an axis or angle `gg.quat.from_axis_angle` refuses |
| `script.bad_option` | an unknown option of `gg.spawn`, or an unknown option or one of another kind of `gg.tween`, `gg.send`, `gg.play_sound`, `gg.post_job` or `gg.post_haul` |
| `script.bad_saves` | warn: the saves' file can't be read, or doesn't read as saves |
| `script.unsaved` | info, once a run and again after a restart in place: the scripts saved, but the run writes no saves file, because its world came from a lockstep host or a server |
| `script.names` | warn, once until a script loads: the scripts gave more names than their VM keeps, so calls naming more allocate |
| `script.error` | warn, once per script until it reloads: a hook failed. Carries `script`, `entity` and `cause`; `cause` is the code of the engine's error the hook failed with |
| `script.world_full` | a mod's call, or its rider taking its default, would add to the world past 1 GiB, as [the sandbox](#the-sandbox) measures it; or a mod's script declares defaults past it as it loads. In a tick, it's the `cause` of the `script.error` |
| `script.field_reset` | warn: a reload changed a field's kind, so each takes its default |
| `script.unanimated` | warn, once a VM: scripts started a tween, a clip or a parameter change, and no layer has stepped the world's animation |
| `mod.bad`, `mod.unreadable`, `mod.held`, `mod.wrong_game`, `mod.ungranted`, `mod.dependency`, `mod.budget` | a mod's refusals, as above |
| `data.bad` | a mod's data stage: a data script failed or declared a component, or its data doesn't read, naming the mod and key |
| `mod.spawns` | a mod's calls in a tick spawned past 512 entities ([the sandbox](#the-sandbox)). In a tick, it's the `cause` of the `script.error` |
| `mod.unprinted` | warn: a mod printed past 32 lines in a second of ticks |
| `mod.deadline` | warn: a mod's calls in a tick ran past their deadline by the clock, and the mod is off for the rest of the run. Carries `mod` and `tick` |
| `grant.unknown` | a manifest asks for a capability there isn't |

A script's `pcall` gets an engine call's error as a string, `path:line: [code] message`: the
script and line that called, the engine's code, and its message, without a traceback. mlua's
errors reading an argument are `script.bad_argument`. A call past its budget, or a mod's past its
deadline, names its line and no code, as an interrupt's error does. A hook that fails warns
`script.error`, whose `cause` is the code in its error's text. A script raising such a text itself
can set it.

The engine's errors that reach a script through a call keep their codes:

- `ecs.no_entity`, `ecs.registered_late`, `asset.no_prefab`, `mod.ungranted`, `mod.spawns` and
  `script.world_full`;
- `animation.no_clip`, and the other `animation.*` of `gg.tween`, `gg.play` and `gg.set_param`;
- `reflect.*`: `reflect.wrong_kind`, `reflect.out_of_range`, `reflect.not_normalized`,
  `reflect.read_only`, `reflect.no_field`, `reflect.unknown_type`, `reflect.no_default`,
  `reflect.has_component`, `reflect.missing_component`, `reflect.name_taken`.

The run warns of names scripts read that nothing has, once each: `ui.no_ui` and `ui.no_node` for
[a game's UI](#a-games-ui), and `action.unknown` for [actions](#actions).

`Script reloaded` (`script.reloaded`) and `Mod loaded` log a script's life, at info.
