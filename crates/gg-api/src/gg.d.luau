--- GGEngine's Luau API, for luau-lsp: docs/LUAU.md is the reference.
---
--- `gg types --luau` writes a game's copy, which types `gg.component` and `gg.declare` by the
--- game's component types. luau-lsp checks fields' names only in `--!strict` files.

--- A field's handle, from a `gg.component` or `gg.declare` table: a key of `entity[...]`.
declare extern type Field with
end

--- An entity: `entity[handle]` reads and writes its fields. `gg.entity` is no entity.
---
--- It is light userdata, typed as a table because luau-lsp's checks pass an extern type's indexer
--- to no function that indexes its argument.
type Entity = { [Field]: any }

--- A component's field handles, by field name.
type Handles = { [string]: Field }

--- What a script's `removed` hook gets: the fields as they were, and where the entity was.
type Last = { position: vector, [Field]: any }

--- A component's field defaults, by field name: a number, a boolean, a vector, a string or
--- `gg.entity`.
type Defaults = { [string]: number | boolean | vector | string | Entity }

--- `gg.declare`'s options: `on` rides the component on that type.
type DeclareOptions = { on: string }

type Tick = (entity: Entity, dt: number) -> ()
type Added = (entity: Entity) -> ()
type Removed = (entity: Entity, last: Last) -> ()
type Received = (entity: Entity, name: string, event: { [string]: any }) -> ()
type Crafted = (entity: Entity) -> ()
type Arrived = (entity: Entity, kind: number) -> ()
type JobDone = (entity: Entity, worker: Entity) -> ()

--- A script's component: its field handles, and the hooks the script assigns.
type Component = {
    tick: Tick?,
    added: Added?,
    removed: Removed?,
    received: Received?,
    crafted: Crafted?,
    arrived: Arrived?,
    job_done: JobDone?,
    [string]: Field,
}

--- A contact, as `gg.contacts` lists it.
type Contact = { other: Entity, sensor: boolean }

--- A contact that started or stopped, as `gg.contact_events` lists it.
type ContactEvent = { other: Entity, sensor: boolean, started: boolean }

--- `gg.send`'s options: `after` delays the event by seconds.
type SendOptions = { after: number? }

--- `gg.play_sound`'s options: a volume and a pitch, each 1 if not given.
type SoundOptions = { volume: number?, pitch: number? }

--- What `gg.save` keeps and `gg.load` returns: booleans, numbers, vectors, strings and tables.
type Save = { [any]: any }

--- `gg.tween`'s options.
type TweenOptions = {
    curve: ("Linear" | "Sine" | "Quad" | "Cubic" | "Back" | "Elastic" | "Bounce")?,
    ease: ("In" | "Out" | "InOut")?,
    playback: ("Once" | "Loop" | "PingPong")?,
    delay: number?,
}

--- What a name of a UI's data holds. A string names an image too, and a vector is a linear color.
type UiData = number | boolean | string | vector

--- An item of a UI's list: the key that tells it from the others, and its fields.
type UiItem = { key: number | string, [string]: UiData }

--- Sets a name of a UI's data, or each name of a table.
type UiSet = ((ui: string, name: string, value: UiData) -> ()) & ((ui: string, values: { [string]: UiData }) -> ())

--- `gg.ui`'s setters for one player's run (`gg.ui.of`).
type UiSetters = {
    set: UiSet,
    list: (ui: string, name: string, items: { UiItem }) -> (),
    focus: (ui: string, node: string) -> (),
    show: (ui: string, shown: boolean) -> (),
}

--- The world's clock as `gg.clock` reads it: `hours` has its fraction, and `daylight` is a color.
type Clock = {
    day: number,
    hour: number,
    minute: number,
    hours: number,
    weekday: string,
    season: string,
    day_of_season: number,
    daylight: vector,
}

--- `gg.post_job`'s and `gg.post_haul`'s options.
type JobOptions = { priority: number?, work: number?, touch: boolean?, ["repeat"]: boolean?, grid: Entity? }

--- A prototype of mods' data, read-only: a table of booleans, numbers, strings, vectors and tables.
type Prototype = { [string]: any }

--- The engine's calls.
declare gg: {
    --- A read-only table of component type `name`'s field handles.
    component: (name: string) -> Handles,
    --- Declares this script's component, in its chunk, and returns its handles.
    declare: (name: string, fields: Defaults, options: DeclareOptions?) -> Component,
    --- No entity: a field's default, or a cast's `exclude` for none.
    entity: Entity,
    --- Spawns an entity with `components`, by type name. `options`: `parent`, `prefab`.
    spawn: (components: { [string]: any }?, options: { parent: Entity?, prefab: string? }?) -> Entity,
    --- Despawns `entity` and its descendants.
    despawn: (entity: Entity) -> (),
    --- Gives `entity` a component it doesn't have.
    add: (entity: Entity, component: string, fields: any?) -> (),
    --- Takes the component away from `entity`.
    remove: (entity: Entity, component: string) -> (),
    --- Moves `entity` to `position` at once: it draws no way there, and its camera goes along.
    teleport: (entity: Entity, position: vector) -> (),
    --- Whether `entity` is still in the world.
    alive: (entity: Entity?) -> boolean,
    --- The living entities with component type `component`, ordered by ID.
    each: (component: string) -> { Entity },
    --- Whether `entity` has component type `component`.
    has: (entity: Entity?, component: string) -> boolean,
    --- The living entity whose `Name` is `name`, or nil.
    find: (name: string) -> Entity?,
    --- Sends `entity` the event `name`, received in the next tick, or `after` seconds later.
    send: (entity: Entity, name: string, event: { [string]: boolean | number | vector | string | Entity }?, options: SendOptions?) -> (),
    --- Rotations, as vectors `(x, y, z, w)`. Angles are in radians.
    quat: {
        --- The identity, `(0, 0, 0, 1)`.
        identity: vector,
        --- A rotation about X.
        from_rotation_x: (angle: number) -> vector,
        --- A rotation about Y.
        from_rotation_y: (angle: number) -> vector,
        --- A rotation about Z.
        from_rotation_z: (angle: number) -> vector,
        --- A rotation about `axis`, of any length but zero.
        from_axis_angle: (axis: vector, angle: number) -> vector,
        --- The rotation that does `b`, then `a`.
        mul: (a: vector, b: vector) -> vector,
        --- `v` turned by `q`.
        rotate: (q: vector, v: vector) -> vector,
    },
    --- The entities whose colliders touch `entity`'s.
    contacts: (entity: Entity) -> { Contact },
    --- The contacts that started or stopped at the last physics step.
    contact_events: (entity: Entity) -> { ContactEvent },
    --- The first 3D collider a ray hits: entity, point, normal and distance, or nils.
    cast_ray: (origin: vector, direction: vector, distance: number?, exclude: Entity?) -> (Entity?, vector?, vector?, number?),
    --- The first 2D collider or solid tile a ray from `origin` along `direction` hits, for a 2D
    --- game: the entity, the point, the surface's normal there and the distance, or nils. It reads
    --- x and y alone. It passes sensors and `exclude`'s colliders, as the caster's own.
    cast_ray_2d: (origin: vector, direction: vector, distance: number?, exclude: Entity?) -> (Entity?, vector?, vector?, number?),
    --- A circle swept along the line, as `gg.cast_ray_2d`.
    cast_circle_2d: (radius: number, origin: vector, direction: vector, distance: number?, exclude: Entity?) -> (Entity?, vector?, vector?, number?),
    --- A box as wide and tall as `size`, turned about Z by `rotation`, a quaternion as a
    --- `Transform`'s or `gg.quat.identity`, swept along the line, as `gg.cast_ray_2d`.
    cast_box_2d: (size: vector, rotation: vector, origin: vector, direction: vector, distance: number?, exclude: Entity?) -> (Entity?, vector?, vector?, number?),
    --- A sphere swept along the line, as `gg.cast_ray`.
    cast_sphere: (radius: number, origin: vector, direction: vector, distance: number?, exclude: Entity?) -> (Entity?, vector?, vector?, number?),
    --- A box of `size`, turned by `rotation`, swept along the line, as `gg.cast_ray`.
    cast_box: (size: vector, rotation: vector, origin: vector, direction: vector, distance: number?, exclude: Entity?) -> (Entity?, vector?, vector?, number?),
    --- A capsule upright along Y, turned by `rotation`, swept along the line, as `gg.cast_ray`.
    cast_capsule: (height: number, radius: number, rotation: vector, origin: vector, direction: vector, distance: number?, exclude: Entity?) -> (Entity?, vector?, vector?, number?),
    --- Replaces each tile map's solid tiles within `radius` of `at` with `with`, a space by default, and returns how many.
    carve: (at: vector, radius: number, with: string?) -> number,
    --- The corners of the shortest path over the navmesh, or nil.
    find_path: (from: vector, to: vector) -> { vector }?,
    --- Eases a field from its value to `to` over `duration` seconds.
    tween: (entity: Entity, field: Field, to: number | vector, duration: number, options: TweenOptions?) -> (),
    --- Plays the model's clip `clip`, cross-fading over `fade` seconds.
    play: (entity: Entity, clip: string, fade: number?) -> (),
    --- Sets parameter `name` of the entity's `AnimationStates`.
    set_param: (entity: Entity, name: string, value: number | boolean) -> (),
    --- Plays the sound added as `name`, from an entity, a point, or nowhere.
    play_sound: (name: string, at: (Entity | vector)?, options: SoundOptions?) -> (),
    --- Plays the music added as `name`, or silence for nil, fading over `fade` seconds.
    play_music: (name: string?, fade: number?) -> (),
    --- Fades bus `"main"`, `"music"`, `"sounds"` or `"interface"` to `volume` over `fade` seconds.
    set_volume: (bus: "main" | "music" | "sounds" | "interface", volume: number, fade: number?) -> (),
    --- Shakes `player`'s gamepad, player 0's if not given, for `duration` seconds: its low and high motors, each from 0 to 1.
    rumble: (low: number, high: number, duration: number, player: number?) -> (),
    --- Keeps `save` as save `name`, and writes the saves to the player's disk.
    save: (name: string, save: Save) -> (),
    --- A new table of save `name`, or nil.
    load: (name: string) -> Save?,
    --- Ends the run once the tick has run.
    quit: () -> (),
    --- Replaces every entity with the scene file at `scene`, from the asset root, once the tick returns.
    change_scene: (scene: string) -> (),
    --- Takes the player to the level at `scene`, from the asset root, behind the front end's fade.
    open_level: (scene: string) -> (),
    --- Plays the level there is from its start, behind the front end's fade.
    restart_level: () -> (),
    --- Takes the player to the front end's main menu.
    leave_level: () -> (),
    --- Rolls the front end's credits, which lead to its main menu.
    roll_credits: () -> (),
    --- Unlocks the locked level at `scene`, from the asset root, in the front end's menus.
    unlock_level: (scene: string) -> (),
    --- Says whether leaving the level now would lose something, so the menus ask first.
    set_unsaved: (unsaved: boolean) -> (),
    --- Runs ticks `scale` times as fast as real time from the next frame on, within 1/64 to 4.
    set_time_scale: (scale: number) -> (),
    --- How fast ticks run against real time: 1 is real time.
    time_scale: () -> number,
    --- Linear RGBA from a color in sRGB, each channel from 0 to 1; alpha 1 if not given.
    srgb: (r: number, g: number, b: number, a: number?) -> vector,
    --- Linear RGBA from a hex color in sRGB: `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    hex: (text: string) -> vector,
    --- The character at `at` on the tile map whose rows reach it, of the lowest entity ID; a space past its row's end; nil off every map.
    tile: (at: vector) -> string?,
    --- Puts one character at `at` on the map `gg.tile` reads, and returns whether the map changed.
    set_tile: (at: vector, symbol: string) -> boolean,
    --- The column and row of the tile holding `at`, as a tile world counts them: rows down from y 0. Nils past 2^53 tiles.
    tile_at: (at: vector) -> (number?, number?),
    --- The column and row of the tile drawn at `at` on the tile world of the lowest entity ID as its levels raise it (`gg.tile_at` without one).
    tile_seen: (at: vector) -> (number?, number?),
    --- The middle of the tile at a whole `column` and `row`, as a tile world counts them.
    tile_middle: (column: number, row: number) -> vector,
    --- The floor laid at `at` on the tile world of the lowest entity ID; nil where none is laid.
    floor: (at: vector) -> string?,
    --- Lays one character's floor at `at` on the tile world `gg.floor` reads, or takes it up for nil, and returns whether it changed.
    set_floor: (at: vector, symbol: string?) -> boolean,
    --- Whether a footprint `columns` across and `rows` up fits from the tile at `at`, its front left, on the map or tile world `gg.tile` reads.
    fits: (at: vector, columns: number, rows: number) -> boolean,
    --- The room of the tile at `at`, on the map or tile world `gg.tile` reads, as its path grid floods it: its name, alike for each of its tiles, how many tiles it holds, and whether its tile world draws a room roof. Nils for a wall, a door, outdoors, or no path grid.
    room_at: (at: vector) -> (string?, number?, boolean?),
    --- Field `name` at the tile at `at` on the tile world with fields of the lowest entity ID: "temperature" in degrees, "gas", "liquid" in levels deep, or "fire", the fuel a burning tile has left, 0 where none burns. Nil where none has fields.
    field_at: (name: "temperature" | "gas" | "liquid" | "fire", at: vector) -> number?,
    --- Adds `amount` to field `name` at the tile at `at`, on the tile world `gg.field_at` reads: heat that warms open ground by `amount` degrees, gas, or liquid `amount` levels deep. Fire is lit by heat. Returns whether it changed.
    add_field: (name: "temperature" | "gas" | "liquid", at: vector, amount: number) -> boolean,
    --- The mean of field `name` over the room of the tile at `at`, on the tile world `gg.field_at` reads, and how many tiles it holds. Nils for a wall, a door, outdoors, or no path grid.
    room_field: (name: "temperature" | "gas" | "liquid" | "fire", at: vector) -> (number?, number?),
    --- The name of the material at `at` on the sand grid whose cells reach it, of the lowest entity ID; nil off every grid.
    sand: (at: vector) -> string?,
    --- Puts `material` in each cell of every sand grid within `radius` of `at`, only over `over` if given, and returns how many changed.
    paint_sand: (at: vector, radius: number, material: string, over: string?) -> number,
    --- What a game's UIs show, and what players press and change in them.
    ui: {
        --- Sets a name of the data the UI's file declares, or each name of a table.
        set: UiSet,
        --- Writes a list of the UI's data whole, from an array of items with a `key` each.
        list: (ui: string, name: string, items: { UiItem }) -> (),
        --- Moves the focus to a button or widget, or to one in a container.
        focus: (ui: string, node: string) -> (),
        --- Shows the UI, or hides it.
        show: (ui: string, shown: boolean) -> (),
        --- The player who pressed the button since the last tick, or nil.
        pressed: (ui: string, node: string) -> number?,
        --- The key of the list's item whose button was pressed since the last tick, and who pressed it; or nil.
        pressed_item: (ui: string, node: string) -> (number | string | nil, number?),
        --- What a widget holds after changes since the last tick, and who made the last; or nil.
        changed: (ui: string, node: string) -> (number | boolean | string | nil, number?),
        --- The setters, whose sets only this player's run applies.
        of: (player: number) -> UiSetters,
    },
    --- What players do with the game's actions.
    action: {
        --- Whether the player's action is away from rest.
        held: (action: string, player: number?) -> boolean,
        --- An axis's value from -1 to 1, or a button's 1 or 0.
        axis: (action: string, player: number?) -> number,
        --- A pair of axes' value: across in `x`, up in `y`.
        axis2: (action: string, player: number?) -> vector,
        --- Where a point's action has the pointer in the world, on the plane z = 0; nil before it
        --- first moved.
        point: (action: string, player: number?) -> vector?,
        --- The player who moved the action from rest since the last tick, or nil; given one, that
        --- player if it did.
        pressed: (action: string, player: number?) -> number?,
        --- The player who brought the action back to rest since the last tick, or nil; given one,
        --- that player if it did.
        released: (action: string, player: number?) -> number?,
    },
    --- The world's clock, or nil without one.
    clock: () -> Clock?,
    --- Sets the world's clock to `hour` and `minute` of `day`; false without a clock.
    set_clock: (day: number, hour: number, minute: number?) -> boolean,
    --- Hits each swarmer whose circle touches the circle of `radius` round `at`, pushing it away at `knockback`, and returns how many.
    strike: (at: vector, radius: number, damage: number, knockback: number?, by: Entity?) -> number,
    --- The swarmer nearest `at`, within `within` if given, or nil.
    nearest_swarmer: (at: vector, within: number?) -> Entity?,
    --- Mods' prototype `name` of `kind`, or nil; without a name, every prototype of `kind`, by name.
    data: ((kind: string, name: string) -> Prototype?) & ((kind: string) -> { [string]: Prototype }),
    --- The kind number of item `name` on a belt, or nil.
    item_kind: (name: string) -> number?,
    --- The name of the item of kind number `kind`, or nil.
    item_name: (kind: number) -> string?,
    --- The kind of the item at rest at `line`'s front, or nil.
    belt_front: (line: Entity) -> number?,
    --- How many items `line` holds.
    belt_count: (line: Entity) -> number,
    --- Puts an item of `kind` `at` steps from `line`'s start; whether it went on.
    belt_insert: (line: Entity, at: number, kind: number) -> boolean,
    --- Takes the item nearest `at` steps from `line`'s start within `reach`, and returns its kind.
    belt_take: (line: Entity, at: number, reach: number) -> number?,
    --- Puts `entity` to sleep for `ticks` ticks, or until woken.
    sleep: (entity: Entity, ticks: number?) -> (),
    --- Wakes `entity`; whether it slept.
    wake: (entity: Entity) -> boolean,
    --- Spawns a job of `kind` at a tile. `options`: `priority`, `work`, `touch`, `repeat`, `grid`.
    post_job: (column: number, row: number, kind: number, options: JobOptions?) -> Entity,
    --- Spawns a haul of `kind`: up to `count` items carried from `from`'s stock to `into`'s.
    post_haul: (from: Entity, into: Entity, count: number, kind: number, options: JobOptions?) -> Entity,
    --- Despawns `job`, so its worker lets it go; whether it had a job.
    cancel_job: (job: Entity) -> boolean,
    --- The column and row of `job`'s tile, or nil.
    job_at: (job: Entity) -> (number?, number?),
    --- The level of `entity`'s need `name` this tick, or nil.
    need: (entity: Entity, name: string) -> number?,
    --- Sets `entity`'s need `name` to `level`; whether it has it.
    set_need: (entity: Entity, name: string, level: number) -> boolean,
}

--- Luau's `vector` library as the engine has it: four-wide, and without `vector.angle`.
declare vector: {
    --- A vector of `x`, `y`, `z` and `w`, each 0 if left out.
    create: (x: number, y: number, z: number?, w: number?) -> vector,
    magnitude: (v: vector) -> number,
    normalize: (v: vector) -> vector,
    cross: (a: vector, b: vector) -> vector,
    dot: (a: vector, b: vector) -> number,
    floor: (v: vector) -> vector,
    ceil: (v: vector) -> vector,
    abs: (v: vector) -> vector,
    sign: (v: vector) -> vector,
    clamp: (v: vector, min: vector, max: vector) -> vector,
    max: (v: vector, ...vector) -> vector,
    min: (v: vector, ...vector) -> vector,
    lerp: (a: vector, b: vector, t: number) -> vector,
    zero: vector,
    one: vector,
}
