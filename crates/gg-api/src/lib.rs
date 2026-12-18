//! The tool API's protocol: a game's development build serves it, and tools speak it
//! (ARCHITECTURE.md's Agents and tools).
//!
//! Also here: the session file ([`Session`]), the view's shared memory ([`view`]), a [`Client`],
//! the project manifest ([`Project`]), assets' ID files ([`asset`]), the fetch list ([`Fetch`]), a
//! game's source digest ([`build`]), looks ([`Look`]), sheets' descriptions ([`Sheet`]), machine
//! readings ([`system`]) and the Luau API's definitions for editors ([`luau`]). No engine crate is
//! a dependency, so tools and build scripts build without the GPU's toolchain.
//!
//! # Wire
//!
//! Requests and answers are lines of JSON over TCP on the loopback, at most [`MAX_LINE`] bytes
//! each.
//!
//! - A request is `{"id":1,"method":"step","params":{"ticks":2}}`. `params` is left out for none.
//! - Its answer is `{"id":1,"result":...}` or `{"id":1,"error":{"code":...,"message":...}}`
//!   ([`Failure`]). Codes are stable dotted names, such as `ecs.no_entity`. An error that knows
//!   what it's about adds `"about":{...}` ([`About`]), such as `{"entity":"5f3a9c0e12b47d68"}`.
//! - Every other failure an answer or the session file holds is a [`Failure`] too: `types`'
//!   `refused`, `assets`' `problem`, `apply`'s `not_kept` and the session file's `cold`.
//! - The first two requests are `hello` and `prove`, a mutual challenge ([Hello](#hello)).
//! - The session file and `prove`'s answer name the protocol's revision, [`PROTOCOL`].
//! - A request given a `key` ([`Request::key`]) is done once. Sent again with that key, as after
//!   `api.timeout`, it gets the first request's answer. It fails with `api.forgotten` if the game
//!   no longer keeps that answer.
//! - Requests are strict, so an agent's typo is refused, never read as a default. A game refuses a
//!   method its engine doesn't know with `api.unknown_method`. It refuses a field or variant its
//!   engine doesn't know with `api.bad_params`, naming it. A [`Client`] adds both sides' revisions
//!   to such a refusal when they differ.
//! - Answers and the session file are lenient. A reader ignores fields it doesn't know, and takes
//!   a missing field's default, as each such field's docs say for older engines.
//! - [`PROTOCOL`] says which changes take a new revision.
//!
//! # Entities
//!
//! Where a request takes an entity, its value is an ID or a name.
//!
//! These take an entity: `entity`, `get`, `save_prefab`, `entities`' `parent`, `pick`'s `within`,
//! `cast`'s `exclude`, `world_to_screen`'s `entity`, [`InputEvent::Aim`], and the `id` and `parent`
//! of [`Operation`]s.
//!
//! - Text of 16 hex digits is an ID.
//! - Any other text is the `Name` of the one entity that has it. The request fails with
//!   `ecs.no_entity`, naming the text, if no entity has it. It fails with `ecs.ambiguous_name`,
//!   listing their IDs, if several have it.
//!
//! The IDs a request makes (`create`'s `id`, `duplicate`'s `copies`) are only IDs.
//!
//! # Hello
//!
//! A connection opens with a mutual challenge: each side proves it holds the session file's token
//! ([`Session::token`]), and the token never crosses the socket.
//!
//! 1. The client sends `hello` ([`Hello`]) with a fresh nonce of its own.
//! 2. The game answers ([`Challenge`]) with a fresh nonce of its own and the game's proof.
//! 3. The client checks the game's proof. Only if it checks does the client send `prove`
//!    ([`Prove`]) with the client's proof. Otherwise it sends nothing more.
//! 4. The game checks the client's proof and answers [`Welcome`]. It refuses any other proof with
//!    `api.unauthorized` and closes the connection.
//!
//! The wire:
//!
//! - A nonce is 32 bytes from the OS's secure source, as 64 lowercase hex digits ([`nonce`]).
//! - A proof is HMAC-SHA-256 (RFC 2104) keyed by the token's text, as 64 lowercase hex digits
//!   ([`proof`]). Its message is `gg-api <side> <client nonce> <game nonce>`, with `<side>` `game`
//!   for the game's proof and `client` for the client's.
//! - The side keeps one side's proof from serving as the other's. Without it, a client could hand
//!   the game's proof back as its own.
//! - Both nonces are fresh, so no proof serves twice.
//! - Each line is at most [`MAX_HELLO`] bytes, and both must come within the game's deadline of
//!   10 s.
//!
//! The game's proof matters after a crash: the session file outlives the game, and another process
//! may then listen on its port. That process learns neither the token nor any request.
//!
//! A game whose engine predates the challenge refuses `hello` with `api.unauthorized`. The client
//! then fails with `api.old_engine` and never falls back to sending the token. A game refuses a
//! `hello` that gives the token, an older client's, with `api.unauthorized` too.
//!
//! A game also refuses a `hello` with a field its engine doesn't know with `api.unauthorized`, so a
//! client newer than the game fails with `api.old_engine`. It never drops such a field, because a
//! hello's fields, such as its grant, limit the connection.
//!
//! # Methods
//!
//! [`METHOD_TABLE`] holds the methods, in this table's order, with what each does and needs. `-` is
//! none; `needs` is a [grant](#grants)'s capability. Notes follow the table.
//!
//! | method | does | params | result | needs |
//! |---|---|---|---|---|
//! | `hello` | opens a connection | [`Hello`] | [`Challenge`] | - |
//! | `prove` | proves the client holds the token | [`Prove`] | [`Welcome`] | - |
//! | `ping` | answers at once, frames or not | - | [`Pulse`] | - |
//! | `status` | answers the game's state | - | [`Status`] | - |
//! | `pause` | pauses the simulation | - | [`Status`] | `play` |
//! | `resume` | resumes the simulation | - | [`Status`] | `play` |
//! | `play` | plays a copy of the world as edited | - | [`Status`] | `play` |
//! | `stop` | brings back the world as edited | - | [`Status`] | `play` |
//! | `step` | runs ticks, then pauses | [`Step`] | [`Status`] | `play` |
//! | `scene` | opens, saves or empties the open scene | [`Scene`] | [`Status`] | `scene` |
//! | `capture` | writes the view as a PNG | [`Capture`] | [`Captured`] | `view` |
//! | `frames` | captures frames in a row | [`Frames`] | [`Framed`] | `view`, `files` |
//! | `view` | publishes each frame's view | [`View`] | `{}` | `view` |
//! | `input` | hands the layers input | [`Input`] | [`Handed`] | `input` |
//! | `press` | clicks a UI's node | [`Press`] | [`Pressed`] | `input` |
//! | `actions` | lists the layers' controls | - | [`ActionList`] | `input` |
//! | `viewport` | sets the view settings clients share | [`ViewportSettings`] | [`ViewportState`] | `view` |
//! | `overlays` | turns debug overlays on and off | [`Overlays`] | [`Overlaid`] | `view` |
//! | `pick` | answers the entity at a pixel | [`Pick`] | [`Picked`] | `view` |
//! | `cast` | casts a ray through a pixel | [`Cast`] | [`Hit`] | `view` |
//! | `world_to_screen` | finds a point in the view | [`WorldToScreen`] | [`ScreenPoint`] | `view` |
//! | `images` | lists the images a frame makes | - | [`ImageList`] | `view` |
//! | `spectrogram` | draws a sound's spectrogram | [`Spectrogram`] | [`Heard`] | `read`, `files` |
//! | `fit_sound` | fits a sound file to a recording | [`FitSound`] | [`Fitted`] | `read`, `files` |
//! | `refine_sound` | refines a sound file's numbers | [`RefineSound`] | [`Refined`] | `read`, `files` |
//! | `entities` | lists entities | [`Entities`] | [`EntityList`] | `read` |
//! | `entity` | answers an entity whole | [`Entity`] | see notes | `read` |
//! | `get` | reads a component's field | [`Field`] | a value | `read` |
//! | `types` | describes the component types | [`Describe`] | [`Types`] | `read` |
//! | `hash` | hashes the world | - | [`struct@Hash`] | `read` |
//! | `cells` | answers the world's cells | - | [`CellList`] | `read` |
//! | `assets` | lists the assets | [`Assets`] | [`AssetList`] | `read` |
//! | `ui` | lists the UIs, laid out | - | [`UiList`] | `read` |
//! | `snapshot` | saves the world as a file | [`Snapshot`] | [`Snapshotted`] | `snapshot` |
//! | `patch` | applies a patch of the game's code | [`Patch`] | [`Patched`] | `patch` |
//! | `apply` | applies an edit | [`Apply`] | [`Applied`] | `write` |
//! | `save_prefab` | saves an entity as a prefab | [`SavePrefab`] | [`SavedPrefab`] | `write`, `scene` |
//! | `undo` | undoes an author's last edit | [`Undo`] | [`Edit`] or `null` | `write` |
//! | `redo` | redoes the last edit undone | [`Undo`] | [`Edit`] or `null` | `write` |
//! | `edits` | lists authors' edits | [`Edits`] | [`History`] | `read` |
//! | `logs` | answers the game's log events | [`Logs`] | [`LogEvents`] | `read` |
//! | `system` | answers what the machine is doing | [`system::Ask`] | [`system::Readings`] | `read` |
//! | `note` | logs a client's event | [`Note`] | `{}` | `note` |
//! | `quit` | ends the run | - | `{}` | `quit` |
//! | `debug` | debugs the game's scripts | [`Debug`](struct@Debug) | [`Debugging`] | `debug` |
//!
//! ## Notes
//!
//! - `ping`: answers at once, even while the main thread is busy.
//! - `play`, `stop`: each does nothing in the state it already holds.
//!
//!   `stop` freezes the world as edited until `play`. While stopped, frames run no ticks. Only
//!   edits, scene files' saves and `scene`'s `open` and `new` change the world as edited. `play`
//!   plays a copy in its place, from its ticks.
//!
//!   Authors' edits and scene files' saves while the copy plays apply to both worlds, the copy's
//!   IDs with them. The copy's ticks change only the copy. Stopping the copy restores the world as
//!   edited at its ticks. The world keeps those edits, its scene files as last applied, and the
//!   authors' logs, and `undo` steps back through those logs again. What the copy's ticks made
//!   goes, and the IDs those ticks drew are drawn again. The world as edited refuses edits of what
//!   those ticks made. It takes no edit once those ticks change scene. The game warns
//!   `play.not_kept` for each refusal.
//!
//!   A project's game that can stop starts by playing a copy of the world its layers attached. Any
//!   other game plays from its start, with no world as edited. `stop` stops that game where it is,
//!   and that world is the world as edited from then on. Its ticks change the world `unsaved`
//!   compares, so `unsaved` is true once physics moves a body. Ticks never set
//!   [`Status::edited`].
//!
//!   `stop` fails waiting `step`s with `api.stopped`. `stop` itself fails with `api.no_stop` in a
//!   recorded run or a lockstep peer, because those play from start to end.
//! - `step`: runs ticks, pausing the simulation, and answers after them. Fails with `api.stopped`
//!   while stopped.
//! - `scene`: opens, saves or empties the open scene. The open scene is the scene file the game
//!   started in or opened since ([`Status::scene`]).
//!
//!   The scene owns the entities its file held as last applied, and clients' creates and
//!   duplicates since. It never owns the game's code's entities. `open` replaces them with a scene
//!   file's entities and watches the file. `new` deletes them, leaving the scene untitled. `save`
//!   writes them to its file or to `path`, which becomes its file. The watch applies nothing for
//!   that write.
//!
//!   In a world of cells, the cells' entities are the scene's too. `save` writes each streamed
//!   root, with what's under it, to its cell's file, for each file that would change. It writes the
//!   rest to the world's file. `new` and `open` delete the cells' entities and empty the cells.
//!   While stopped, cells come in around the viewport's viewpoint, and an edited cell stays in
//!   until saved. A cell's file saved on disk applies to its cell, like the scene's file does.
//!
//!   Each acts on the world as edited. `save` writes it while a copy plays. `open` and `new` stop
//!   the copy first, then play a copy of what they leave. They can't be undone: every author's
//!   edits start afresh, as after a restore.
//!
//!   `path` is absolute or from the asset root ([`Status::scene`]), in a project scene folder,
//!   ending `.ron`. Fails with:
//!   - `engine.no_project`: not a project's game;
//!   - `scene.bad_path`: a path outside the scene folders, `save` of an open scene whose file is
//!     outside them, `save` of a world whose cells' folder isn't inside the asset root, or `save`
//!     of a changed cell whose folder is outside the scene folders;
//!   - `scene.unsaved`: `open` or `new` with unsaved edits, unless `discard`;
//!   - `scene.untitled`: `save` of an untitled scene without a path;
//!   - `scene.watched`: a path another scene file the game loaded has;
//!   - `scene.changed`: `save` while the file, or a cell's file it would write, differs from what
//!     the game last applied (an edit to it isn't lost);
//!   - `scene.cell_out`: `save` while a streamed root stands in a cell whose file hasn't come in,
//!     such as a refused cell or one a root just moved to. Its entities would be lost;
//!   - `api.no_scene`: a lockstep peer, and `open` and `new` in a recorded run;
//!   - and the codes loading or saving a scene fails with, such as `scene.file` or
//!     `scene.outside`.
//! - `capture`: writes the view as a PNG once a frame renders it, or its `rect`, scaled down to
//!   `most_side`. Fails with `api.bad_params` for an image name that `viewport` refuses, a `rect`
//!   of no area or a `most_side` of 0. Fails with `api.no_view` for a `rect` with none of the view.
//! - `spectrogram`: decodes a sound's file whole and writes its spectrogram as a PNG, off the main
//!   thread, and answers what it measured ([`SoundFacts`]). With `against`, the PNG shows where the
//!   two sounds differ, and the answer says by how much ([`Compared`]). `sound`, `against` and any
//!   recordings a `.sound` file names are confined to the project's asset root (paths relative to
//!   it, or absolute paths inside it). Fails with:
//!   - `engine.no_root`: the game has no asset root;
//!   - `asset.outside_root`: `sound`, `against`, or a `.sound` recording resolves outside the asset
//!     root;
//!   - `api.bad_params`: a PNG `path` that isn't absolute, a size outside [`MOST_SPECTROGRAM`], or
//!     `seconds` or `hz` not finite, in order and apart, with `hz` above 0;
//!   - `asset.bad_sound`: a file that can't be read, is past 64 MiB, or doesn't decode as a
//!     `.sound` file or as WAV, Ogg Vorbis, FLAC or MP3 (1,000 to 384,000 Hz, at most some 6
//!     minutes at 48 kHz);
//!   - `api.capture_file`: a PNG it can't write.
//! - `fit_sound`: decodes a recording whole, fits it with a sound file of tones and noise, and
//!   writes the file, off the main thread. It answers how near the fit comes ([`Compared`]). Both
//!   `sound` and `path` are confined to the project's asset root. Fails with:
//!   - `engine.no_root`: the game has no asset root;
//!   - `asset.outside_root`: `sound` or `path` resolves outside the asset root;
//!   - `api.bad_params`: a `path` that doesn't end `.sound`, or `tones` and `bands` past
//!     [`MOST_FIT_LAYERS`] together;
//!   - `asset.bad_sound`: a recording that `spectrogram` couldn't read, or one longer than 30 s,
//!     a sound file's longest;
//!   - `api.sound_file`: a sound file it can't write.
//! - `refine_sound`: searches a sound file's numbers for those that bring it nearest a recording,
//!   rendering it up to `tries` times, and writes it, off the main thread. It answers how near it
//!   comes before and after ([`Refined`]). `sound`, `against`, `path` and any `.sound` recordings
//!   are confined to the project's asset root. Fails with:
//!   - `engine.no_root`: the game has no asset root;
//!   - `asset.outside_root`: `sound`, `against`, `path`, or a `.sound` recording resolves outside
//!     the asset root;
//!   - `api.bad_params`: a `sound` or `path` that doesn't end `.sound`, or `tries` of 0 or past
//!     [`MOST_REFINE_TRIES`];
//!   - `asset.bad_sound`: a sound file or recording that `spectrogram` couldn't read;
//!   - `api.sound_file`: a sound file it can't write.
//! - `frames`: captures frames of the view in a row, none skipped. A `frames` asked while another
//!   captures waits. So does a `capture` that shows otherwise. Fails with:
//!   - `api.bad_params`: what `capture` and `viewport` would refuse for its `view_mode` and
//!     viewpoints; a `dir` that isn't an absolute path to a directory; a `count` of 0 or past
//!     [`MOST_FRAMES`]; a `rect` of no area; frames past [`MOST_FRAMES_BYTES`] of pixels;
//!   - `api.no_view`: a frame without a view, without any of the `rect`, or that doesn't render,
//!     as while a window resizes. Such a frame would break the row;
//!   - `api.capture_file`: a PNG it can't write.
//! - `view`: has the game publish each frame's view, from the next frame on, into the memory a
//!   client made with [`view::Reader`]. That memory replaces any before it; `null` stops. Fails
//!   with `api.view` if the memory can't be opened. A run `--embedded` renders at the memory's
//!   size, and runs a frame once the client has taken the last. Another run publishes at its own
//!   size, while it fits.
//! - `input`: hands the game's layers the events in order, like its window would. It hands them as
//!   the frame starts, after each [`InputEvent::Wait`]'s ticks. It fails with:
//!   - `api.bad_params`: a key `code` doesn't name, a stick past 1 from rest, a trigger outside 0
//!     to 1, or waits and `hold` past 10,000 ticks together. `api.stopped`: waits or `hold` while
//!     stopped;
//!   - `api.no_action`, naming the actions: an [`InputEvent::Action`] no layer binds.
//!     `api.bad_params`: its value is of another kind than the action's, or none of its bindings
//!     gives that value. Every action is checked before any event is handed, and read again as
//!     it's handed. An [`ActionKind::Point`] action is handed as an aim, so it needs `view` too;
//!   - the codes `world_to_screen` fails with for an [`InputEvent::Aim`]'s entity or point, or for
//!     an [`ActionKind::Point`] action. `api.unseen`: the view doesn't show its point as it's
//!     handed. Events after it aren't handed, and a `hold` lets go of what the events before it
//!     left down.
//! - `actions`: lists the actions the layers bind, by name, with their bindings and what each
//!   does. It also lists the controls the layers read apart from actions. Each layer's
//!   `Layer::actions` gives them. A client learns the game's controls without reading its code,
//!   and sets actions by name.
//! - `press`: clicks a UI's button or widget at the middle of its visible part, through `input`,
//!   like a player would. A button presses, a toggle flips, a drop-down opens or closes its
//!   options, a text field takes the focus and the caret, and a slider takes its middle value.
//!   Then it runs `ticks` ticks, if given, like a held `input` does. It fails, clicking nothing,
//!   with:
//!   - `ui.no_ui`: no UI of the name `ui` gives;
//!   - `ui.no_node`: no node of the name, in `ui` if given;
//!   - `ui.ambiguous_node`: nodes of the name in several UIs, without `ui`;
//!   - `ui.wrong_kind`: a node that's no button or widget;
//!   - `ui.disabled`: a disabled node;
//!   - `ui.hidden`: a node that doesn't show. The node or a node above it is hidden, or its lists,
//!     its clipping containers or the view's edges hide it;
//!   - `ui.no_input`: a node of a UI that takes no input, or that the last frame didn't draw;
//!   - `api.bad_params`: `ticks` of 0 or past 10,000. `api.stopped`: `ticks` while stopped.
//! - `viewport`: sets parts of the viewport, the view settings clients share. A part holds until a
//!   client changes it or the run ends, and the last setter of a part wins. A part is set as a
//!   frame starts, and that frame draws with it. `{}` or no params answers the viewport as it is.
//!   Fails with `api.bad_params`, saying why, for:
//!   - a viewpoint that isn't finite, whose rotation doesn't normalize, or whose projection can't
//!     project ([`Projection`]);
//!   - an outline with an ID that isn't 16 hex digits, a color that isn't finite, or a width that
//!     isn't finite and positive;
//!   - an image name that's empty or past [`MOST_IMAGE_NAME`] bytes.
//!
//!   Not refused: an outline that outlines nothing, an image name the frame doesn't make.
//! - `pick`: answers the entity the view shows at a pixel as shown, with the viewport's settings.
//!   The answer comes from the frame that reads the pixel, about four frames on. `within` names
//!   an entity by ID or `Name` ([Entities](#entities)): a name fails with `ecs.no_entity` or
//!   `ecs.ambiguous_name`, while an ID of no living entity is treated as none. What the game draws
//!   over the world, such as a crosshair on its canvas, shows on top: `pick` answers `null` there.
//! - `cast`, `world_to_screen`: answer at once, from the viewpoint and view the last frame drew,
//!   like the game's `Context::ray` reads them. `cast` sees the colliders as the last tick left
//!   them. It sees 3D colliders, and 2D ones in the plane z = 0. Both fail with `api.no_view`
//!   before a frame has drawn the view, and in replays. `world_to_screen` fails with
//!   `api.bad_params` for neither or both of `entity` and `point`, or a point that isn't finite.
//! - `images`: lists the images [`ViewMode::Image`] names that the next rendering frame makes. Each
//!   comes by debug name, with what it holds and its size, in the frame's order. They follow the
//!   viewport. With the light drawn or an image shown, they are every pass's images except
//!   antialiasing's. A frame showing an image doesn't make antialiasing's. With a part of shading,
//!   there are none after the view's passes.
//! - `entities`: with `fields`, answers each entity's values of them, as `get` reads one. Fails
//!   with `reflect.unknown_type` for a field's type that no component has. Fails as `get` does for
//!   a path that a listed entity's component lacks, and as `entity` does for a `parent` it can't
//!   find.
//! - `entity` answers an object with `id`, `name`, `parent`, `children`, `components`
//!   (`{"Transform":{...},...}`), `space` (`{"matrix":[...],"rotation":[...]}`) and `touching`.
//!   It also has `bounds`, `box` and `instance` where they apply:
//!   - `name`: as [`Listed`] has it. `components`: in their types' registration order;
//!   - `space`: where its `Transform`'s space sits in the world, as the last tick left it. That is
//!     the parent's global transform, as 16 floats column by column, and a rotation, `[x, y, z,
//!     w]`, without the parent's scales. It's the identity for a root. Floats are written like a
//!     value's are;
//!   - `bounds`: a [`Sphere`], `{"center":[x,y,z],"radius":r}`, around what the entity and those
//!     under it draw, as the last tick left them. It covers meshes, sprites and circles. It doesn't
//!     cover text, particles, lines or a mesh of unknown extent. Absent where nothing draws;
//!   - `box`: a [`Box3`], `{"min":[x,y,z],"max":[x,y,z]}`, the box along the world's axes around
//!     the same things. It's closer than `bounds` around a long wall or a scaled sprite;
//!   - `touching` ([`Touching`]): the entities its colliders touched at the last step of physics,
//!     like the game's `World::contacts` has them. A body whose transform or colliders were set
//!     since is tested as its components are now. It also lists those a character hit as it
//!     moved, and a character's ground while it stands still;
//!   - `instance` ([`Instanced`]), for an instance's entity: what differs from its prefab, as a
//!     scene saves it. Reading it parses the prefab's text and changes nothing.
//! - `types`: lists the component types and the descriptions of the types they hold. Values are
//!   read and written by these descriptions, and a client draws and checks values by them, like
//!   the Inspector does. A description changes when a script declaring it reloads with other
//!   fields, or when a rebuilt game describes it otherwise. The revision changes with each, so a
//!   client reads the types again when `entities`' revision moves on. [`Describe`] narrows it to
//!   some types, or leaves the docs out.
//! - `cells`: in a world whose `Cells` cut it into scene files that come in around its streaming
//!   sources (gg-engine's `cells` module), it answers:
//!   - which cells are in, coming, kept, refused or filed;
//!   - the streaming sources, with the viewport's viewpoint among them while stopped;
//!   - which cells `scene`'s `save` would write.
//! - `assets`: answers a page of the textures, models, fonts, prefabs and UIs under the asset root,
//!   with their ID files' IDs ([`asset::Meta`]).
//!
//!   It answers once the game has looked at the root since the request. While frames pause, it
//!   answers at once from its last look. So an asset added or renamed since is listed. A run that
//!   writes ID files (a game on its own, or a lockstep host serving the API) has by then written
//!   each missing ID file. It has moved each ID file a rename left behind to beside its asset's
//!   file, and renamed each misnamed one. The run does the same as it starts and as it watches the
//!   root. An asset's `problem` says what's wrong with its ID file:
//!   - `asset.no_id`: none, in a run that writes none, such as a lockstep joiner. Its host writes
//!     it, like a game on its own does;
//!   - [`asset.bad_meta`]: one that doesn't read. Fix it, or remove it for a fresh one;
//!   - [`asset.meta_case`]: one whose name differs from `<file>.meta` only in case or Unicode form,
//!     in a run that writes no ID files or couldn't rename it. Rename it;
//!   - `asset.duplicate_id`: one holding the ID another asset has this run, as a copy's ID file
//!     does. Or none, while another ID file holds its ID. From the next run, the first asset by
//!     path whose ID file holds the ID has it, as the message says. Another asset goes without an
//!     ID until its ID file is removed, and then a run writes it a fresh one. Remove a copy's ID
//!     file, not the original's;
//!   - `asset.id_changed`: one changed since the run read it. The run keeps its ID until it ends;
//!   - `asset.unwritten`: one the run couldn't write, saying why.
//!
//!   An orphan is an ID file left behind, as by a rename the game couldn't pair with its file, as
//!   one made with an edit: it goes beside its asset, named for it, or is deleted. Fails with
//!   `engine.no_root` in a game with no asset root, and with `asset.unlisted` if the root can't be
//!   listed.
//! - `ui`: lists each UI the layers added (ARCHITECTURE.md's Events and layers), with its nodes
//!   laid out for the view, so a client checks a layout as data. It changes nothing, except that it
//!   lays out again a layout whose tree, texts or view changed since a frame drew it. `press`
//!   clicks a node by name.
//! - `snapshot`: saves the whole world as a file that a run given `--restore` starts from. A
//!   stopped game's file records that it's stopped. A snapshot taken while a copy plays saves the
//!   world as edited too, so a restored run goes on as it was, paused if it was. Fails with
//!   `api.not_ticked` before the first tick of a game playing from its start. That first tick
//!   applies what the layers queued as they started.
//! - `patch`: applies, between ticks, a patch of the game's code that `dx tools hotpatch` built for
//!   its process.
//!
//!   It fails with `api.bad_params` if the table's library, `lib`, isn't an absolute path. It fails
//!   with `api.patch` if:
//!   - the build can't take patches ([`Session::aslr_reference`]);
//!   - the table's reference is past where `main` is (the table isn't for this process);
//!   - the library doesn't load;
//!   - the library isn't a patch of the build, as one exporting no `main` isn't.
//!
//!   With `restart`, the game restarts in place with the patch ([`Patch::restart`]), keeping its
//!   process, window and connections. It fails with `api.restart`, changing nothing, if it can't
//!   restart: the game doesn't name the function that builds it, or the run is recorded,
//!   sync-tested, embedded, a rollback peer, a server or a client ([`Session::cold`]). A lockstep
//!   peer offers the restart as a patch. It restarts before the tick its host picks, like its peer
//!   does, writes the snapshot then, and answers once restarted. A failure once its layers have
//!   ended ends the game and answers `api.restart_failed`; the snapshot holds its world. Requests
//!   waiting on frames or input as it restarts are answered `api.restarted`.
//! - `apply`: applies an edit as the frame starts, between ticks. An edit is [`Operation`]s that
//!   undo and redo together. All or none: it fails with the code of the first operation refused,
//!   such as `ecs.no_entity`, which names it. An edit the playing copy took but the world as edited
//!   refused answers [`Applied::not_kept`].
//! - `save_prefab`: saves an entity and its descendants as a new prefab, and links the entity to
//!   it as the client's edit.
//!
//!   The file is `path`, absolute or from the asset root, in a folder [`asset::scan`] reaches,
//!   ending `.prefab`. Without a path, the file goes in `prefabs/` under the root, which it makes.
//!   It's named after the entity's `Name` in at most 64 lowercase letters, digits and `_`, or
//!   `prefab`. Then `-2`, `-3` and so on follow while a file of that name or its ID file is there.
//!   It's written whole, over nothing, with its ID file, like the game writes an asset's.
//!
//!   Each prefab entity's ID is the one the instance rooted at the entity mixes to the entity's
//!   ID. So linking changes no entity's ID, and nothing a scene saves except the link. `undo`
//!   unlinks, and leaves the file. The prefab root's `Transform` is the identity; the instance's
//!   own `Transform` is the entity's. While a copy plays, it saves the entities as the world as
//!   edited has them, where it has the entity, and the link passes through to it. Fails, writing
//!   nothing, with:
//!   - `engine.no_root`: no asset root;
//!   - `api.no_scene`: a game run from its package or networked, as `scene`'s `save` does;
//!   - `ecs.no_entity`: an ID or name no living entity has; `ecs.ambiguous_name`: a name several
//!     have;
//!   - `ecs.prefab_entity`: an entity an instance's prefab gives; `scene.prefab_variant`: an
//!     instance's root; `ecs.model_node`: a model's node;
//!   - `asset.outside_root`: a path outside the asset root, whose folder isn't there, or that the
//!     scan skips ([`asset::reached`]), such as one in a folder starting `.`, a `target` or a
//!     top-level `tests`;
//!   - `asset.exists`: a path where a file is, or where the ID file of a deleted file is. Scenes
//!     may name that ID;
//!   - `asset.bad_prefab`: a prefab's text over 16 MiB, which no load reads;
//!   - and the codes saving a scene of the entity fails with, such as `scene.outside` for an
//!     entity that refers outside its subtree.
//! - `undo`, `redo`: `undo` undoes an author's last edit. The author is the client by default, or
//!   the one its name gives: a scene file's path, or `inspector` for the game's own Inspector.
//!   `redo` redoes the last edit it undid. Each answers `null` for none.
//!
//!   An edit the world refuses to undo or redo fails and is dropped, as when an entity it changed
//!   is gone. An edit that would change what another author set since fails and stays
//!   (`ops.overwrites`). `force` puts its values back over the other author's. What the game's
//!   ticks changed refuses nothing.
//! - `logs`: answers events of the game's JSON log, of the last it keeps: at most 10,000 events and
//!   8 MiB of lines. A `from` given with another run's `run` reads from the oldest kept, so it
//!   misses nothing it can still have. A client following the logs across a restart gives such a
//!   `from`. `code` keeps only the events of a code, by its start, such as `script.`.
//! - `system`: answers what the machine was doing as the game ran: CPU, the busiest other
//!   processes, memory, power, heat and the GPU ([`system`]). A thread of the game's reads them
//!   every second, so the answer is at most about a second old, and comes while frames pause or
//!   hang. Fails with `api.bad_params` for a `last` past [`system::KEPT_READINGS`], and with
//!   `api.no_system` for a game started with `--no-system`, which reads nothing.
//! - `note`: has the game log an event the client gives. Those following its logs learn what the
//!   client knows, as when `gg run` tells of a failed patch or rebuild. Fails with
//!   `api.bad_params` for a code that isn't a stable code's shape (a dotted name such as
//!   `gg.patch_failed`) or is past [`MOST_NOTE_CODE`] bytes; an empty message; or a message or
//!   fields past [`MOST_NOTE`] bytes.
//! - `quit`: ends the run cleanly, like when its window closes. It doesn't ask its layers, which
//!   may keep a window open. Requests the main thread takes after a `quit`, or after a `snapshot`
//!   with `quit`, fail with `api.quitting` and apply nothing.
//! - `debug`: debugs the game's Luau scripts (ARCHITECTURE.md's Game code). A stopped script holds
//!   the main thread inside its tick until a `debug` has it go on. So it holds the frames and the
//!   requests the main thread answers too. Fails with `script.not_stopped` for a continue or a step
//!   while no script has stopped. Fails with `api.bad_params` for an empty path, a line of 0, or a
//!   wait past 10,000.
//!
//! # Threads
//!
//! The main thread answers all requests except `hello`, `prove`, `ping`, `logs`, `system`, `note`
//! and `debug`.
//!
//! - It answers them as a frame starts: those that came before that frame then, and the rest as
//!   the next frame starts.
//! - The run's first frame answers none. They wait for the second, after the layers' first update
//!   and UI.
//! - While the window is minimized and no frames run, it answers between frames. Requests that need
//!   frames fail with `api.paused` then: `step`, `capture`, `frames`, `pick`, `images`, and an
//!   `input` or `press` that runs ticks.
//! - Requests wait while a file dialog or Windows' window menu holds the main thread, or while a
//!   script has stopped.
//!
//! The connection's own thread answers `hello`, `prove`, `ping`, `logs`, `system`, `note` and
//! `debug` as it reads them. So a `logs` or `debug` that waits holds up the connection's later
//! requests. Follow the logs, or wait for a script, on a connection of its own. At most
//! [`MOST_IN_FLIGHT`] requests are in flight, so a `ping` behind that many requests waiting for
//! the main thread waits too.
//!
//! # Grants
//!
//! A connection is kept to what its `hello` grants ([`Hello::grant`]). A `hello` without a grant
//! grants every capability. A request beyond the grant fails with `api.ungranted`, naming the
//! capability. The grant is checked before a kept answer ([`Request::key`]) is looked up. Besides
//! the table's `needs`:
//!
//! - `get` needs `read` of its component's type. `apply` needs `write` of the type each `set`,
//!   `add`, `remove` and `revert` names, and `write` of the whole world for any other operation;
//! - naming an entity by `Name` instead of its 16-hex-digit ID (in `get`, `apply`, `pick`'s
//!   `within`, `cast`'s `exclude`, or `save_prefab`) needs `read` of `Name` too;
//! - `pick` and `cast` name their entity only with `read` of `Name` too. `world_to_screen` of an
//!   entity needs `read` too. An `input` with an aim or an [`ActionKind::Point`] action needs
//!   `view` too, and `read` for an entity's aim;
//! - an `input` with waits or a hold, or a `press` with `ticks`, needs `play` too;
//! - a `capture` or `snapshot` given a path needs `files` too. A `snapshot` with `quit` needs
//!   `quit` too.
//!
//! # Values
//!
//! Values are JSON, by kind:
//!
//! - a number, a string, a `bool`: as is;
//! - a vector or a quaternion: an array of numbers, `[x, y, z, w]` for a quaternion;
//! - a float that isn't finite: the string `inf`, `-inf` or `NaN`;
//! - an entity: its ID, a string of 16 hex digits, or `null` if it isn't alive;
//! - a texture: its asset ID where its file has one, such as `5f3c9a1e07b2d846`. A model's image
//!   is the model's ID and its place, such as `5f3c9a1e07b2d846#0`. Otherwise it's its path, such
//!   as `assets/logo.png`, or `null` for none. A model, a font or a prefab likewise;
//! - an option: `null` or its value. A list: an array;
//! - a struct: an object of its fields in order. A tuple struct's fields are named `0`, `1` and so
//!   on;
//! - an enum's variant: its name as a string. A variant with fields is an object of one key, its
//!   name, holding an object of the fields;
//! - what reflection doesn't read, such as a `MeshDraw`: the string `(opaque)`.
//!
//! A value given, such as an operation's, is read the same way. It's read by the type of the field
//! it goes in, as a component's description gives it. A given value also takes:
//!
//! - an integer where a float goes;
//! - a texture, a model, a font or a prefab by name or by a path to its file. The game loads it
//!   from under its asset root if it hasn't. A model's image loads with its model;
//! - an entity by a living one's ID, or `null` for none;
//! - a struct or a variant's fields missing a field. The missing field takes its default, as in a
//!   scene.
//!
//! A tuple struct or variant of one field also takes that field's value bare, as
//! `"Name": "Hero"` for `{"0": "Hero"}`. An object given for one is its field's value, unless it's
//! empty or has the key `0`. What's opaque is kept as it is, or made as the type's own is, as an
//! `(opaque)` that a create or an add gives says.
//!
//! [`asset.bad_meta`]: codes::ASSET_BAD_META
//! [`asset.meta_case`]: codes::ASSET_META_CASE

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

pub mod asset;
pub mod build;
/// The codes of gg-api's failures, of the protocol's that tools match on, and of the events tools
/// read from development builds.
pub mod codes;
pub mod events;
pub mod fetch;
mod look;
pub mod luau;
pub mod pixel;
pub mod project;
mod sheet;
pub mod system;
// It maps memory another process shares, which only unsafe code reaches.
#[allow(unsafe_code)]
pub mod view;

use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

pub use fetch::Fetch;
pub use gg_diag::About;
pub use look::Look;
pub use project::{Project, UNBUILT, is_folder_name, is_windows_device};
pub use sheet::Sheet;

/// The glTF 2.0 extensions the engine's model reader understands.
///
/// Covers unlit materials, punctual lights, emission above 1, specular-glossiness materials,
/// specular and transmission factors, glass IOR and volume, and DDS textures. Both `gg-engine`'s
/// glTF loader and `gg-art`'s model lint share this list.
pub const GLTF_READ_EXTENSIONS: [&str; 9] = [
    "KHR_materials_unlit",
    "KHR_lights_punctual",
    "KHR_materials_emissive_strength",
    "KHR_materials_pbrSpecularGlossiness",
    "KHR_materials_specular",
    "KHR_materials_transmission",
    "KHR_materials_ior",
    "KHR_materials_volume",
    "MSFT_texture_dds",
];

/// The most bytes a line may have, not counting its line break.
///
/// Past it, the reader drops the connection.
pub const MAX_LINE: usize = 16 << 20;

/// The most requests a connection has in flight, read and not yet answered.
///
/// Past it, the game reads no more until an answer is written. TCP then holds back a client that
/// outpaces the answers, instead of the game holding requests in memory. [`Client`] has one at a
/// time.
pub const MOST_IN_FLIGHT: usize = 16;

/// The most bytes of each of a connection's first two lines, its `hello` and `prove`, not counting
/// the line break.
///
/// Past it, the game closes the connection unanswered. The request's fields with the largest `id`
/// take under 100, the nonce 64, and a grant of every capability by name under 100. Over 3.7 KiB is
/// left for the client's name and the component types a grant names.
pub const MAX_HELLO: usize = 4 << 10;

/// A method a game serves, as the [table](crate#methods) lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Method {
    pub name: &'static str,
    /// Whether it changes nothing, so a client may send it again whether or not the first was
    /// taken ([`changes`]).
    pub reads: bool,
    /// The capabilities a connection's grant needs for it, by name, whatever its params.
    ///
    /// Its params may narrow `read` or `write` to a type, or need more ([Grants](crate#grants)).
    pub needs: &'static [&'static str],
    /// What it does, in a few words, as the table says.
    pub does: &'static str,
}

impl Method {
    const fn reading(
        name: &'static str,
        needs: &'static [&'static str],
        does: &'static str,
    ) -> Self {
        Self {
            name,
            reads: true,
            needs,
            does,
        }
    }

    const fn changing(
        name: &'static str,
        needs: &'static [&'static str],
        does: &'static str,
    ) -> Self {
        Self {
            name,
            reads: false,
            needs,
            does,
        }
    }
}

/// The methods a game serves, in the [table](crate#methods)'s order: the one list of them.
///
/// The table, [`METHODS`], [`changes`], a game's grant checks and parser, and gg's MCP tools are
/// checked against it or built from it.
pub const METHOD_TABLE: [Method; 45] = [
    Method::reading("hello", &[], "opens a connection"),
    Method::reading("prove", &[], "proves the client holds the token"),
    Method::reading("ping", &[], "answers at once, frames or not"),
    Method::reading("status", &[], "answers the game's state"),
    Method::changing("pause", &["play"], "pauses the simulation"),
    Method::changing("resume", &["play"], "resumes the simulation"),
    Method::changing("play", &["play"], "plays a copy of the world as edited"),
    Method::changing("stop", &["play"], "brings back the world as edited"),
    Method::changing("step", &["play"], "runs ticks, then pauses"),
    Method::changing(
        "scene",
        &["scene"],
        "opens, saves or empties the open scene",
    ),
    Method::changing("capture", &["view"], "writes the view as a PNG"),
    Method::changing("frames", &["view", "files"], "captures frames in a row"),
    Method::changing("view", &["view"], "publishes each frame's view"),
    Method::changing("input", &["input"], "hands the layers input"),
    Method::changing("press", &["input"], "clicks a UI's node"),
    Method::reading("actions", &["input"], "lists the layers' controls"),
    Method::changing(
        "viewport",
        &["view"],
        "sets the view settings clients share",
    ),
    Method::changing("overlays", &["view"], "turns debug overlays on and off"),
    Method::reading("pick", &["view"], "answers the entity at a pixel"),
    Method::reading("cast", &["view"], "casts a ray through a pixel"),
    Method::reading("world_to_screen", &["view"], "finds a point in the view"),
    Method::reading("images", &["view"], "lists the images a frame makes"),
    Method::changing(
        "spectrogram",
        &["read", "files"],
        "draws a sound's spectrogram",
    ),
    Method::changing(
        "fit_sound",
        &["read", "files"],
        "fits a sound file to a recording",
    ),
    Method::changing(
        "refine_sound",
        &["read", "files"],
        "refines a sound file's numbers",
    ),
    Method::reading("entities", &["read"], "lists entities"),
    Method::reading("entity", &["read"], "answers an entity whole"),
    Method::reading("get", &["read"], "reads a component's field"),
    Method::reading("types", &["read"], "describes the component types"),
    Method::reading("hash", &["read"], "hashes the world"),
    Method::reading("cells", &["read"], "answers the world's cells"),
    Method::reading("assets", &["read"], "lists the assets"),
    Method::reading("ui", &["read"], "lists the UIs, laid out"),
    Method::changing("snapshot", &["snapshot"], "saves the world as a file"),
    Method::changing("patch", &["patch"], "applies a patch of the game's code"),
    Method::changing("apply", &["write"], "applies an edit"),
    Method::changing(
        "save_prefab",
        &["write", "scene"],
        "saves an entity as a prefab",
    ),
    Method::changing("undo", &["write"], "undoes an author's last edit"),
    Method::changing("redo", &["write"], "redoes the last edit undone"),
    Method::reading("edits", &["read"], "lists authors' edits"),
    Method::reading("logs", &["read"], "answers the game's log events"),
    Method::reading("system", &["read"], "answers what the machine is doing"),
    Method::changing("note", &["note"], "logs a client's event"),
    Method::changing("quit", &["quit"], "ends the run"),
    Method::changing("debug", &["debug"], "debugs the game's scripts"),
];

/// The methods' names, in [`METHOD_TABLE`]'s order.
///
/// `api.unknown_method` lists them. gg's commands and MCP tools check theirs against it.
pub const METHODS: [&str; METHOD_TABLE.len()] = {
    let mut names = [""; METHOD_TABLE.len()];
    let mut at = 0;
    while at < names.len() {
        names[at] = METHOD_TABLE[at].name;
        at += 1;
    }
    names
};

/// The method a game serves by `name`, if any.
pub fn method(name: &str) -> Option<&'static Method> {
    METHOD_TABLE.iter().find(|method| method.name == name)
}

/// The revision of what `gg` and a game's engine rely on of each other.
///
/// The session file names it ([`Session::protocol`]), and so does `prove`'s answer
/// ([`Welcome::protocol`]). `gg` warns of a game whose revision isn't its own (`gg.protocol`). A
/// [`Client`] adds both revisions to a refusal a mismatch may explain.
///
/// Bump it for a change after which one side would refuse or misread what the other sends:
///
/// - a method, a request's field, or a variant of what a request holds, added. A game refuses each
///   one its engine doesn't know ([Wire](crate#wire)), so `gg` leaves an added field out unless
///   it's asked for;
/// - a variant added to what an answer holds, which a client reading it as its type refuses;
/// - a method, parameter, answer or session-file field, or error code, renamed, removed or changed
///   in meaning;
/// - a change to the flags `gg` starts a game with, or to the snapshot files it reads.
///
/// A field added to an answer or the session file needs no bump: readers ignore fields they don't
/// know, and take a missing field's default.
pub const PROTOCOL: u32 = 7;

/// A running game's session file: where it serves the API.
///
/// The game's development build writes it in `sessions` beside its executable as the API starts,
/// and removes it as the run ends. A file a crash or kill leaves names an address that refuses
/// connections. Only the game's user can read it: mode 0600 on Unix, a DACL for only its owner on
/// Windows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// The app's name, as `App::new` gives it, such as `Sandbox`.
    pub app: String,
    pub pid: u32,
    /// On the loopback.
    pub address: SocketAddr,
    /// The key of `hello`'s proofs ([Hello](crate#hello)). It never crosses the socket.
    ///
    /// Only processes that can read the file, the user's own, can then talk to the game.
    pub token: String,
    /// The run's JSON log, unless it couldn't be created.
    pub log: Option<PathBuf>,
    /// The engine's version and build, such as `0.1.0 debug`.
    pub engine: String,
    /// Where `main` is in the process.
    ///
    /// `dx tools hotpatch` builds a patch against it (`--aslr-reference`), because the OS loads the
    /// executable elsewhere each run. It's 0 in a build that can't take patches:
    ///
    /// - one exporting no `main` (cargo's for Windows or Linux);
    /// - one without debug assertions, which subsecond needs to look a patch up.
    ///
    /// cargo's macOS debug build exports `main`, but only patches of `dx build --fat-binary`'s
    /// build suit it.
    pub aslr_reference: u64,
    /// Its player in a lockstep session: 0 for the host and 1 for the joiner.
    ///
    /// `None` for a game on its own, or from an engine older than lockstep.
    #[serde(default)]
    pub player: Option<u8>,
    /// The project manifest's path, as the game named it.
    ///
    /// Tools inside the project reach the manifest by it. `None` for an app that isn't a project,
    /// or from an engine older than projects.
    #[serde(default)]
    pub project: Option<PathBuf>,
    /// The [`PROTOCOL`] the game's engine was built with; `None` from an engine older than it.
    #[serde(default)]
    pub protocol: Option<u32>,
    /// Whether a `patch` can restart the game in place ([`Patch::restart`]).
    ///
    /// It can when the game names the function that builds it (`App::hot`) and its flags let it. A
    /// lockstep peer's flags do, with its peer. False from an engine older than this field.
    #[serde(default)]
    pub hot: bool,
    /// Why a game that names that function can't restart in place, if it can't, as for a rollback
    /// peer.
    ///
    /// It's the refusal a `patch` with `restart` answers, `api.restart`, saying why. `gg run` tells
    /// it as it rebuilds instead. `None` from an engine older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold: Option<Failure>,
}

impl Session {
    /// The directory of the session file of a game whose executable is in `exe_dir`.
    pub fn dir(exe_dir: &Path) -> PathBuf {
        exe_dir.join("sessions")
    }

    /// The session file's name for app `app` in process `pid`, such as `sandbox-1234.json`.
    ///
    /// The app's name is in lower case, with each character except ASCII letters and digits made a
    /// `-`, like its log's name.
    pub fn file_name(app: &str, pid: u32) -> String {
        let app: String = app
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        format!("{app}-{pid}.json")
    }

    /// The sessions whose files are in `dir`, with their paths, in name order.
    ///
    /// None if `dir` can't be read. A file that isn't a session's is skipped, as one being written
    /// is.
    pub fn list(dir: &Path) -> Vec<(PathBuf, Self)> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut sessions: Vec<_> = entries
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if path.extension()? != "json" {
                    return None;
                }
                let session = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
                Some((path, session))
            })
            .collect();
        sessions.sort_by(|(a, _), (b, _)| a.cmp(b));
        sessions
    }
}

/// A request, a line of JSON; its answer has its `id`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    /// `null`, and left out, for a method that takes nothing.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
    /// Makes sending the request again safe.
    ///
    /// A request of the same method and key as one the game already took, from any client, gets
    /// that one's answer when it comes, and isn't done again. The game keeps the last
    /// [`KEPT_KEYS`] answered, and every one under way, until it starts again ([`Welcome::keys`]).
    /// A request its connection isn't granted is refused first ([Grants](crate#grants)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Whether the request is sent again, with its `key`.
    ///
    /// Then it's done only as an answer kept. It fails with `api.forgotten`, doing nothing, for a
    /// key the game no longer keeps.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
}

/// How many [`Request::key`]s a game keeps the answers of.
pub const KEPT_KEYS: usize = 64;

/// An answer to a request, a line of JSON: its result, or the error it failed with.
#[derive(Debug, Deserialize)]
pub struct Answer {
    pub id: u64,
    /// The result's JSON, as the game wrote it, including `null`, as an `undo` with nothing to undo
    /// answers.
    #[serde(default, deserialize_with = "present")]
    pub result: Option<Box<RawValue>>,
    #[serde(default)]
    pub error: Option<Failure>,
}

/// A field that's there, at any JSON, including `null`, which an `Option` would treat as none.
fn present<'de, D, T>(json: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(json).map(Some)
}

/// The line answering request `id`, with its result's JSON or its error.
pub fn answer_line(id: u64, answer: Result<&str, &Failure>) -> String {
    match answer {
        Ok(result) => format!("{{\"id\":{id},\"result\":{result}}}\n"),
        Err(failure) => {
            let failure = serde_json::to_string(failure).expect("strings always serialize");
            format!("{{\"id\":{id},\"error\":{failure}}}\n")
        }
    }
}

/// Reads a line without its `\n` or `\r\n`.
///
/// Returns `None` once the stream ends, even partway through a line, as a connection cut short
/// does.
///
/// Fails with `InvalidData` for a line of more than [`MAX_LINE`] bytes, or one that isn't UTF-8.
pub fn read_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let limit = MAX_LINE as u64 + 1;
    reader.by_ref().take(limit).read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        if line.len() >= MAX_LINE {
            let message = format!("a line of more than {MAX_LINE} bytes");
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        return Ok(None);
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// An error as the API gives it: a stable code, a dotted name such as `ecs.no_entity`, a message
/// saying what happened, naming what it's about, and what it's about as data, where that's known.
///
/// Its JSON is `{"code":...,"message":...,"about":{...}}`, `about` left out when nothing is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
    /// What the failure concerns: an entity, an asset, a file's line, a component's field.
    ///
    /// `None` when nothing is known, and from an engine older than this field.
    #[serde(default, skip_serializing_if = "unknown")]
    pub about: Option<Box<About>>,
}

impl Failure {
    /// A failure of `code` that says `message`, about nothing known.
    ///
    /// `code` is a code's text, or a [`gg_diag::Code`].
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            about: None,
        }
    }

    /// With what the failure is about, in place of what it was about. An empty `about` clears it.
    #[must_use]
    pub fn with_about(mut self, about: About) -> Self {
        self.about = (!about.is_empty()).then(|| Box::new(about));
        self
    }
}

/// Whether `about` says nothing, so that a failure's JSON leaves it out.
fn unknown(about: &Option<Box<About>>) -> bool {
    about.as_deref().is_none_or(About::is_empty)
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

/// What `hello` takes: a connection's first request ([Hello](crate#hello)).
///
/// The game refuses any other first request with `api.unauthorized`, and a malformed nonce with
/// `api.bad_request`, and closes the connection.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    /// The client's nonce ([`nonce`]), fresh for the connection.
    pub nonce: String,
    /// The client: the author of the connection's edits, which its `undo` and `redo` step through.
    ///
    /// It's `api` without one. Connections of one name share their edits, so a client undoes its
    /// own edits across connections, as each of `gg`'s commands does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The capabilities the connection is kept to ([Grants](crate#grants)).
    ///
    /// They are `read` and `write` of the whole world or of one component type, as `read:Shard`,
    /// and `play`, `input`, `view`, `scene`, `snapshot`, `debug`, `patch`, `files`, `note` and
    /// `quit`. Without the field, the connection has every one. An unknown capability fails the
    /// `hello` with `grant.unknown`, closing the connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Vec<String>>,
}

/// What `hello` answers: the game's nonce, and its proof that it holds the token
/// ([Hello](crate#hello)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    /// The game's nonce ([`nonce`]), fresh for the connection.
    pub nonce: String,
    /// The game's proof ([`proof`] with [`Side::Game`]).
    pub proof: String,
}

impl Challenge {
    /// The game's answer to a `hello` with the client's nonce `client`, under `token`.
    ///
    /// It draws the game's nonce.
    ///
    /// # Errors
    ///
    /// - The OS gives no random numbers.
    pub fn new(token: &str, client: &str) -> io::Result<Self> {
        let nonce = nonce()?;
        let proof = proof(token, Side::Game, client, &nonce);
        Ok(Self { nonce, proof })
    }
}

/// What `prove` takes: a connection's second request, the client's proof
/// ([Hello](crate#hello)).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prove {
    /// The client's proof ([`proof`] with [`Side::Client`]).
    pub proof: String,
}

/// The side of a connection that proves it holds the token ([Hello](crate#hello)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Game,
    Client,
}

/// `side`'s proof that it holds `token`, on a connection of nonces `client` and `game`
/// ([Hello](crate#hello)).
pub fn proof(token: &str, side: Side, client: &str, game: &str) -> String {
    let side = match side {
        Side::Game => "game",
        Side::Client => "client",
    };
    let message = format!("gg-api {side} {client} {game}");
    gg_sha256::hex(&gg_sha256::hmac_sha256(
        token.as_bytes(),
        message.as_bytes(),
    ))
}

/// Whether `given` is `side`'s [`proof`], in time independent of where they first differ.
///
/// So a refusal's timing can't leak the proof. Only a length mismatch returns early, and the
/// length, 64, is no secret. `black_box` keeps the compiler from ending the loop early, as far as
/// std's best effort goes.
pub fn proves(token: &str, side: Side, client: &str, game: &str, given: &str) -> bool {
    let proof = proof(token, side, client, game);
    let (given, proof) = (given.as_bytes(), proof.as_bytes());
    given.len() == proof.len()
        && (given.iter().zip(proof))
            .fold(0, |differ, (a, b)| std::hint::black_box(differ | (a ^ b)))
            == 0
}

/// A fresh nonce: 32 bytes from the OS's secure source, as 64 lowercase hex digits.
///
/// # Errors
///
/// - The OS gives no random numbers.
pub fn nonce() -> io::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| io::Error::other(format!("the OS gave no random numbers: {error}")))?;
    Ok(gg_sha256::hex(&bytes))
}

/// Whether `text` has a [`nonce`]'s shape: 64 lowercase hex digits.
pub fn is_nonce(text: &str) -> bool {
    text.len() == 64 && (text.bytes()).all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// What `prove` answers: the game the connection reaches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub app: String,
    pub pid: u32,
    /// As [`Session::engine`].
    pub engine: String,
    /// As [`Session::log`].
    pub log: Option<PathBuf>,
    /// Whether the game does a request with a [`Request::key`] once.
    ///
    /// A game of an older engine, without the field, ignores keys.
    #[serde(default)]
    pub keys: bool,
    /// The [`PROTOCOL`] the game's engine was built with, as [`Session::protocol`].
    ///
    /// `None` from an engine older than this field. [`Client`] then keeps the session file's.
    #[serde(default)]
    pub protocol: Option<u32>,
}

/// What `ping` answers: frames run, and why frames are paused.
///
/// `frames` stops counting if the main thread hangs. `waiting` is one of:
///
/// - `minimized`: while the main window has no area;
/// - `dialog`: while a file dialog is open;
/// - `menu`: while Windows' window menu is open;
/// - `loading`: while the game loads a scene file or assets, or uploads new ones to the GPU, if
///   nothing else holds;
/// - `breakpoint`: while a script has stopped (`debug`). It comes first, because it holds the main
///   thread no matter what else frames wait for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pulse {
    pub frames: u64,
    pub waiting: Option<String>,
}

/// The game as the answering frame starts.
///
/// `status`, `pause`, `resume`, `play`, `stop`, `step` and a held `input` answer it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The ticks run, which number the next tick.
    ///
    /// After a `stop` that brings back the world as edited, they are that world's ticks, so they
    /// may go back.
    pub ticks: u64,
    /// As `pause` and `step` leave it, across `stop` and `play`.
    pub paused: bool,
    /// As `stop` and `--stopped` leave it: the world is the world as edited until `play`.
    ///
    /// No tick changes the world as edited. False from an engine older than `stop`.
    #[serde(default)]
    pub stopped: bool,
    pub frames: u64,
    /// The world's living entities.
    pub entities: usize,
    /// The view's width and height in pixels, as the last frame handed it to the renderer.
    ///
    /// `None` while the view had no area.
    pub view: Option<[u32; 2]>,
    /// The size the game's window opens at, in points, as its app names it.
    ///
    /// It's what a player sees, so an editor frames the view at its shape. `None` from an engine
    /// older than this field.
    #[serde(default)]
    pub window: Option<[u32; 2]>,
    /// The open scene's file from the asset root, such as `scenes/arena.ron`.
    ///
    /// It's what `scene` acts on, of the world as edited. `None` while untitled, as after `new`, in
    /// a game that isn't a project's, and from an engine older than `scene`.
    #[serde(default)]
    pub scene: Option<String>,
    /// Whether the open scene, in the world as edited, differs from its file as `save` would write
    /// it.
    ///
    /// An untitled scene is unsaved when it holds entities. False from an engine older than
    /// `scene`. For a game playing from its start, without a copy, see `stop`.
    #[serde(default)]
    pub unsaved: bool,
    /// Whether an author's edit has applied to the world as edited since the open scene was last
    /// saved, opened or made new, or its own file's save applied.
    ///
    /// - An author's edit is `apply`, `append`, `amend`, `undo` or `redo`, from a client or the
    ///   Inspector.
    /// - Ticks, scripts' reloads and other scene files' saves don't set it.
    /// - A playing copy's edit passes through to the world as edited, setting it there.
    /// - A snapshot keeps it, as across `gg run`'s restarts.
    /// - An undo back to the saved state leaves it true.
    ///
    /// False from an engine older than this field.
    #[serde(default)]
    pub edited: bool,
    /// In a world of cells: how many cells are in, and how many out keep what they held.
    ///
    /// `Cells` cuts the world into scene files that come in around its streaming sources and go out
    /// as they leave. `None` where cells never came in, and from an engine older than cells.
    #[serde(default)]
    pub cells: Option<CellCounts>,
    /// Whether the game's layers want the cursor grabbed, as for looking about with the mouse.
    ///
    /// A grabbed cursor sends raw `motion`, not `cursor` moves. Headless runs have no cursor, and
    /// report what layers want. False from an engine older than this field.
    #[serde(default)]
    pub cursor_grabbed: bool,
    /// When the game last looked at the scene, script and asset files it watches, in ms since the
    /// Unix epoch.
    ///
    /// The files include UI files, prefabs, textures, models... Times are as `gg run`'s file gives
    /// them. Each file saved before then has applied, or warned why not. A lockstep host's file
    /// applies at a tick the host offers. `None` before a look, in a game that watches none, and
    /// from an engine older than this field.
    #[serde(default)]
    pub files_looked: Option<u64>,
    /// What the API's `input`s hold down, as [`Handed::held`] names it.
    ///
    /// Left out when nothing is held, and from an engine older than this field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
}

/// What `input` without a wait or `hold` answers: what the API's inputs hold down once its events
/// are handed.
///
/// Each list is left out when empty, so nothing held answers `{}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handed {
    /// Each key, button, stick and trigger the API's `input`s pressed or moved and left so, in
    /// the order pressed.
    ///
    /// Names are: a key by its `code`, as `KeyR`; `mouse left`; `pad 0 south`;
    /// `pad 0 left stick`; `pad 0 right trigger`. An action's press is its binding's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    /// The events' presses of what was down already, named the same way. They changed nothing.
    ///
    /// A layer sees no press without a release before it, as
    /// `{"action":{"name":"Jump","value":0}}` gives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_down: Vec<String>,
}

/// How many of a world's cells are in, and how many out keep what they held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellCounts {
    #[serde(rename = "in")]
    pub cells_in: usize,
    pub kept: usize,
}

/// What `cells` answers: the world's cells, `None` in a world without `Cells`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CellList {
    pub world: Option<WorldCells>,
}

/// A world of cells, as `cells` reads it.
///
/// - `entity`: the entity whose `Cells` the world streams by.
/// - `folder`: from the asset root.
/// - `size`: a cell's side.
/// - `sources`: each entity's with a `StreamingSource` and, while the game is stopped, the
///   viewport's viewpoint.
/// - `cells`: each cell in, coming in, keeping what it held, refused, holding a streamed root or
///   filed in the folder. They're ordered by x, then y, then z.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldCells {
    pub entity: String,
    pub folder: String,
    pub size: f32,
    pub sources: Vec<StreamingSourceAt>,
    pub cells: Vec<CellAt>,
}

/// A streaming source: its entity's ID, where it is, and how far from it cells come in.
///
/// The ID is `None` for the viewport's viewpoint. Where it is, is as the last tick left it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamingSourceAt {
    pub entity: Option<String>,
    pub position: [f64; 3],
    pub radius: f32,
}

/// A cell of a world's cells.
///
/// - `cell`: its place on the grid, as its file's name has it, `3_0_-2` for `[3, 0, -2]`.
/// - `file`: whether the folder holds its file, as last listed. Else the game's code `made` it.
/// - `in`, `coming` in as the next tick starts, or `refused` while a streaming source is near.
/// - `kept`: the scene texts it keeps, while out, of what it held.
/// - `roots`: the streamed roots in it.
/// - `unsaved`: whether `scene`'s `save` would write its file, or is refused it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellAt {
    pub cell: [i32; 3],
    pub file: bool,
    pub made: bool,
    #[serde(rename = "in")]
    pub is_in: bool,
    pub coming: bool,
    pub refused: bool,
    pub kept: usize,
    pub roots: usize,
    pub unsaved: bool,
}

/// What `scene` takes: the action, the file, and whether to discard unsaved edits.
///
/// The file is the one to open or save as, absolute or from the asset root. `discard` is for
/// `open` and `new`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub action: SceneAction,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub discard: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SceneAction {
    Open,
    Save,
    New,
}

/// What `step` takes: the ticks to run, 1 by default and at most 10,000.
///
/// It runs a frame's worth of ticks each frame. The simulation stays paused after. `resume` runs it
/// again, dropping the steps not yet run and answering those waiting. `stop` drops them too, and
/// fails those waiting with `api.stopped`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default = "one")]
    pub ticks: u64,
}

fn one() -> u64 {
    1
}

/// What `capture` takes: the PNG's `path`, and more.
///
/// `path` is an absolute path in a directory that exists. Without it, the PNG goes in `captures`
/// beside the executable, named for the run, as `sandbox-4242-7.png`. The newest 32 there are kept,
/// and older ones are removed as each is written, except those a client named. With `at` and no
/// `path`, it writes nothing and answers only the pixel ([`Captured::pixel`]).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// A pixel of the view, `[x, y]` from its top left, like [`Pick::at`]: the one the position
    /// falls in.
    ///
    /// Negative or non-finite numbers are refused with `api.bad_params`.
    #[serde(default)]
    pub at: Option<[f64; 2]>,
    /// Whether to capture the view as the game shows it on its own.
    ///
    /// That is through its own viewpoint, without the viewport's outline, grid or colliders, in a
    /// frame not published to a view's memory. Without it, the capture is the view as shown, with
    /// the viewport's settings.
    #[serde(default)]
    pub own: bool,
    /// What to show in place of the view's light ([`ViewMode`]), over the viewport's.
    ///
    /// It shows in a frame not published to a view's memory. Without it, the capture shows the
    /// viewport's, unless `own`. Captures in a row while paused show one world.
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
    /// The part of the view the PNG keeps, `[x, y, width, height]` in pixels from its top left,
    /// like [`Frames::rect`].
    ///
    /// `at` stays a pixel of the whole view. A rect of no area is refused with `api.bad_params`,
    /// and one with none of the view fails with `api.no_view`. Left out when `None`, so an engine
    /// older than it takes the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<[u32; 4]>,
    /// The most pixels the PNG's longer side has: a larger view, or `rect`, is scaled down to it,
    /// keeping its shape, each pixel the mean of those it covers.
    ///
    /// 0 is refused with `api.bad_params`. Left out when `None`, like `rect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub most_side: Option<u32>,
}

/// What `capture` answers: the PNG's `path`, its size, and the pixel asked for.
///
/// - `path`: `None` if not written.
/// - The size: the PNG's, in pixels. That is the view's, or its [`Capture::rect`]'s, scaled to
///   [`Capture::most_side`].
/// - `pixel`: the bytes of the pixel asked for, if any.
/// - `ticks`: those the simulation had run in the frame it shows. While paused, that frame shows
///   the world as the last tick left it.
///
/// A capture waits up to 10 s for a frame in which every texture and mesh added before it is on
/// the GPU, rather than their stand-ins. Then it takes the next frame all the same, and
/// `streaming` says so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Captured {
    /// `None` exactly when [`Capture::at`] was given without a `path`.
    #[serde(default)]
    pub path: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    /// The RGBA bytes of the pixel at [`Capture::at`], as the PNG has them, each read as
    /// [`ViewMode`] says.
    ///
    /// Alpha, which the PNG leaves out, is as the view drew it. `None` outside the view, and
    /// without `at`.
    #[serde(default)]
    pub pixel: Option<[u8; 4]>,
    pub ticks: u64,
    /// Whether textures or meshes were still decoding or streaming to the GPU in the frame it
    /// shows.
    ///
    /// That frame shows a stand-in for a texture, or nothing for a mesh.
    #[serde(default)]
    pub streaming: bool,
}

/// The most pixels across and down a `spectrogram`'s PNG has.
pub const MOST_SPECTROGRAM: [u32; 2] = [4096, 2048];

/// What `spectrogram` takes: the sound, what to compare it with, and where its PNG goes.
///
/// The PNG's columns are time, left to right, over the whole sound or `seconds`. Its rows are
/// frequency, low at the bottom, spaced evenly in octaves from [`SoundFacts::low_hz`] to
/// [`SoundFacts::high_hz`]. Colors run from black at -80 dBFS or less, through purple and orange,
/// to pale yellow at 0 dBFS, for the louder channel's mean.
///
/// - Dashed gray lines mark 100 Hz, 1 kHz and 10 kHz.
/// - A red strip along the top marks the columns with a clipped sample.
///
/// With `against`, both sounds are drawn over the same time and frequencies: from 0 to the longer
/// one's end, over the frequencies both have. The PNG then shows where they differ.
///
/// - Orange where the sound is louder than `against`, cyan where it's quieter: full at 30 dB of
///   difference.
/// - Gray where they match, lighter where the louder is louder; black where both are at -80 dBFS
///   or quieter.
/// - The dashed lines as above, and no strip for clipping.
///
/// `path` is an absolute path in a directory that exists. Without it, the PNG goes in `captures`
/// beside the executable like a capture's, as `sandbox-4242-8.png`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spectrogram {
    /// The sound's file: a path from the asset root, as `sounds/hit.wav`, or an absolute path
    /// inside the asset root.
    pub sound: PathBuf,
    /// Another sound's file to compare it with, named the same way: the target it should match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against: Option<PathBuf>,
    /// From and to, in seconds from the start: all of it unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<[f64; 2]>,
    /// From and to in Hz: 20 Hz to half the rate unless given. Both are kept within the sound's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hz: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Columns: 512 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Rows: 256 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// The most tones and bands of noise a `fit_sound` makes together: as many layers as a sound file
/// holds.
pub const MOST_FIT_LAYERS: u32 = 32;

/// What `fit_sound` takes: the recording, where its fit goes, and how many tones and bands of
/// noise the fit may have.
///
/// The fit is a sound file of sine tones, the recording's partials, and white noise through
/// band-passes, what's left of it. Each tone's pitch and level, and each band's level, are curves
/// over time. gg-engine's `audio/synth.rs` holds the format, and `audio/fit.rs` says how it fits.
///
/// `path` is from the asset root, as `sounds/zap.sound`, or an absolute path inside the asset
/// root, in a directory that exists. A file there is replaced. A game whose sounds folder holds it
/// adds the sound as it appears.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FitSound {
    /// The recording's file, named as [`Spectrogram::sound`] is.
    pub sound: PathBuf,
    pub path: PathBuf,
    /// The most tones: 16 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tones: Option<u32>,
    /// The most bands of noise: 6 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bands: Option<u32>,
}

/// What `fit_sound` answers: the sound file's `path`, how many tones and bands of noise it holds,
/// and how its sound differs from the recording's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fitted {
    pub path: PathBuf,
    pub tones: u32,
    pub bands: u32,
    /// The fit compared with the recording, `against`, as `spectrogram` compares them over the
    /// whole of both at its size.
    pub compared: Compared,
}

/// The most renders a `refine_sound` takes.
pub const MOST_REFINE_TRIES: u32 = 100_000;

/// What `refine_sound` takes: the sound file, the recording to bring it nearer, and how many times
/// it may render the file.
///
/// The search moves the file's frequencies, levels and times, a step up and down at a time, and
/// keeps what brings it nearer, as gg-engine's `audio/refine.rs` says. It rewrites only the
/// numbers it moved, so comments and layout stay. A try takes some 20 ms on 18 cores in a
/// development build.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefineSound {
    /// The sound file (`.sound`), named as [`Spectrogram::sound`] is.
    pub sound: PathBuf,
    /// The recording, named the same way.
    pub against: PathBuf,
    /// Where the refined file goes, named as [`FitSound::path`] is: `sound` itself unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The most renders: 1,000 unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tries: Option<u32>,
}

/// What `refine_sound` answers: where it wrote the file, what it moved, and how near it came.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refined {
    pub path: PathBuf,
    /// How far the file was from the recording before, in dB, as `compared` measures it after.
    pub before_db: f32,
    /// How many numbers the search could move, and how many it moved.
    pub numbers: u32,
    pub changed: u32,
    /// How many times it rendered the file.
    pub tries: u32,
    /// The refined file compared with the recording, `against`, as `spectrogram` compares them
    /// over the whole of both at its size.
    pub compared: Compared,
}

/// What `spectrogram` answers: the PNG's `path` and size, what it measured of the sound, and how
/// it differs from `against`'s.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Heard {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    #[serde(flatten)]
    pub facts: SoundFacts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compared: Option<Compared>,
}

/// The most regions a [`Compared`] names.
pub const MOST_REGIONS: usize = 8;

/// How a sound differs from another, `against`, over the time and frequencies drawn.
///
/// Each sound's level at a pixel of the spectrogram counts as -80 dBFS where it's quieter. Pixels
/// where both are that quiet don't count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compared {
    /// What `against` measures, over the same time and frequencies.
    pub against: SoundFacts,
    /// The mean difference in level over the pixels that count, in dB: 0 for the same sound. A
    /// smaller distance is a closer match.
    pub distance_db: f32,
    /// The regions that differ most, most first, at most [`MOST_REGIONS`].
    pub regions: Vec<SoundRegion>,
    /// How many more regions differ, past [`MOST_REGIONS`].
    pub more: u32,
}

/// Where two sounds differ, by 6 dB or more a pixel on average.
///
/// The spectrogram is split into 16 stretches of time and into octaves centered on 31.25 Hz,
/// 62.5 Hz and on up by octaves through 1 kHz to 16 kHz. A region is neighboring parts that differ
/// the same way: the sound louder by more than 3 dB on average, quieter, or as loud with its
/// energy elsewhere, as at another pitch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SoundRegion {
    /// From and to, in seconds from the start.
    pub seconds: [f64; 2],
    /// From and to in Hz, its octaves' edges within what's drawn.
    pub hz: [f32; 2],
    /// The mean difference in level: positive where the sound is louder than `against`.
    pub level_db: f32,
    /// Its share of the whole difference, from 0 to 1.
    pub share: f32,
    /// The frequency each sound is loudest at in it, the sound's and then `against`'s, placed
    /// between rows. 0 for one at -80 dBFS or quieter throughout.
    ///
    /// It's as fine as the spectrogram's window. Over the whole sound that's about 23 Hz, a third
    /// of a semitone at 1 kHz. Over fewer octaves the window widens, so `hz` round a region sees
    /// its pitch finer.
    pub loudest_hz: [f32; 2],
    /// How far the sound's loudest frequency is above `against`'s, in cents (1,200 an octave). 0
    /// where either is 0.
    pub cents: f32,
}

/// What a sound measures, as a game decodes it: both channels, at the file's rate.
///
/// Levels are dBFS: 0 is full scale, and [`SoundFacts::FLOOR_DB`] stands for silence or quieter.
/// The spectrum's facts come from the frames the spectrogram draws. Those cover the whole sound
/// up to 4,096 frames a column, some 47 s at 44.1 kHz over 512 columns, and longer ones in parts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SoundFacts {
    pub seconds: f64,
    /// Frames a second.
    pub rate: u32,
    /// The loudest sample's level.
    pub peak_db: f32,
    /// The level of the mean of every sample's square.
    pub rms_db: f32,
    /// Samples at full scale or past it, each channel's counted: more than a few is clipping.
    pub clipped: u64,
    /// Seconds before the first sample and after the last that reach -60 dBFS.
    pub silent: [f64; 2],
    /// The frequency with the most energy.
    pub loudest_hz: f32,
    /// The spectrum's centroid, the mean frequency by energy: higher sounds brighter.
    pub centroid_hz: f32,
    /// The shares of energy below 250 Hz, from 250 Hz to 4 kHz, and above 4 kHz. They sum to 1,
    /// or are all 0 for silence.
    pub bands: [f32; 3],
    /// The spectrogram's lowest and highest frequencies: its bottom and top rows.
    pub low_hz: f32,
    pub high_hz: f32,
}

impl SoundFacts {
    /// The level that stands for silence, and for anything quieter.
    pub const FLOOR_DB: f32 = -120.0;
}

/// The most frames a `frames` captures.
pub const MOST_FRAMES: u32 = 1_000;

/// The most bytes of pixels a `frames` holds until its PNGs are written.
///
/// The bytes are `count` frames of its `rect`, or of the view as it is when asked, at four bytes a
/// pixel.
pub const MOST_FRAMES_BYTES: u64 = 1 << 30;

/// What `frames` takes: how many frames of the view to capture in a row, none skipped.
///
/// They're PNGs in `dir`, an absolute path to a directory that exists. They're named
/// `frame-0001.png`, `frame-0002.png` and on, over any files of those names there.
///
/// The first is the frame after one comes back with nothing on its way to the GPU, as `capture`
/// waits for, or after 10 s all the same. Each frame says whether it showed what was on its way.
/// They show the view as shown, with the viewport's settings, or what `view_mode` says in place of
/// its light. They come from frames not published to a view's memory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frames {
    pub dir: PathBuf,
    /// 1 to [`MOST_FRAMES`].
    pub count: u32,
    /// Each frame's viewpoint in turn, drawn like the viewport's is.
    ///
    /// The last is held for the frames after, as a scripted move and a hold. Frames while it waits
    /// for what's on its way are drawn from the first. Empty means the view's own: the viewport's
    /// or the game's. Each is checked, and its rotation normalized, like `viewport` does.
    #[serde(default)]
    pub viewpoints: Vec<Viewpoint>,
    /// The part of each frame to keep, `[x, y, width, height]` in pixels from the view's top left.
    ///
    /// It's cropped to the view as each frame comes back. Without it, the whole view.
    #[serde(default)]
    pub rect: Option<[u32; 4]>,
    /// As [`Capture::view_mode`].
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
}

/// What `frames` answers: each frame captured, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Framed {
    pub frames: Vec<FrameShot>,
}

/// A frame `frames` captured.
///
/// It has its PNG and size, the ticks run in it, whether textures or meshes were still on their way
/// to the GPU ([`Captured::streaming`]), and its viewpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameShot {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub ticks: u64,
    pub streaming: bool,
    pub viewpoint: Viewpoint,
}

/// What `view` takes: the memory to publish the view into, as [`view::Reader::name`] names it, or
/// `None` to stop.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    #[serde(default)]
    pub memory: Option<String>,
}

/// What `input` takes: the events to hand the game's layers, in order, with the ticks to
/// [wait](InputEvent::Wait) between them, and how long to hold what they press.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub events: Vec<InputEvent>,
    /// The ticks to hold the keys and buttons the events press and leave down, after the last
    /// event: 1 to 10,000, with the waits.
    ///
    /// - The engine releases them as the frame after the last of those ticks starts. It then
    ///   answers with the [`Status`], like `step` does. Until then, frames run no tick past it.
    /// - The next tick to run sees the release.
    /// - Events that leave nothing down, such as a click's, just run the ticks.
    /// - While paused, the hold steps its ticks.
    /// - Without it or a wait, `input` answers [`Handed`] at once, before a tick sees the events.
    /// - Without it, keys stay down until an event releases them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<u64>,
}

/// An event `input` hands the game's layers, as its window would: `{"key":{"key":"KeyW",
/// "pressed":true}}`, a key naming it, holding what it takes; `"cursor_left"` for one taking
/// nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InputEvent {
    /// A key went down or up, by position.
    ///
    /// The key is named as its W3C UI Events `code` names it, such as `KeyW`, or as winit names it.
    /// winit names `MetaLeft` and `MetaRight` `SuperLeft` and `SuperRight`. `repeat` marks a held
    /// key's repeats.
    Key {
        key: String,
        pressed: bool,
        #[serde(default)]
        repeat: bool,
    },
    /// Text a key's press typed, after it.
    Text(String),
    /// The cursor moved over the view, to `[x, y]` pixels from its top left.
    Cursor([f64; 2]),
    /// The cursor came over the view.
    CursorEntered,
    /// The cursor left the view.
    CursorLeft,
    /// The mouse's raw motion, `[x, y]` in its own units, positive right and down.
    ///
    /// It moves no cursor. It's for looking about with the cursor grabbed.
    Motion([f64; 2]),
    /// A mouse button went down or up.
    Button { button: Button, pressed: bool },
    /// The wheel or a touchpad scrolled: positive `y` up, and positive `x` left.
    Scroll(Scroll),
    /// The view gained or lost the keys.
    Focused(bool),
    /// Ticks to run before the events after it are handed.
    ///
    /// It serves a key held across a jump, or a click once a unit has walked. A wait of 0 waits for
    /// none. While paused, the ticks are stepped, and frames run no tick past them. `input` then
    /// answers with the [`Status`] once the last event is handed, or its hold ends.
    Wait(u64),
    /// The cursor moved to where the view shows an entity, by ID or name, or a point of the world.
    ///
    /// The cursor goes to the pixel `world_to_screen` answers as `at`. It's read as the event is
    /// handed, so a moving target is aimed at where it is then.
    Aim(Aimed),
    /// A gamepad's button went down or up. `pad` numbers the gamepad, 0 if left out. A trigger's
    /// press as a button is `left_trigger` or `right_trigger`, apart from its travel.
    PadButton {
        #[serde(default)]
        pad: u32,
        button: PadButton,
        pressed: bool,
    },
    /// A gamepad's stick moved to `value`, `[x, y]`: right and up positive, of length at most 1,
    /// `[0, 0]` at rest.
    PadStick {
        #[serde(default)]
        pad: u32,
        stick: Stick,
        value: [f32; 2],
    },
    /// A gamepad's trigger moved to `value`: 0 at rest, 1 all the way.
    PadTrigger {
        #[serde(default)]
        pad: u32,
        trigger: Trigger,
        value: f32,
    },
    /// An action a layer binds, by name as `actions` lists it, set to `value`.
    ///
    /// It's handed as the events of the first binding that gives the value, on pad 0, like a
    /// player's keys or stick would be. It's also handed as the events of the other bindings let go
    /// of. Keys and buttons give only -1, 0 and 1. Sticks and triggers give values between. A point
    /// ([`ActionKind::Point`]) is handed as [`InputEvent::Aim`] at it, so it's where the cursor
    /// then meets the plane, and needs `view` ([Grants](crate#grants)).
    Action {
        name: String,
        /// A button's 1, pressed, the default, or 0; an axis's -1 to 1; a pair of axes' `[x, y]`; a
        /// point's `[x, y]` in the world.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<ActionValue>,
    },
}

/// What an [`InputEvent::Aim`] aims at: `"Enemy 1"`, an entity by ID or name, or `[x, y, z]`, a
/// point of the world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "an entity's ID or name, or a point's `[x, y, z]`"
)]
pub enum Aimed {
    Entity(String),
    Point([f64; 3]),
}

/// An action's value, as [`InputEvent::Action`] sets it.
///
/// A number for a button or an axis, `[x, y]` for a pair of axes, each from -1 to 1. A pair longer
/// than 1 is treated as length 1, like the game's `Actions` makes keys held diagonally. A point's
/// is `[x, y]` in the world, on the plane z = 0, which the cursor is aimed at as
/// [`InputEvent::Aim`] aims.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "an action's `value`: a number, or `[x, y]` for a pair of axes or a point"
)]
pub enum ActionValue {
    Axis(f32),
    Axis2([f32; 2]),
}

/// A gamepad's button, by position as keys are.
///
/// `south` is Xbox's A and PlayStation's Cross, `select` View and Create, `start` Menu and Options.
/// Shoulders are the bumpers above the triggers; thumbs are the sticks pressed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadButton {
    South,
    East,
    North,
    West,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
    Select,
    Start,
    Mode,
    LeftThumb,
    RightThumb,
    #[serde(rename = "dpad_up")]
    DPadUp,
    #[serde(rename = "dpad_down")]
    DPadDown,
    #[serde(rename = "dpad_left")]
    DPadLeft,
    #[serde(rename = "dpad_right")]
    DPadRight,
}

/// A gamepad's stick: `"left"` or `"right"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stick {
    Left,
    Right,
}

/// A gamepad's trigger: `"left"` or `"right"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Left,
    Right,
}

/// A stick's way: `"left"`, `"right"`, `"down"` or `"up"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Down,
    Up,
}

/// What `actions` answers: the game's controls, from the top layer down. Actions come in the order
/// each layer first bound them, and other controls in the order it listed them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionList {
    pub actions: Vec<Action>,
    /// What the layers read apart from their actions, such as a look by the mouse or a click.
    #[serde(default)]
    pub controls: Vec<Control>,
}

/// An action as `actions` lists it. `input`'s [`InputEvent::Action`] sets it by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// As the layer's code writes it in debug output, such as `Jump`.
    pub name: String,
    /// The layer's type's name, without its path.
    pub layer: String,
    pub kind: ActionKind,
    /// What it does in the game, as the layer says: what its value moves, in what units, and when.
    /// `None` where the layer doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does: Option<String>,
    /// Each binding's sources, in the order bound: a button's one; an axis's negative then
    /// positive; a pair of axes' left, right, down and up; a point's [`Source::Pointer`]. They're as
    /// bound now, with the player's own bindings over the game's.
    pub bindings: Vec<Vec<Source>>,
}

/// A control a layer reads apart from its actions, as `actions` lists it. `input` hands it as its
/// events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Control {
    /// The layer's type's name, without its path.
    pub layer: String,
    pub reads: Reads,
    /// What it does in the game, as the layer says, with its units, as a look's radians a unit.
    pub does: String,
}

/// What a [`Control`] reads, named as `input` hands it: a [`Source`], such as `{"button":"left"}`;
/// or the mouse's `"motion"`, `"scroll"` or `"cursor"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "a source, as `{\"key\":\"Escape\"}`, or `\"motion\"`, `\"scroll\"` or `\"cursor\"`"
)]
pub enum Reads {
    Source(Source),
    Pointer(Pointer),
}

/// The mouse's input that isn't a button: its raw `motion`, as a look reads it with the cursor
/// grabbed; its wheel's `scroll`; or where the `cursor` is, as an aim or a click reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pointer {
    Motion,
    Scroll,
    Cursor,
}

/// How an action reads its bindings: as a button, held or not; an axis, -1 to 1; a pair of axes,
/// across and up; or a point, where the pointer points in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Button,
    Axis,
    Axis2,
    Point,
}

/// What a binding reads, named as `input` hands it: `{"key":"KeyW"}`, `{"button":"left"}`,
/// `{"pad_button":"south"}`, a stick's way `{"pad_stick":["left","up"]}`, or
/// `{"pad_trigger":"right"}`'s travel.
///
/// `"pointer"` is where the pointer points in the world, on the plane z = 0, which only a point
/// reads. `"unbound"` is nothing: the player gave the source there to another action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Key(String),
    Button(Button),
    PadButton(PadButton),
    PadStick(Stick, Direction),
    PadTrigger(Trigger),
    Pointer,
    Unbound,
}

/// A mouse button: `"left"`, `"right"`, `"middle"`, the side buttons `"back"` and `"forward"`, or
/// another by its number, `{"other":9}`, which differs by platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

/// How far a scroll went: `{"lines":[x, y]}`, a wheel's notches, or `{"pixels":[x, y]}`, a
/// touchpad's.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scroll {
    Lines([f32; 2]),
    Pixels([f64; 2]),
}

/// Where the view is seen from and how.
///
/// The view is seen from `position`, in `f64`s like the engine's positions, turned by `rotation`, a
/// unit quaternion, through `projection`. World space is right-handed with +Y up. A viewpoint
/// without rotation looks down -Z, with +X to its right and +Y up.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Viewpoint {
    pub position: [f64; 3],
    pub rotation: [f32; 4],
    pub projection: Projection,
}

impl Viewpoint {
    /// Whether each of its numbers is finite.
    pub fn is_finite(&self) -> bool {
        let projection = match self.projection {
            Projection::Orthographic { height, near, far } => [height, near, far],
            Projection::Perspective { fov, near } => [fov, near, 0.0],
        };
        self.position.iter().all(|number| number.is_finite())
            && (self.rotation.iter())
                .chain(&projection)
                .all(|number| number.is_finite())
    }
}

/// How a viewpoint projects onto the view, fitted to its aspect ratio.
///
/// Written `{"Orthographic":{"height":2.0,"near":-1.0,"far":1.0}}` or
/// `{"Perspective":{"fov":1.0472,"near":0.01}}`, as `entity` gives a camera's `projection`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Projection {
    /// Without perspective, as 2D games draw: the view spans `height` world units bottom to top,
    /// showing what's `near` to `far` in front. It projects if `height` is a positive normal
    /// number, and `near` and `far` are finite and differ.
    Orthographic { height: f32, near: f32, far: f32 },
    /// With perspective, as 3D games draw: the view spans `fov` radians bottom to top, showing
    /// what's at least `near` in front, however far. It projects if `fov` is more than 0 and less
    /// than π, and `near` is a positive normal number.
    Perspective { fov: f32, near: f32 },
}

/// An outline round what the view shows of some entities and every entity under each.
///
/// - `ids` are 16 hex digits. A model's nodes or a prefab's entities are among those under one.
/// - Where the entities touch, they make one shape, in one `color`: linear RGBA, alpha not
///   multiplied in.
/// - `width` is the solid band reaching out from their pixels, in view pixels. A width past 8
///   draws 8. A glow, at up to half the band's alpha, fades over as far again past the band.
///
/// No IDs, or IDs no entity has, outline nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outline {
    pub ids: Vec<String>,
    pub color: [f32; 4],
    pub width: f32,
}

/// A world axis plane, by its two axes: `"xy"`, 2D games' plane; `"xz"`, the ground; or `"yz"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plane {
    Xy,
    Xz,
    Yz,
}

/// What `viewport` takes: each part of the viewport left out to keep it, `null` to give it back to
/// the game, or its value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewportSettings {
    /// In place of the game's own; its rotation is normalized.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub viewpoint: Option<Option<Viewpoint>>,
    /// In place of any the game's layers draw.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub outline: Option<Option<Outline>>,
    /// The plane of a grid fitted to the view, as the editor draws one.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub grid: Option<Option<Plane>>,
    /// Whether colliders' outlines show, in place of the game's choice.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub colliders: Option<Option<bool>>,
    /// What shows in place of the light ([`ViewMode`]).
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub view_mode: Option<Option<ViewMode>>,
    /// The passes left out ([`Pass`]), in any order. A pass named twice is left out once. An empty
    /// list, like `null`, gives the part back to the game.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub skip: Option<Option<Vec<Pass>>>,
    /// The most frames a second an embedded run renders, 1 or more, like a window's frame rate
    /// limit. The run renders no more than its client takes either way.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_fps: Option<Option<NonZeroU32>>,
    /// The share of the view's pixels rendered across and down, from 0.25 to 1, in place of the
    /// game's own.
    ///
    /// A game's graphics settings set it the same way. Any run takes it, headless ones too. A scale
    /// outside that range, or not a number, is refused.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub render_scale: Option<Option<f32>>,
}

/// A pass of the view the viewport can leave out, to find which makes what the view shows.
///
/// Each pass is named as the world `Environment`'s field that turns it on, or `shadows`, the
/// lights' field. The view draws as it would if the environment were without the pass, with every
/// frame as valid. The game, its environment and lights among it, is unchanged, and a capture of
/// the game's own view shows it as it is. A pass the view doesn't run leaves nothing out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pass {
    /// Ambient occlusion: the light from all around reaches every point whole.
    AmbientOcclusion,
    /// Reflections: what's opaque shows the sky's specular light in their place.
    Reflections,
    /// The lights' shadows: none casts any.
    Shadows,
    /// Height fog.
    Fog,
    /// Bloom.
    Bloom,
    /// Depth of field.
    DepthOfField,
    /// Motion blur.
    MotionBlur,
    /// Antialiasing, temporal or SMAA: each pixel shows what's at its center, drawn without an
    /// offset. Given back, temporal antialiasing starts afresh.
    Antialiasing,
    /// Color grading: the view's light as it's drawn.
    ColorGrading,
    /// The lens's vignette, chromatic aberration and grain.
    Lens,
    /// Auto exposure: the view is exposed at the environment's exposure.
    AutoExposure,
}

impl Pass {
    /// Every pass, in the order of its variants.
    pub const ALL: [Self; 11] = [
        Self::AmbientOcclusion,
        Self::Reflections,
        Self::Shadows,
        Self::Fog,
        Self::Bloom,
        Self::DepthOfField,
        Self::MotionBlur,
        Self::Antialiasing,
        Self::ColorGrading,
        Self::Lens,
        Self::AutoExposure,
    ];
}

/// What the view shows in place of its light, to see how it's made.
///
/// It's one of:
///
/// - a part of what lit shading takes or makes where models draw, by name, as `"roughness"`;
/// - an image the frame makes, by the debug name RenderDoc and ARCHITECTURE.md's Rendering give it,
///   as `{"image":"view depth"}`.
///
/// It shows as drawn, without antialiasing's offset or the metered exposure.
///
/// - A part of shading shows nothing after it: no antialiasing, fog, depth of field, motion blur,
///   bloom, color grading, lens or sky, and black behind what's drawn. An unlit material shows its
///   base color, and black for the rest, because it doesn't read the rest. So do sprites, circles
///   and text. Particles don't draw, because they aren't surfaces. Lines, grids and the canvas draw
///   as usual.
/// - An image takes the whole view on its own. It comes from a frame drawn like the game's except
///   for antialiasing, so every pass's images except antialiasing's are there, as `images` lists
///   them.
///
/// A capture PNG's pixel reads as each variant says. A value of 0 to 1 is its byte over 255, in
/// red, green and blue alike.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ViewMode {
    /// The base color (texture, vertices and factor), stored as a texture's sRGB colors; a
    /// specular-glossiness material's diffuse color.
    BaseColor,
    /// The normal in the world as shading turns it, normal map included.
    ///
    /// Each axis, from -1 to 1, is its byte over 255, times 2, less 1: X in red, Y in green and Z
    /// in blue.
    Normal,
    /// The normal before its normal map, read as [`ViewMode::Normal`].
    VertexNormal,
    /// 0 for a specular-glossiness material.
    Metallic,
    /// As shading takes it: from 0.045, the least it takes, to 1, widened where the normal turns
    /// across the pixel.
    Roughness,
    /// The share of ambient light that reaches it, as shading takes it: its material's occlusion
    /// map's and the view's ambient occlusion's.
    Occlusion,
    /// The light it gives off, its emissive, read as [`ViewMode::BaseColor`], past 1 shown as 1.
    Emissive,
    /// What it reflects head-on, as the frame's lights take it: a metallic-roughness material's
    /// 0.04 mixed with its base color by how metallic it is; a specular-glossiness material's
    /// specular color. Read as [`ViewMode::BaseColor`].
    SpecularColor,
    /// The light the frame's lights shade it with, the sun's among them, shadows and all, exposed
    /// and tonemapped as the view's light is.
    DirectLight,
    /// The sky's diffuse and specular light, darkened by occlusion. This and the next three read as
    /// [`ViewMode::DirectLight`].
    SkyLight,
    /// The view's reflection. It takes the place of as much of the sky's specular light.
    Reflection,
    /// The light it diffuses, the frame's lights' and the sky's.
    ///
    /// With [`ViewMode::SpecularLight`], it's all the light the view shows of it except its
    /// emissive.
    DiffuseLight,
    /// The light it reflects: the frame's lights' highlights, the sky's specular light and the
    /// view's reflection.
    SpecularLight,
    /// The view's reflection as its ray found it, before the blur by roughness.
    ///
    /// It's the light found times how far it's trusted, black where it found nothing. It covers
    /// every opaque surface, at any roughness. Read as [`ViewMode::DirectLight`].
    TracedReflection,
    /// Why each opaque surface's reflection ray found what it did, or nothing, by color:
    ///
    /// - Red: how far behind what's there it passed. Green: how far it's trusted, so a trusted hit
    ///   is green.
    /// - Orange: found where the frame before didn't show, whose light it reads.
    /// - Magenta: found from behind a surface no back face bounds.
    /// - Gray: found nothing opaque.
    /// - Yellow: found its own surface, within 2 pixels.
    /// - Cyan: turned back toward the view.
    /// - Navy: passed its reach. Blue: left the view. White: took its last step.
    /// - Black: nothing opaque, or the view has no reflections.
    ReflectionRays,
    /// The view's light as paths traced through its models find it, [`PATH_SAMPLES`] a pixel.
    ///
    /// It's light as it travels, as Cycles renders it, read as [`ViewMode::DirectLight`]: emitters
    /// light what they face, and nothing is clamped. It leaves out fog, haze, skinned meshes and
    /// games' own shaders. The view grows less noisy frame by frame. A capture waits until every
    /// pixel has taken all its paths, at most 25 s. After that, it fails with `api.path_traced`,
    /// saying how many each took. A GPU without ray queries, as macOS's are, traces the same
    /// light several times slower.
    PathTraced,
    /// An image the frame makes, by debug name, read by its kind:
    ///
    /// - colors: as they are, high dynamic range tonemapped like the view's light is;
    /// - depth: as `1 + log2(depth) / 24`, white at the near plane and a 24th darker each time the
    ///   distance doubles, black where nothing drew;
    /// - IDs and a visibility buffer: a color per value, black for 0;
    /// - motion, in world units, and normals: read as [`ViewMode::Normal`], -1 to 1;
    /// - one float a pixel: as its value.
    ///
    /// An image the frame doesn't make shows black, warning `renderer.no_image`.
    Image(String),
}

/// The most bytes a [`ViewMode::Image`]'s name has.
pub const MOST_IMAGE_NAME: usize = 64;

/// The paths a pixel takes when the view shows [`ViewMode::PathTraced`].
pub const PATH_SAMPLES: u32 = 1_024;

/// What `viewport` answers: the viewport once set, each part `None` where it's the game's own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewportState {
    pub viewpoint: Option<Viewpoint>,
    pub outline: Option<Outline>,
    pub grid: Option<Plane>,
    pub colliders: Option<bool>,
    /// `None` from an engine older than view modes.
    #[serde(default)]
    pub view_mode: Option<ViewMode>,
    /// The passes left out, in [`Pass::ALL`]'s order, each once, never empty. `None` from an engine
    /// older than passes left out.
    #[serde(default)]
    pub skip: Option<Vec<Pass>>,
    /// `None` from an engine older than the cap, too.
    #[serde(default)]
    pub max_fps: Option<NonZeroU32>,
    /// `None` from an engine older than the render scale, too.
    #[serde(default)]
    pub render_scale: Option<f32>,
    pub by: By,
    /// How many times the viewport has changed in the run.
    ///
    /// A shared frame gives it as the revision it drew with ([`view::Frame::viewport_revision`]). A
    /// `viewport` that changes no part's value or setter doesn't count.
    pub revision: u64,
    /// The run's number, as `logs` gives it.
    ///
    /// By it, a client tells a restarted game, whose viewport starts afresh, from an unchanged
    /// viewport.
    pub run: u64,
    /// The viewpoint the last frame handed to the renderer drew from, the viewport's or the game's.
    ///
    /// `None` before the first frame, and while the viewpoint has a number that isn't finite, which
    /// JSON can't carry. A `viewport` setting a viewpoint answers before a frame draws with it.
    pub seen: Option<Viewpoint>,
}

/// Who set each part of the viewport, by the name it said hello with; `None` where it's the game's
/// own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct By {
    pub viewpoint: Option<String>,
    pub outline: Option<String>,
    pub grid: Option<String>,
    pub colliders: Option<String>,
    #[serde(default)]
    pub view_mode: Option<String>,
    #[serde(default)]
    pub skip: Option<String>,
    #[serde(default)]
    pub max_fps: Option<String>,
    #[serde(default)]
    pub render_scale: Option<String>,
}

/// What `overlays` takes: the debug overlays a development build's game shows over its view.
///
/// Overlays are named as [`Overlaid`] lists them, in any case, with `_` and `-` matching a space.
/// `only` turns every overlay off first. Then `on` turns its own on, and `off` its own off. A name
/// in both is refused. A part left out keeps what it was. A name no overlay has yet waits for a
/// game's overlay of that name ([`Overlaid::waiting`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlays {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub only: bool,
    /// The part of shading the view shows in place of its light, as the overlays' Render menu
    /// picks it; `null` for the light.
    ///
    /// It takes only parts of shading. The viewport's `view_mode` takes images and path tracing,
    /// and wins over this.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub view_mode: Option<Option<ViewMode>>,
    /// The passes the view leaves out, in place of those before. The viewport's `skip` adds its
    /// own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<Vec<Pass>>,
    /// Whether the overlays' bar shows, as the key below Esc opens and closes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar: Option<bool>,
}

/// What `overlays` answers: each overlay and whether it's on, then the Render menu's choices.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Overlaid {
    /// The engine's overlays, in the bar's order, while the game has them (`App::debug_overlays`).
    /// Then the game's, in the order it first asked for each.
    pub overlays: Vec<Overlay>,
    /// Names turned on that no overlay has yet, as given.
    pub waiting: Vec<String>,
    pub view_mode: Option<ViewMode>,
    /// In [`Pass::ALL`]'s order, each once.
    pub skip: Vec<Pass>,
    pub bar: bool,
}

/// A debug overlay, as [`Overlaid`] lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlay {
    pub name: String,
    pub group: OverlayGroup,
    pub on: bool,
    /// For an engine's World overlay that's on, the lines and labels it drew in the last frame.
    ///
    /// 0 says it found nothing to show, such as velocities with nothing that moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drew: Option<u32>,
}

/// The menu of the overlays' bar an [`Overlay`] is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayGroup {
    /// Numbers in a corner of the view: frame times, memory, the simulation, input, the network,
    /// the log.
    Stats,
    /// The Performance, Entities and Inspector panels.
    Inspect,
    /// Lines and labels in the world, which captures show: colliders, velocities, bounds and the
    /// like.
    World,
    /// A game's own, named as it asks for it.
    Game,
}

/// What `pick` takes: the view's pixel `at`, `[x, y]` from its top left, as `input`'s cursor and a
/// capture's PNG have it.
///
/// `within` is an entity's ID or name, as in an editor's pick. Where it's the root of the model
/// drawn at the pixel, or one of its nodes, the answer is the node drawn there rather than the
/// root. A `within` ID of no living entity is treated as none; a name fails with `ecs.no_entity`
/// or `ecs.ambiguous_name` ([Entities](crate#entities)).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub at: [f64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
}

/// What `pick` answers: the entity the view shows at the pixel, and its parent.
///
/// The entity comes by ID, with its name as [`Listed`] has it when answered. Its parent's ID and
/// name follow, as a unit's for its shape.
///
/// - For a model's node, the entity is the model's root, because tools change the root in its
///   place. That holds unless [`Pick::within`] names that root or one of its nodes.
/// - All are `None` outside the view or where no entity draws.
/// - Only the name is `None` for an entity gone by the answer, whose ID is kept. It's also `None`
///   for a connection without `read` of `Name`, which `view` alone doesn't give.
/// - The parent's are `None` for a root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picked {
    pub id: Option<String>,
    pub name: Option<String>,
    /// Absent from an engine older than parents in picks.
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub parent_name: Option<String>,
}

/// What `cast` takes: the view's pixel `at` to cast through, as [`Pick::at`], else the view's
/// middle, where a crosshair is.
///
/// `exclude` is an entity's ID or name, whose colliders the ray passes through, such as the
/// player's for a camera behind it. A shot in a game skips its shooter the same way. Without it,
/// the ray passes through the colliders the camera is inside, such as a first-person player's.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cast {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<String>,
}

/// What `cast` answers: the entity whose collider the ray hits first, as [`Picked`] names it.
///
/// Both are `None` where it hits nothing, and the rest are absent then.
///
/// - `point`: where it hits in the world.
/// - `normal`: the unit vector out of the surface there.
/// - `distance`: how far from the view's camera, in units.
///
/// A ray starting inside a collider hits it at 0, with a zero normal.
///
/// A 2D collider is hit where the ray meets the plane z = 0, which 2D physics lies in, if the
/// collider holds that point. Its normal is along Z, toward the camera. Of several colliders
/// holding the point, the hit is the one of the lowest ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
}

/// What `world_to_screen` takes: an `entity`, by ID or name, or a world `point`, `[x, y, z]`; one
/// of them.
///
/// An entity's point is the middle of its `bounds`, as `entity` answers them, else its origin.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldToScreen {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<[f64; 3]>,
}

/// What `world_to_screen` answers: where the view shows a point, from the viewpoint the last frame
/// drew.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenPoint {
    /// The world point projected.
    pub point: [f64; 3],
    /// The view's pixel there, `[x, y]` from its top left, as [`Pick::at`].
    ///
    /// `None` outside the view, behind the camera, or nearer than its near plane. It's given
    /// whether the point is hidden or not: a `pick` there says what shows.
    pub at: Option<[f64; 2]>,
    /// How far the view's camera turns to face the point, in radians right and up of the view's
    /// middle, about its own axes.
    ///
    /// `None` without perspective. A game turning its camera by mouse motion turns it by the motion
    /// times its sensitivity.
    pub turn: Option<[f64; 2]>,
    /// How far it is from the view's camera, in units.
    pub distance: f64,
}

/// What `images` answers: the images [`ViewMode::Image`] names that the reading frame made, in its
/// order, each name once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageList {
    pub images: Vec<FrameImage>,
}

/// An image a frame makes, as `images` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameImage {
    /// Its debug name, which [`ViewMode::Image`] takes, as RenderDoc and ARCHITECTURE.md's
    /// Rendering name it: `"view depth"`, `"bloom 1"`.
    pub name: String,
    /// What it holds, which says how a view mode reads it.
    pub kind: ImageKind,
    /// Its `[width, height]` in pixels, which a view mode stretches over the view.
    pub size: [u32; 2],
}

/// What an image a frame makes holds, as [`ViewMode::Image`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    Color,
    Hdr,
    Ids,
    Motion,
    Visibility,
    Depth,
    Scalar,
    Normals,
}

/// What `entities` takes: which entities to list, and the `fields` to read of each.
///
/// It lists those with component `with`, or all, in the order queries find them. It skips `skip`
/// and takes at most `take`, 100 by default.
///
/// - `roots`: only roots, in the order the world keeps them.
/// - `parent`: only the children of this entity, an ID or a name ([Entities](crate#entities)), in
///   their order. Refused with `api.bad_params` beside `roots`.
/// - `name`: only those whose name, as [`Listed`] has it, holds this text, in any case.
///
/// The filters apply together. An entity that gains or loses a component while the game plays
/// moves in the order queries find them, so pages taken apart may skip it or list it twice.
///
/// A field is a component's type, for the whole component, or its type, `.` and a path as `get`
/// takes it: `Transform`, `Transform.translation`, `Sprite.rect[1]`.
///
/// Each part after `take` is left out when it's the default, so an engine older than it takes the
/// request.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entities {
    #[serde(default)]
    pub with: Option<String>,
    #[serde(default)]
    pub skip: usize,
    #[serde(default = "page")]
    pub take: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub roots: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

fn page() -> usize {
    100
}

/// What `entities` answers: how many in all, the page, and the types' revision, as `types` answers
/// it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityList {
    pub total: usize,
    pub entities: Vec<Listed>,
    /// 0 from an engine older than revisions of the types.
    #[serde(default)]
    pub types: u64,
}

/// An entity as `entities` lists it.
///
/// - Its ID.
/// - Its name: its `Name`'s, or else for a model's node the node's name in the model's file.
/// - Its parent's ID, and its children's, in order.
/// - Its components' types, in registration order.
/// - The values of the [`Entities::fields`] asked, by field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub id: String,
    pub name: Option<String>,
    pub parent: Option<String>,
    /// Empty from an engine older than lists of them.
    #[serde(default)]
    pub children: Vec<String>,
    pub components: Vec<String>,
    /// A field of a component it lacks is left out. The whole map is left out unless fields were
    /// asked.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub fields: serde_json::Map<String, Value>,
}

/// What `entity` takes: an entity's ID or name.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entity {
    pub id: String,
}

/// A sphere in world space, as `entity` answers `bounds`, in world units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sphere {
    pub center: [f64; 3],
    pub radius: f32,
}

/// A box along the world's axes, by its least and most corners, as `entity` answers `box`, in world
/// units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Box3 {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

/// An entity another touched, as `entity` answers `touching`.
///
/// It has the entity's ID, its name, and whether either's collider is a sensor, so they overlap
/// rather than push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Touching {
    pub id: String,
    pub name: Option<String>,
    pub sensor: bool,
}

/// What `entity` answers under `instance`, for an instance's entity: its root or one its prefab
/// gives.
///
/// - `root`, `prefab`: the root of the outermost instance whose prefab gives it, or its own root if
///   none does. Then that instance's prefab, by path from the asset root;
/// - `link`: likewise its own prefab, if it's an instance's root, nested or not. Only an outermost
///   instance's root unlinks;
/// - `overrides`: each component the prefab gives it that differs, by type name, with the differing
///   fields. A struct of named fields lists them by name, as a scene saves them; else `""` stands
///   for the whole component. Each is a path `revert` takes;
/// - `added`: the components the prefab doesn't give it, which a scene saves whole. The instance's
///   own components aren't listed: a root's `Transform` and `PrefabRoot`, and a `Parent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instanced {
    pub root: String,
    pub prefab: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default)]
    pub overrides: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub added: Vec<String>,
}

/// What `save_prefab` takes: the entity `id` (an ID or name) to save with its descendants, and the
/// prefab's `path`, if any.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavePrefab {
    pub id: String,
    #[serde(default)]
    pub path: Option<PathBuf>,
}

/// What `save_prefab` answers: the prefab's path, its name, and the ticks run as the link applied.
///
/// The path is from the asset root, as [`Status::scene`] names files. The name is its asset ID or
/// else its path, as values name it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPrefab {
    pub path: String,
    pub name: String,
    pub ticks: u64,
}

/// What `get` takes: an entity's ID or name, a component type, and a field's path, such as
/// `translation.x` or `rect[1]`, empty for the whole component.
///
/// A path may instead follow the type and `.`, as `Transform.translation`, like `entities` takes
/// fields. A path in `path` too goes after that one. `Operation::Set` and `Operation::Revert` take
/// paths the same way.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub id: String,
    pub component: String,
    #[serde(default)]
    pub path: String,
}

/// What `types` takes: which types to describe, and whether with their docs.
///
/// - `names`: component types or named types. Without any, every component type is described.
///   With some, only those, and the named types they hold, through every field and variant. A name
///   that no component or named type has is refused with `reflect.unknown_type`.
/// - `docs`: whether types and fields carry their docs, true by default. Without them the answer
///   holds only the types' shapes, a fraction of its size.
///
/// Each part is left out when it's the default, so an engine older than it takes the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Describe {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub docs: bool,
}

impl Default for Describe {
    fn default() -> Self {
        Self {
            names: Vec::new(),
            docs: true,
        }
    }
}

fn yes() -> bool {
    true
}

/// What `types` answers: the component types, the named types they hold, and their revision.
///
/// - `components`: in registration order.
/// - `types`: the named types, structs and enums, that the components are and hold, in description
///   order, each name unique.
/// - `revision`: changes with each change to them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Types {
    pub components: Vec<ComponentInfo>,
    pub types: Vec<TypeInfo>,
    /// 0 from an engine older than revisions of the types.
    #[serde(default)]
    pub revision: u64,
}

/// A component type: its name, as its description has it, and its default.
///
/// The default is the value an `add` without a value gives it. Else `refused` is the failure of
/// making one, as when it holds an entity, because an entity has no default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComponentInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Failure>,
}

/// A named type as reflection describes it: `{"name":"Spin","doc":...,"shape":{"struct":
/// {"fields":[...],"tuple":false}}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypeInfo {
    pub name: String,
    /// Its doc comment, its lines joined into paragraphs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doc: String,
    pub shape: Shape,
}

/// What a named type holds: a struct's fields, a tuple struct's named `0`, `1` and so on; an enum's
/// variants; or, `"opaque"`, nothing values give or take except `(opaque)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Struct { fields: Vec<FieldInfo>, tuple: bool },
    Enum(Vec<VariantInfo>),
    Opaque,
}

/// A struct's or variant's field.
///
/// - `name`: its name, which paths use.
/// - `type`: its type.
/// - `min`, `max`: the least and most its numbers, vectors' components and elements may be.
/// - `show`: how the Inspector shows it.
/// - `doc`: its doc comment.
/// - `default`: its own default, if its description gives one. It may be `null`, as an option's.
///   Without one, its type's default applies, as gg-engine's `Types::field_default` makes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Type,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Bound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Bound>,
    #[serde(default, skip_serializing_if = "Show::is_plain")]
    pub show: Show,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doc: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<Value>,
}

/// An enum's variant, its fields a tuple's if `tuple`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VariantInfo {
    pub name: String,
    pub fields: Vec<FieldInfo>,
    pub tuple: bool,
}

/// A field's type.
///
/// `"bool"`, `{"int":{"bits":32,"signed":true}}`, `"f32"`, `"f64"`, `"string"`, `"vec2"`, `"vec3"`,
/// `"vec4"`, `"dvec3"` (three `f64`s, as an entity's translation), `"quat"`, `"entity"`,
/// `"texture"`, `"model"`, `"font"`, `"prefab"`, `{"option":...}`, `{"list":...}`, `{"array":[...,
/// 4]}`, `{"named":"Transform"}`, a type `types` describes, or `"opaque"`, a field reflection
/// leaves as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    Bool,
    Int { bits: u8, signed: bool },
    F32,
    F64,
    String,
    Vec2,
    Vec3,
    Vec4,
    Dvec3,
    Quat,
    Entity,
    Texture,
    Model,
    Font,
    Prefab,
    Option(Box<Type>),
    List(Box<Type>),
    Array(Box<Type>, u32),
    Named(String),
    Opaque,
}

/// A field's `min` or `max`, as written: `{"int":-3}` or `{"float":0.5}`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bound {
    Int(i128),
    Float(f64),
}

/// How the Inspector shows a field: `"plain"`; `"degrees"`, an `f32` of radians in degrees; or
/// `"color"`, a `vec3` or `vec4` of linear color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Show {
    #[default]
    Plain,
    Degrees,
    Color,
}

impl Show {
    fn is_plain(&self) -> bool {
        *self == Self::Plain
    }
}

/// What `hash` answers: the world's content and layout hashes, 16 hex digits each, as recordings
/// write them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hash {
    pub content: String,
    pub layout: String,
}

/// What `assets` takes: the assets of `kind`, or all, in path order, skipping `skip` and taking at
/// most `take`, 100 by default.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assets {
    #[serde(default)]
    pub kind: Option<asset::AssetKind>,
    #[serde(default)]
    pub skip: usize,
    #[serde(default = "page")]
    pub take: usize,
}

/// What `assets` answers: how many of the kind in all, the page, and every ID file of the kind
/// whose asset isn't there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetList {
    pub total: usize,
    pub assets: Vec<ListedAsset>,
    pub orphans: Vec<ListedOrphan>,
}

/// An asset as `assets` lists it.
///
/// - `id`: 16 hex digits, or `None` while it has none.
/// - `path`: from the asset root, as [`Status::scene`] names files, spelled as on disk.
/// - `kind`.
/// - `loaded`: whether a layer has added it, by any path.
/// - `problem`: what's wrong with its ID file. It says why the asset has no ID, or why its ID isn't
///   the one its file holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedAsset {
    pub id: Option<String>,
    pub path: String,
    pub kind: asset::AssetKind,
    pub loaded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Failure>,
}

/// An ID file whose asset isn't there, as after a rename that left it behind.
///
/// It has its path from the asset root, its asset's kind, and the ID it holds, `None` if it doesn't
/// read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedOrphan {
    pub path: String,
    pub kind: asset::AssetKind,
    pub id: Option<String>,
}

/// What `ui` answers: the view's size in pixels, and each UI the layers added, in that order.
///
/// Nodes' `pixels` are in the view's pixels. The size is as the last frame handed it off, or 1,920
/// by 1,080 before one has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiList {
    pub view: [u32; 2],
    pub uis: Vec<ListedUi>,
}

/// A UI as `ui` lists it.
///
/// - `name`: the name its layer gave it.
/// - `asset`: its file's name, as values name a texture.
/// - `path`: its file's path from the asset root, as [`Status::scene`] names files.
/// - `theme`: the run's theme, by its path from the asset root. `None` for the engine's own alone.
/// - `drawn`: whether the last frame handed off drew anything of it.
/// - `showing`: whether it's shown, or hidden and still leaving.
/// - `runs`: how many runs of draws the last frame handed off took for it. A run starts where the
///   shader or the clip changes.
/// - `input`: whether it takes input.
/// - `focus`: the focused button's or widget's name.
/// - `data`: each name its file declares, with the value it holds. A color is `[r, g, b, a]`,
///   linear. A list is an array of its items, each an object of its `key` and its fields.
/// - `nodes`: in file order, each after its parent. Empty for a UI that isn't `showing`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListedUi {
    pub name: String,
    pub asset: String,
    pub path: String,
    pub theme: Option<String>,
    pub drawn: bool,
    pub showing: bool,
    pub runs: usize,
    pub input: bool,
    pub focus: Option<String>,
    pub data: serde_json::Map<String, Value>,
    pub nodes: Vec<UiNode>,
}

/// A UI's node as `ui` lists it:
///
/// - `name`, if its file gives one, with its item's key after a colon where a `for` made it; its
///   `kind`; its `parent`'s place among the nodes, `None` at the top;
/// - `key`: the key of the list's item it's made for. `style`: its style's name. `component`: the
///   one it's written in. Each is left out where it has none;
/// - its rectangle, `[x, y, width, height]` from the view's top left, +Y down. `rect` is in canvas
///   units, 1,080 to the view's height. `pixels` is in view pixels as a capture's PNG has them. A
///   scrolled list's children are where it scrolled them;
/// - `visible`: the node and each node above it are visible. A hidden node's rectangle has no
///   size;
/// - `text`: what a text or a control says, what's typed in a text field, or the choice of a
///   stepper or a drop-down. `value`: what a widget holds, except a text field;
/// - for a button or a widget, whether it's `disabled`, `focused`, or held `pressed`. A drop-down
///   is `pressed` while its options are open;
/// - `states`: the names of the states that hold of it, its flags and its control's too, as its
///   style's blocks name them;
/// - `opacity`: what it draws at, those above it counted. Left out at 1;
/// - its `offset`, `[x, y]` in canvas units, when it and what's in it are moved from where layout
///   put them. `rect` and `pixels` show the moved place. Left out while zero.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiNode {
    pub name: Option<String>,
    pub kind: UiKind,
    pub parent: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    pub rect: [f32; 4],
    pub pixels: [f32; 4],
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<UiValue>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pressed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    #[serde(default = "opaque", skip_serializing_if = "is_opaque")]
    pub opacity: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: [f32; 2],
}

fn opaque() -> f32 {
    1.0
}

fn is_opaque(opacity: &f32) -> bool {
    *opacity == opaque()
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(offset: &[f32; 2]) -> bool {
    *offset == [0.0; 2]
}

/// A UI node's kind, as its file names it. gg-ui's reference says what each is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiKind {
    Row,
    Column,
    Stack,
    Scroll,
    Text,
    Image,
    Bar,
    Spacer,
    Area,
    Prompt,
    Button,
    Toggle,
    Slider,
    Stepper,
    Dropdown,
    Field,
}

/// What a UI widget holds, as `{"number": 0.5}`.
///
/// It's a slider's number, whether a toggle is on, or the choice of a stepper or a drop-down by its
/// place among the options, from 0.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiValue {
    Number(f32),
    On(bool),
    Choice(usize),
}

/// What `press` takes: the button or widget to click, its UI, and the ticks to run after.
///
/// `ui` is the name the UI's layer gave it, needed only where several UIs have a node of the name.
/// `ticks` runs from 1 to 10,000.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Press {
    pub node: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticks: Option<u64>,
}

/// What `press` answers.
///
/// - `ui`, `node`: the UI and node clicked.
/// - `at`: the view pixel clicked, from its top left.
/// - `events`: what the UIs gave their layers of the click, in order, and of the Enter that steps a
///   stepper whose arrows aren't at its middle.
/// - `ticks`: the ticks run as it answered, as [`Status::ticks`].
///
/// An empty `events` means no UI took the click, as when another UI's node covers the node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pressed {
    pub ui: String,
    pub node: String,
    pub at: [f64; 2],
    pub events: Vec<UiEvent>,
    pub ticks: u64,
}

/// What a UI gave its layer of input: the UI's name, what happened, and of which node.
///
/// - `node`: every kind has one except `next`, `alt` and `back`.
/// - `value`: what a widget took, for `changed`. A text field's text is its node's text, which `ui`
///   lists.
/// - `by`: which way, -1 or 1, for `stepped` and `next`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiEvent {
    pub ui: String,
    pub kind: UiEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<UiValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<i32>,
}

/// What a UI's input did.
///
/// - `pressed`: a button was pressed, or Enter in a text field.
/// - `focused`: the focus moved to a node.
/// - `changed`: a widget took a value.
/// - `stepped`: a widget whose value is code's was stepped, such as a stepper without options.
/// - `next`: another tab was asked for. `alt` and `back`: those controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiEventKind {
    Pressed,
    Focused,
    Changed,
    Stepped,
    Next,
    Alt,
    Back,
}

/// Whether `method` may change the game, its world, run or files.
///
/// Every method except the reads ([`Method::reads`]) may, an unknown one too. An unanswered request
/// of such a method may have applied, so it's sent again only once a read says it hasn't.
pub fn changes(method: &str) -> bool {
    self::method(method).is_none_or(|method| !method.reads)
}

/// What an unanswered `method`'s error adds ([`Client::call`]): that it may have applied, if it
/// [`changes`] the game.
pub fn unanswered(method: &str) -> &'static str {
    if changes(method) {
        "; the game may have taken it, and it may yet apply, or have applied: read what it changes \
         before sending it again, or send it with the same `key`, which the game does once"
    } else {
        ""
    }
}

/// What a refusal of what a game's engine doesn't know adds, from a game of revision `theirs`
/// ([`Client::call`]): both revisions, if `theirs` isn't [`PROTOCOL`].
///
/// A game refuses a method, field or variant newer than its engine as it refuses a typo
/// ([Wire](crate#wire)). So the error says which side is older, and what to rebuild.
fn revisions(theirs: Option<u32>) -> Option<String> {
    let ours = PROTOCOL;
    match theirs {
        Some(theirs) if theirs == ours => None,
        Some(theirs) if theirs > ours => Some(format!(
            "; the game's engine speaks revision {theirs} of the tool API, newer than this \
             client's {ours}, so it may no longer take what this client sends: use a client built \
             against the game's engine"
        )),
        theirs => {
            let theirs = theirs.map_or_else(
                || "no revision of the tool API".to_owned(),
                |theirs| format!("revision {theirs} of the tool API"),
            );
            Some(format!(
                "; the game's engine speaks {theirs}, older than this client's {ours}, so it may \
                 not know what this client sends: rebuild the game against this client's engine"
            ))
        }
    }
}

/// What `snapshot` takes: a `path`, and whether to `quit`.
///
/// `path` is an absolute path in a directory that exists. Without it, the file goes in `snapshots`
/// beside the executable, named for the run, as `sandbox-4242-7.snapshot`. The newest 8 there are
/// kept, and older ones are removed as each is written. Those a client named stay, such as
/// `gg run`'s, in a directory of its own.
///
/// With `quit`, the run ends cleanly, like `quit` ends it, once the snapshot is written and
/// answered. Nothing applies between, so a run started again from the snapshot loses no edit
/// answered before.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quit: bool,
}

/// What `snapshot` answers: its path, the ticks run as it was taken, its entities, and its size in
/// bytes.
///
/// A restored run goes on from those ticks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshotted {
    pub path: PathBuf,
    pub ticks: u64,
    pub entities: usize,
    pub bytes: u64,
}

/// What `patch` takes: the jump table `dx tools hotpatch` printed, as printed.
///
/// The table names the patch's library, and maps each function it replaces to its new address.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub table: Value,
    /// Where to write a snapshot, if the game is to restart in place with the patch.
    ///
    /// It's for a patch whose types are laid out unlike the code the game runs. The game:
    ///
    /// - snapshots its world here with the code it runs;
    /// - ends its layers;
    /// - applies the patch;
    /// - builds itself again with the patch's code (`App::hot`);
    /// - restores the snapshot.
    ///
    /// Only for a game whose session says it can ([`Session::hot`]). Lockstep peers each get their
    /// own path, and both restart before the same tick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<PathBuf>,
}

/// What `patch` answers: the ticks run as the patch applied.
///
/// The next tick is the first to run the patched code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Patched {
    pub ticks: u64,
    /// How the restart in place went, for a patch that asked for one ([`Patch::restart`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarted: Option<Restarted>,
}

/// How long each stage of a restart in place took, in milliseconds ([`Patch::restart`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restarted {
    /// Writing the snapshot, with the code the game ran.
    pub snapshot_ms: u64,
    /// Ending the layers and dropping the world, the renderer and what else the run held.
    pub teardown_ms: u64,
    /// Loading the patch's library.
    pub apply_ms: u64,
    /// Building the game again with the patch's code.
    pub build_ms: u64,
    /// Starting a renderer, loading the layers and restoring the snapshot.
    pub restore_ms: u64,
    /// How far the process loaded the patch's library from the addresses its link gave, modulo
    /// 2^64.
    ///
    /// Added to an address in the library's symbols, it gives the process's address. The layers
    /// the restart built call `HotFn` with those addresses. `gg run` maps them in later patches by
    /// symbol name. `None` from an engine older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded: Option<u64>,
}

/// An authoring change to the world, as `apply` takes it.
///
/// Written `{"set":{"id":...,"component":...,"path":...,"value":...}}`: a key naming it, holding an
/// object of what it takes. It names entities by ID or name ([Entities](crate#entities)), and
/// carries values as [Values](crate#values) say.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    /// Spawns an entity with `components`, by type name, each its whole value.
    ///
    /// The entity is the last of `parent`'s children, or a root. Its ID is `id`, or one drawn,
    /// which [`Applied`] gives.
    Create {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        parent: Option<String>,
        #[serde(default)]
        components: serde_json::Map<String, Value>,
    },
    /// Spawns a copy of entity `id` and its descendants, the copy the last of its parent's
    /// children.
    ///
    /// Components are copied as they are, with references among them pointing to the copies. Each
    /// exclusive field (as a camera's `primary`) is false. IDs are `copies`, `id`'s copy's first,
    /// each parent's before its children's. Otherwise they're drawn ones, which [`Applied`] gives.
    Duplicate {
        id: String,
        #[serde(default)]
        copies: Vec<String>,
    },
    /// Despawns entity `id` and its descendants.
    Delete { id: String },
    /// Gives entity `id` a `component` it hasn't: `value`, or the type's default.
    Add {
        id: String,
        component: String,
        #[serde(default)]
        value: Option<Value>,
    },
    /// Takes entity `id`'s `component` away.
    Remove { id: String, component: String },
    /// Sets the field at `path`, such as `translation.x`, of entity `id`'s `component` to `value`.
    ///
    /// An empty path sets the whole component. An exclusive field set true is made false on every
    /// other entity with the component.
    Set {
        id: String,
        component: String,
        #[serde(default)]
        path: String,
        value: Value,
    },
    /// Makes entity `id` the last of `parent`'s children, or a root for `null`.
    ///
    /// It keeps its `Transform`, so it moves with its new parent. With `in_place`, it keeps its
    /// place in the world, like an editor's reparent does. The same edit then sets its transform
    /// to its place in the new parent's space, as the request finds the two. Any shear between
    /// them is lost.
    Reparent {
        id: String,
        /// Required, `null` for a root, so that one left out isn't treated as a root.
        #[serde(deserialize_with = "Option::deserialize")]
        parent: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        in_place: bool,
    },
    /// Unlinks the prefab instance rooted at entity `id`, taking its `PrefabRoot` away.
    ///
    /// Its entities stay as they are, under their IDs, and are its own from then on.
    Unlink { id: String },
    /// Sets the field at `path` of entity `id`'s `component` to what the instance's prefab has
    /// there.
    ///
    /// An empty path sets the whole component. It works for an instance's root, on all except its
    /// own `Transform`, or for an entity an instance's prefab gives.
    Revert {
        id: String,
        component: String,
        #[serde(default)]
        path: String,
    },
}

/// What `apply` takes: an edit's operations, applied in order, and a `gesture`.
///
/// `gesture` numbers a client's gesture, such as a drag or a number typed. It's the same for all
/// the gesture's sets.
///
/// - A set of the field the client's last edit set, in the same gesture, joins that edit. It takes
///   its value and keeps what undoes it, so the gesture undoes whole, of one entity or several.
/// - Any other edit of the client's that reaches the world ends the gesture, refused there or not.
///   An edit refused as it's read (a bad ID, an unknown type, a value of another kind) doesn't.
/// - A client's edits are those of every connection of its name. So a gesture's number must be
///   unique across them, as one counted from a random start is.
/// - With a gesture, an apply is only sets, each of one component's field, no two of one entity.
///   Otherwise it's refused with `api.bad_params`.
///
/// `play` changes only the copy a project's game plays, like its ticks do. So a test's setup stays
/// out of the world as edited: `stop` drops it, and a scene save leaves it out.
///
/// - Undoing or redoing it steps only the copy too.
/// - Where no copy plays, as in a game that isn't a project's, it's any edit.
/// - It's refused while the game is stopped (`api.stopped`), as no copy plays.
/// - It's refused with a gesture (`api.bad_params`).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    pub operations: Vec<Operation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gesture: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub play: bool,
}

/// What `apply` answers: the ticks run as the edit applied, and the IDs its creates and duplicates
/// spawned, in order.
///
/// The next tick is the first after the edit.
///
/// `not_kept` is there only where a copy plays and the world as edited refused the edit the copy
/// took. It's the refusal, `play.not_kept`, naming the reason: a stop brings that world back
/// without the edit, and a scene save leaves it out. An edit of the copy alone (`play`) has none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    pub ticks: u64,
    pub entities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_kept: Option<Failure>,
}

/// What `undo` and `redo` take: whose last edit, and whether to force it.
///
/// `author` names whose edit, and is the client's own without one. `force` forces it over other
/// authors' later sets of what it changes.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Undo {
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

/// An edit, as `undo`, `redo` and `edits` give it: its author and operations in words, such as
/// ``set `Spin.speed` of 2b7e151628aed2a6``.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub author: String,
    pub operations: Vec<String>,
}

/// What `edits` takes: whose edits, by author name, and how many of each log's last.
///
/// - `author`: without one, every author's.
/// - `last`: the most edits of each list, `done` and `undone`, to answer, those `undo` and `redo`
///   would step first. Without it, all. Left out when `None`, so an engine older than it takes the
///   request.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edits {
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<usize>,
}

/// What `edits` answers: each author's log.
///
/// The logs are in the order the authors first edited. They're of the world the game runs, since a
/// world last took its place, as a restore does. `play` gives the copy copies of the logs, and
/// `stop` brings back the world as edited's logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub authors: Vec<Authored>,
}

/// An author's log: the operations, in words, of each edit `undo` and `redo` step through.
///
/// - `done`: each edit `undo` steps back through, the first applied first, so `undo` undoes the
///   last.
/// - `undone`: each edit `redo` steps through, the last undone last.
/// - `done_more`, `undone_more`: how many earlier edits of each list [`Edits::last`] left out.
///
/// A log keeps an author's last 1,000 edits done. Older ones are dropped, so `undo` can't reach
/// them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authored {
    pub author: String,
    pub done: Vec<Vec<String>>,
    pub undone: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "is_no_count")]
    pub done_more: usize,
    #[serde(default, skip_serializing_if = "is_no_count")]
    pub undone_more: usize,
}

fn is_no_count(count: &usize) -> bool {
    *count == 0
}

/// The names `logs`' `level` takes, the most severe first.
pub const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];

/// What `logs` takes: where to read from, how many, how severe, and how long to wait.
///
/// - `from`: the event to read from, an earlier answer's `next`, with its `run`. Without it, the
///   `last` events, or else all, from the oldest kept.
/// - `level`: the least severe to read, one of [`LEVELS`]. Without it, all the game's filter let
///   through.
/// - `code`: only events whose `code` starts with this, as `script.` or `play.not_kept`. `last`
///   then counts only those. Left out when `None`, so an engine older than it takes the request.
/// - `wait_ms`: how long to wait for an event if none is there, in milliseconds, 0 by default and
///   at most 10,000.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    #[serde(default)]
    pub from: Option<u64>,
    #[serde(default)]
    pub run: Option<u64>,
    #[serde(default)]
    pub last: Option<usize>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default)]
    pub wait_ms: u64,
}

/// What `logs` answers: the events read, and where to read on.
///
/// - `run`: drawn at random as the API started, for the next `logs` to give with `next`.
/// - `next`: the event to read from then.
/// - `end`: the next event's number.
/// - `missed`: how many events of any level it skipped between where it read and `next`. They were
///   dropped for newer ones, or too long to keep, as a line over 1 MiB is.
/// - `events`: in order, each the JSON log's line as written, without its line break.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEvents {
    pub run: u64,
    pub next: u64,
    pub end: u64,
    pub missed: u64,
    pub events: Vec<Box<RawValue>>,
}

/// The most bytes a [`Note`]'s code may have.
pub const MOST_NOTE_CODE: usize = 64;

/// The most bytes a [`Note`]'s message may have, and its fields as JSON.
///
/// It's enough for a build's errors as rustc renders them, in a log line the game keeps. Such a
/// line may have 1 MiB.
pub const MOST_NOTE: usize = 64 << 10;

/// What `note` takes: an event's code, level, message and fields.
///
/// - The code is a stable code, as the API's errors have, such as `gg.patch_failed`.
/// - The message says what happened, naming what it's about.
/// - The fields, if any, are a JSON object. The game logs them as one field, `fields`, with their
///   JSON as a string.
///
/// The game logs the event with the `hello`'s client name as `client`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub code: String,
    pub level: NoteLevel,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Map<String, Value>>,
}

/// A note's level: `"info"` or `"warn"`.
///
/// It's never an error, because a headless run's status counts the run's own errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteLevel {
    Info,
    Warn,
}

/// What `debug` takes, each part optional, done in this order.
///
/// - `breakpoints`: the breakpoints to set in a script, in place of its own.
/// - `action`.
/// - `wait_ms`: how long to wait for a script to stop if none has, in milliseconds, 0 by default
///   and at most 10,000.
///
/// `{}` answers the debugger as it is.
///
/// A stop no `debug` asks about for 2 minutes goes on, with every breakpoint cleared, because its
/// client may have ended. The game warns `script.unattended`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Debug {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoints: Option<Breakpoints>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<DebugAction>,
    #[serde(default)]
    pub wait_ms: u64,
}

/// A script's breakpoints: its path from the project's root, as [`Debugging::scripts`] names it,
/// and their lines, from 1.
///
/// No lines clears them. A script no layer has loaded keeps them until one does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Breakpoints {
    pub script: String,
    pub lines: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugAction {
    /// Stops at the next line a script runs, breaking into a running one, such as an endless loop.
    /// Does nothing while one has stopped.
    Pause,
    /// From a stop, goes on to the next.
    Continue,
    /// From a stop, stops at the next line that runs, in a function it calls too.
    StepInto,
    /// From a stop, stops at the stopped function's next line, past its calls except for a
    /// breakpoint in one. Once the function returns, it stops at its caller's next line.
    StepOver,
    /// From a stop, stops at the caller's next line once the stopped function returns.
    StepOut,
}

/// What `debug` answers: where a script has stopped, and the debugger's state.
///
/// - `stopped`: where a script has stopped, while one has.
/// - `asked`: the pause or step under way, which a stop to come answers.
/// - `stops`: the run's stops so far, which number them.
/// - `breakpoints`: in order of script path, then line asked.
/// - `scripts`: those the layers have loaded, by path from the project's root, in order.
///
/// A step out of a call into a script, from a tick or a chunk loading, or a step over its last
/// line, stops at the next line a script runs, such as the next entity's tick. A call steps only
/// if it started while the debugger was armed, by a breakpoint placed or a pause or step asked. So
/// a step from where a pause broke into another call stops at the next line a script runs after
/// it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Debugging {
    pub stopped: Option<Stop>,
    pub asked: Option<DebugAction>,
    pub stops: u64,
    pub breakpoints: Vec<Breakpoint>,
    pub scripts: Vec<String>,
}

/// A breakpoint: its script, the line asked, and the line Luau placed it at.
///
/// Luau places it at the next line with code, from the line asked. `placed` is `None` while its
/// script hasn't loaded, or has no code there or after. A breakpoint is placed once its script's
/// chunk has run, so none stops the chunk as it loads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Breakpoint {
    pub script: String,
    pub line: u32,
    pub placed: Option<u32>,
}

/// Where a script has stopped: the stop's number, from 1; why; and the stack.
///
/// The stack lists the stopped function first, then its caller, and so on to the call into the
/// script.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub number: u64,
    pub why: StopReason,
    pub frames: Vec<StackFrame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StopReason {
    Breakpoint,
    Step,
    Pause,
}

/// A function on a stopped script's stack: its name, its script's path, its line, and its locals
/// and upvalues there.
///
/// The name is `(chunk)` for a chunk's top level, and `(anonymous)` for a function without one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StackFrame {
    pub function: String,
    pub script: String,
    pub line: u32,
    pub locals: Vec<Variable>,
    pub upvalues: Vec<Variable>,
}

/// A local or an upvalue, its value as JSON.
///
/// - `nil`: `null`.
/// - A number or a string: as its kind is, the string cut to [`MOST_SHOWN`] bytes.
/// - A vector: `[x, y, z, w]`.
/// - An entity: its ID, or `null` for `gg.entity` and one not alive.
/// - Anything else: its kind in parentheses, such as `(table)`, `(function)`, or `(handle)` for a
///   field's handle.
///
/// A float that isn't finite is `inf`, `-inf` or `NaN`, as a value's is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    pub value: Value,
}

/// The most bytes of a string a [`Variable`] shows.
pub const MOST_SHOWN: usize = 1 << 10;

/// A connection to a running game's API, for tools: a request at a time, each waiting for its
/// answer.
pub struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    /// The next request's ID.
    next: u64,
    welcome: Welcome,
    /// Set once an answer was late or the connection broke. A line may be cut short after that, so
    /// every call fails then.
    broken: bool,
}

impl Client {
    /// Connects to the game `session` names and says hello as client `name`, the author of its
    /// edits, waiting at most `timeout` to connect and for each answer.
    ///
    /// Hello is a mutual challenge ([Hello](crate#hello)). No request goes to the game until it
    /// proves it holds the session's token.
    ///
    /// Fails with:
    ///
    /// - `api.connect` if nothing listens there, as once the game has ended, or if the OS gives no
    ///   random numbers;
    /// - `api.unproven` if what listens doesn't prove it holds the session's token, as when the
    ///   game ended and another process took its port;
    /// - `api.old_engine` if the game's engine predates the challenge;
    /// - and the codes [`call`](Self::call) fails with.
    pub fn connect(session: &Session, name: &str, timeout: Duration) -> Result<Self, Failure> {
        Self::connect_granted(session, name, None, timeout)
    }

    /// Like [`connect`](Self::connect), kept to the capabilities `grant` names ([`Hello::grant`]),
    /// or every one for `None`.
    ///
    /// Fails as `connect` does, and with `grant.unknown` for an unknown capability.
    pub fn connect_granted(
        session: &Session,
        name: &str,
        grant: Option<Vec<String>>,
        timeout: Duration,
    ) -> Result<Self, Failure> {
        let ours = nonce().map_err(|error| {
            Failure::new(
                codes::API_CONNECT,
                format!("can't draw hello's nonce: {error}"),
            )
        })?;
        let mut client = Self::open(session, timeout)?;
        let hello = Hello {
            nonce: ours.clone(),
            client: Some(name.to_owned()),
            grant,
        };
        // A game that predates the challenge refuses any `hello` without a token this way. Sending
        // the token instead would hand it to whatever listens.
        let challenge: Challenge = match client.call_as("hello", hello) {
            Err(refused) if refused.code == codes::API_UNAUTHORIZED.as_str() => {
                let message = format!(
                    "{} (process {}) refused hello's challenge, so its engine is older than this \
                     tool's; rebuild the game against this engine ({})",
                    session.app, session.pid, refused.message
                );
                return Err(Failure::new(codes::API_OLD_ENGINE, message));
            }
            challenge => challenge?,
        };
        let token = &session.token;
        let theirs = &challenge.nonce;
        if !(is_nonce(theirs) && proves(token, Side::Game, &ours, theirs, &challenge.proof)) {
            let message = format!(
                "what listens at {} doesn't prove it holds {} (process {})'s token, so it was sent \
                 nothing more; the session file may be stale, its game ended and its port taken by \
                 another process",
                session.address, session.app, session.pid
            );
            return Err(Failure::new(codes::API_UNPROVEN, message));
        }
        let proof = proof(token, Side::Client, &ours, theirs);
        let welcome: Welcome = client.call_as("prove", Prove { proof })?;
        client.welcome = Welcome {
            protocol: welcome.protocol.or(session.protocol),
            ..welcome
        };
        Ok(client)
    }

    /// Connects to the game `session` names, before hello.
    fn open(session: &Session, timeout: Duration) -> Result<Self, Failure> {
        let stream = TcpStream::connect_timeout(&session.address, timeout).map_err(|error| {
            let message = format!(
                "can't connect to {} (process {}) at {}: {error}; it has ended, unless it's still \
                 starting",
                session.app, session.pid, session.address
            );
            Failure::new(codes::API_CONNECT, message)
        })?;
        let io = |error: io::Error| Failure::new(codes::API_CONNECT, error.to_string());
        stream.set_nodelay(true).map_err(io)?;
        stream.set_read_timeout(Some(timeout)).map_err(io)?;
        let writer = stream.try_clone().map_err(io)?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            next: 0,
            welcome: Welcome {
                app: session.app.clone(),
                pid: session.pid,
                engine: session.engine.clone(),
                log: session.log.clone(),
                keys: false,
                protocol: session.protocol,
            },
            broken: false,
        })
    }

    /// What the game said as the connection opened.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Waits at most `timeout` for each answer from then on; `None` waits as long as the game
    /// takes.
    pub fn set_timeout(&mut self, timeout: Option<Duration>) -> Result<(), Failure> {
        let stream = self.reader.get_ref();
        stream
            .set_read_timeout(timeout)
            .map_err(|error| Failure::new(codes::API_CONNECT, error.to_string()))
    }

    /// Sends request `method` with `params`, `null` for a method that takes nothing, and returns
    /// its result's JSON as the game wrote it.
    ///
    /// Fails with:
    ///
    /// - the game's error. An `api.unknown_method` or `api.bad_params` from a game whose
    ///   [`PROTOCOL`] isn't this client's names both revisions, which may explain it
    ///   ([Wire](crate#wire));
    /// - `api.timeout` if its answer is late;
    /// - `api.closed` if the connection closes first, as when the game ends;
    /// - `api.protocol` for an answer that isn't one.
    ///
    /// After `api.timeout` or `api.closed`, every call fails with `api.closed`. An unanswered or
    /// late request the game took may still apply. Either error's message says so for a method that
    /// [`changes`] the game.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Box<RawValue>, Failure> {
        self.send(method, params, None, false)
    }

    /// Like [`call`](Self::call), with the request given `key` ([`Request::key`]).
    ///
    /// Sending it again with the same key, as after `api.timeout`, gets its answer rather than
    /// doing it again.
    ///
    /// Fails as `call` does.
    pub fn call_keyed(
        &mut self,
        method: &str,
        params: Value,
        key: Option<&str>,
    ) -> Result<Box<RawValue>, Failure> {
        self.send(method, params, key, false)
    }

    /// Sends request `method` again with `params` and `key`, as [`call_keyed`](Self::call_keyed)
    /// sent it.
    ///
    /// It gets the answer the game kept for it, and nothing is done again.
    ///
    /// Fails as `call` does, and with `api.forgotten` if the game no longer keeps the key.
    pub fn call_again(
        &mut self,
        method: &str,
        params: Value,
        key: &str,
    ) -> Result<Box<RawValue>, Failure> {
        self.send(method, params, Some(key), true)
    }

    fn send(
        &mut self,
        method: &str,
        params: Value,
        key: Option<&str>,
        again: bool,
    ) -> Result<Box<RawValue>, Failure> {
        let closed = || Failure::new(codes::API_CLOSED, "the connection to the game closed");
        if self.broken {
            return Err(closed());
        }
        let id = self.next;
        self.next += 1;
        let request = Request {
            id,
            method: method.to_owned(),
            params,
            key: key.map(str::to_owned),
            again,
        };
        let mut line = serde_json::to_string(&request).expect("a request always serializes");
        line.push('\n');
        if self.writer.write_all(line.as_bytes()).is_err() {
            self.broken = true;
            return Err(closed());
        }
        let line = match read_line(&mut self.reader) {
            Ok(Some(line)) => line,
            Ok(None) => {
                self.broken = true;
                let message = format!(
                    "the connection to the game closed before it answered `{method}`{}",
                    unanswered(method)
                );
                return Err(Failure::new(codes::API_CLOSED, message));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                self.broken = true;
                let message = format!(
                    "the game didn't answer `{method}` in time; it may be hung or busy{}",
                    unanswered(method)
                );
                return Err(Failure::new(codes::API_TIMEOUT, message));
            }
            Err(error) => {
                self.broken = true;
                let message = format!(
                    "the connection to the game broke before it answered `{method}`: {error}{}",
                    unanswered(method)
                );
                return Err(Failure::new(codes::API_CLOSED, message));
            }
        };
        let protocol = |what: String| Failure::new(codes::API_PROTOCOL, what);
        let answer: Answer = serde_json::from_str(&line)
            .map_err(|error| protocol(format!("an answer that isn't one: {error}: {line}")))?;
        if answer.id != id {
            let message = format!("the answer to request {}, where {id}'s came", answer.id);
            return Err(protocol(message));
        }
        match (answer.result, answer.error) {
            (_, Some(mut failure)) => {
                let unknown = [codes::API_UNKNOWN_METHOD, codes::API_BAD_PARAMS]
                    .iter()
                    .any(|&code| code == *failure.code);
                if unknown && let Some(revisions) = revisions(self.welcome.protocol) {
                    failure.message += &revisions;
                }
                Err(failure)
            }
            (Some(result), None) => Ok(result),
            (None, None) => Err(protocol(format!("an answer without a result: {line}"))),
        }
    }

    /// Like [`call`](Self::call), with `params` as JSON and the result read as a `T`.
    ///
    /// Fails as `call` does, and with `api.protocol` for a result that isn't a `T`.
    pub fn call_as<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: impl Serialize,
    ) -> Result<T, Failure> {
        let params = serde_json::to_value(params).expect("parameters always serialize");
        let result = self.call(method, params)?;
        serde_json::from_str(result.get()).map_err(|error| {
            let message = format!("`{method}` answered what isn't its result: {error}");
            Failure::new(codes::API_PROTOCOL, message)
        })
    }
}

/// Runs `body` with `call` on one world.
///
/// It calls `status` first, then `pause` if the game plays, neither paused nor stopped. Then it
/// runs `body`, and calls `resume` if and only if it paused the game.
///
/// Fails as `body` does, in preference to a failed `resume`.
pub fn while_paused<T>(
    mut call: impl FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    body: impl FnOnce(
        &mut dyn FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    ) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let status: Status = serde_json::from_str(call("status", Value::Null)?.get())
        .map_err(|error| Failure::new(codes::API_PROTOCOL, format!("`status` answered {error}")))?;
    let plays = !status.paused && !status.stopped;
    if plays {
        call("pause", Value::Null)?;
    }
    let done = body(&mut call);
    let resumed = if plays {
        call("resume", Value::Null).map(drop)
    } else {
        Ok(())
    };
    // A failed body is the failure to report, over a failed resume.
    let done = done?;
    resumed?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use serde_json::json;

    use super::*;

    #[test]
    fn a_session_file_is_named_as_its_apps_log_is() {
        assert_eq!(Session::file_name("Sandbox", 42), "sandbox-42.json");
        assert_eq!(Session::file_name("My Game 2", 7), "my-game-2-7.json");
    }

    #[test]
    fn sessions_list_their_files_but_those_that_arent_ones() {
        let dir = std::env::temp_dir().join(format!("gg-api-sessions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let session = |pid| Session {
            app: "Sandbox".to_owned(),
            pid,
            address: "127.0.0.1:4000".parse().unwrap(),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0x7ff6_1234_5678,
            player: None,
            project: Some(PathBuf::from("games/shards/project.ron")),
            protocol: Some(PROTOCOL),
            hot: false,
            cold: None,
        };
        for pid in [2, 1] {
            let text = serde_json::to_string(&session(pid)).unwrap();
            fs::write(dir.join(Session::file_name("Sandbox", pid)), text).unwrap();
        }
        // Being written, beside its own; and something else.
        let whole = serde_json::to_string(&session(3)).unwrap();
        fs::write(dir.join("sandbox-3.json.tmp"), whole).unwrap();
        fs::write(dir.join("sandbox-4.json"), "{\"app\":").unwrap();
        // Of an engine older than projects and the protocol's revisions.
        let mut older = serde_json::to_value(session(5)).unwrap();
        older.as_object_mut().unwrap().remove("project");
        older.as_object_mut().unwrap().remove("protocol");
        fs::write(dir.join("sandbox-5.json"), older.to_string()).unwrap();
        let listed = Session::list(&dir);
        let pids: Vec<_> = listed.iter().map(|(_, session)| session.pid).collect();
        assert_eq!(pids, [1, 2, 5]);
        assert_eq!(listed[0].1, session(1));
        assert_eq!((&listed[2].1.project, listed[2].1.protocol), (&None, None));
        assert!(Session::list(&dir.join("none")).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Operations are one-key objects, with defaults left out. A reparent names its parent, `null`
    /// for a root.
    #[test]
    fn operations_read_as_their_docs_say() {
        let read = |json: &str| serde_json::from_str::<Operation>(json);
        let set = read(r#"{"set": {"id": "a", "component": "Spin", "value": 2}}"#).unwrap();
        let expected = Operation::Set {
            id: "a".to_owned(),
            component: "Spin".to_owned(),
            path: String::new(),
            value: serde_json::json!(2),
        };
        assert_eq!(set, expected);
        let root = read(r#"{"reparent": {"id": "a", "parent": null}}"#).unwrap();
        let expected = Operation::Reparent {
            id: "a".to_owned(),
            parent: None,
            in_place: false,
        };
        assert_eq!(root, expected);
        let json = r#"{"reparent": {"id": "a", "parent": "b", "in_place": true}}"#;
        let expected = Operation::Reparent {
            id: "a".to_owned(),
            parent: Some("b".to_owned()),
            in_place: true,
        };
        assert_eq!(read(json).unwrap(), expected);
        let kept = serde_json::to_value(&expected).unwrap();
        assert_eq!(kept["reparent"]["in_place"], true);
        let moved = serde_json::to_value(Operation::Reparent {
            id: "a".to_owned(),
            parent: Some("b".to_owned()),
            in_place: false,
        });
        assert_eq!(moved.unwrap()["reparent"].get("in_place"), None, "left out");
        let revert = read(r#"{"revert": {"id": "a", "component": "Sprite"}}"#).unwrap();
        let expected = Operation::Revert {
            id: "a".to_owned(),
            component: "Sprite".to_owned(),
            path: String::new(),
        };
        assert_eq!(revert, expected);
        let unlink = read(r#"{"unlink": {"id": "a"}}"#).unwrap();
        assert_eq!(unlink, Operation::Unlink { id: "a".to_owned() });
        for refused in [
            r#"{"reparent": {"id": "a"}}"#,
            r#"{"set": {"id": "a", "component": "Spin", "value": 2, "extra": 1}}"#,
            r#"{"delete": {"id": "a"}, "remove": {"id": "a", "component": "Spin"}}"#,
        ] {
            assert!(read(refused).is_err(), "{refused}");
        }
    }

    /// A `null` default is a default, unlike none. Bounds keep integers apart from floats, a
    /// `u64`'s widest too.
    #[test]
    fn types_read_as_their_docs_say() {
        let json = r#"{"name": "Spin", "shape": {"struct": {"tuple": false, "fields": [
            {"name": "speed", "type": "f32", "min": {"float": -0.5}, "show": "degrees"},
            {"name": "count", "type": {"int": {"bits": 64, "signed": false}},
             "max": {"int": 18446744073709551615}},
            {"name": "target", "type": {"option": "entity"}, "default": null},
            {"name": "grid", "type": {"array": [{"named": "Cell"}, 4]}}]}}}"#;
        let info: TypeInfo = serde_json::from_str(json).unwrap();
        let Shape::Struct { fields, tuple } = &info.shape else {
            panic!("a struct: {info:?}");
        };
        assert!(!tuple);
        assert_eq!(fields[0].min, Some(Bound::Float(-0.5)));
        assert_eq!(fields[0].show, Show::Degrees);
        assert_eq!(fields[0].default, None);
        assert_eq!(fields[1].max, Some(Bound::Int(u64::MAX.into())));
        assert_eq!(fields[2].ty, Type::Option(Box::new(Type::Entity)));
        assert_eq!(fields[2].default, Some(Value::Null));
        let cell = Box::new(Type::Named("Cell".to_owned()));
        assert_eq!(fields[3].ty, Type::Array(cell, 4));
        let back: TypeInfo = serde_json::from_str(&serde_json::to_string(&info).unwrap()).unwrap();
        assert_eq!(back, info);
    }

    /// `logs` takes only what its docs say, defaulting the rest. Its answer keeps each event as the
    /// log wrote it.
    #[test]
    fn logs_read_as_their_docs_say_and_answer_events_as_written() {
        let logs: Logs = serde_json::from_str(r#"{"from": 3, "run": 7}"#).unwrap();
        assert_eq!((logs.from, logs.run, logs.last), (Some(3), Some(7), None));
        assert_eq!((logs.level, logs.wait_ms), (None, 0));
        assert!(serde_json::from_str::<Logs>(r#"{"form": 3}"#).is_err());
        let event = r#"{"timestamp":"t","level":"WARN","code":"asset.missing","message":"m"}"#;
        let answer = format!(r#"{{"run":7,"next":4,"end":4,"missed":0,"events":[{event}]}}"#);
        let read: LogEvents = serde_json::from_str(&answer).unwrap();
        assert_eq!((read.run, read.next, read.end, read.missed), (7, 4, 4, 0));
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.events[0].get(), event);
    }

    /// A node leaves out what it doesn't have, and reads back whole either way.
    #[test]
    fn uis_round_trip_through_json() {
        let data = json!({
            "gold": 12, "over": false, "title": "SHOP", "tint": [1.0, 0.5, 0.25, 1.0],
            "slots": [{"key": 7, "icon": "ui/sword.png"}, {"key": "cape", "icon": ""}],
        });
        let plain = json!({
            "name": null, "kind": "column", "parent": null, "rect": [0.0, 0.0, 320.0, 200.0],
            "pixels": [0.0, 0.0, 640.0, 400.0], "visible": true,
        });
        let slot = json!({
            "name": "slot:7", "kind": "toggle", "parent": 0, "key": "7", "style": "hud.slot",
            "component": "Slot", "rect": [24.0, 24.0, 72.0, 72.0],
            "pixels": [48.0, 48.0, 144.0, 144.0], "visible": true, "text": "Sword",
            "value": {"on": true}, "focused": true, "states": ["focus", "on", "low"],
            "opacity": 0.5, "offset": [14.0, 0.0],
        });
        let listed = json!({"view": [2560, 1440], "uis": [{
            "name": "hud", "asset": "5f3c9a1e07b2d846", "path": "ui/hud.ui",
            "theme": "ui/night.theme", "drawn": true, "showing": true, "runs": 9, "input": true,
            "focus": "slot:7", "data": data, "nodes": [plain, slot],
        }]});
        let read: UiList = serde_json::from_value(listed.clone()).unwrap();
        let ui = &read.uis[0];
        assert_eq!((ui.theme.as_deref(), ui.runs), (Some("ui/night.theme"), 9));
        assert_eq!(ui.data["slots"][0]["key"], 7);
        let [plain, slot] = &ui.nodes[..] else {
            panic!("two nodes: {:?}", ui.nodes);
        };
        assert_eq!((plain.opacity, plain.states.len()), (1.0, 0));
        assert_eq!(
            (&plain.key, &plain.style, &plain.component),
            (&None, &None, &None)
        );
        assert_eq!((slot.kind, slot.opacity), (UiKind::Toggle, 0.5));
        assert_eq!(slot.states, ["focus", "on", "low"]);
        assert_eq!(serde_json::to_value(&read).unwrap(), listed);
        // The old format's kinds are gone.
        for gone in ["panel", "list"] {
            assert!(
                serde_json::from_value::<UiKind>(json!(gone)).is_err(),
                "{gone}"
            );
        }
    }

    #[test]
    fn what_a_press_gave_round_trips_through_json() {
        let answered = json!({
            "ui": "settings", "node": "row:quality", "at": [960.0, 540.0], "ticks": 7, "events": [
                {"ui": "settings", "kind": "focused", "node": "row:quality"},
                {"ui": "settings", "kind": "stepped", "node": "row:quality", "by": 1},
                {"ui": "settings", "kind": "changed", "node": "sound", "value": {"on": true}},
                {"ui": "settings", "kind": "next", "by": -1},
                {"ui": "settings", "kind": "alt"},
                {"ui": "settings", "kind": "back"},
            ],
        });
        let read: Pressed = serde_json::from_value(answered.clone()).unwrap();
        let [_, stepped, changed, ..] = &read.events[..] else {
            panic!("six events: {:?}", read.events);
        };
        assert_eq!((stepped.kind, stepped.by), (UiEventKind::Stepped, Some(1)));
        assert_eq!(changed.value, Some(UiValue::On(true)));
        assert_eq!(serde_json::to_value(&read).unwrap(), answered);
    }

    #[test]
    fn input_events_read_as_their_docs_say() {
        let json = r#"{"events": [{"key": {"key": "KeyW", "pressed": true}}, "cursor_left",
            {"button": {"button": {"other": 9}, "pressed": false}}, {"scroll": {"lines": [0, 1]}},
            {"cursor": [1.5, 2]}, {"text": "a"}, {"focused": false}, {"motion": [3, -4.5]},
            {"wait": 12}, {"aim": "Enemy 1"}, {"aim": [1, 2.5, -3]},
            {"pad_button": {"button": "dpad_up", "pressed": true}},
            {"pad_stick": {"pad": 1, "stick": "right", "value": [0.5, -1]}},
            {"pad_trigger": {"trigger": "left", "value": 0.25}},
            {"action": {"name": "Jump"}}, {"action": {"name": "Run", "value": -1}},
            {"action": {"name": "Move", "value": [0.5, 1]}}]}"#;
        let input: Input = serde_json::from_str(json).unwrap();
        let expected = [
            InputEvent::Key {
                key: "KeyW".to_owned(),
                pressed: true,
                repeat: false,
            },
            InputEvent::CursorLeft,
            InputEvent::Button {
                button: Button::Other(9),
                pressed: false,
            },
            InputEvent::Scroll(Scroll::Lines([0.0, 1.0])),
            InputEvent::Cursor([1.5, 2.0]),
            InputEvent::Text("a".to_owned()),
            InputEvent::Focused(false),
            InputEvent::Motion([3.0, -4.5]),
            InputEvent::Wait(12),
            InputEvent::Aim(Aimed::Entity("Enemy 1".to_owned())),
            InputEvent::Aim(Aimed::Point([1.0, 2.5, -3.0])),
            InputEvent::PadButton {
                pad: 0,
                button: PadButton::DPadUp,
                pressed: true,
            },
            InputEvent::PadStick {
                pad: 1,
                stick: Stick::Right,
                value: [0.5, -1.0],
            },
            InputEvent::PadTrigger {
                pad: 0,
                trigger: Trigger::Left,
                value: 0.25,
            },
            InputEvent::Action {
                name: "Jump".to_owned(),
                value: None,
            },
            InputEvent::Action {
                name: "Run".to_owned(),
                value: Some(ActionValue::Axis(-1.0)),
            },
            InputEvent::Action {
                name: "Move".to_owned(),
                value: Some(ActionValue::Axis2([0.5, 1.0])),
            },
        ];
        assert_eq!(input.events, expected);
        for refused in [
            r#"{"events": [{"key": {"key": "KeyW", "pressed": true, "held": true}}]}"#,
            r#"{"events": [{"wait": -1}]}"#,
            r#"{"events": [{"aim": 3}]}"#,
            r#"{"events": [{"aim": [1, 2]}]}"#,
            r#"{"events": [{"pad_button": {"button": "d_pad_up", "pressed": true}}]}"#,
            r#"{"events": [{"action": {"name": "Run", "value": [1, 0, 0]}}]}"#,
            r#"{"events": [{"action": {"name": "Run", "held": true}}]}"#,
        ] {
            assert!(serde_json::from_str::<Input>(refused).is_err(), "{refused}");
        }
        // A value of another shape says what a value is, not serde's variants.
        let fast = r#"{"events": [{"action": {"name": "Run", "value": "fast"}}]}"#;
        let error = serde_json::from_str::<Input>(fast).unwrap_err().to_string();
        assert!(
            error.starts_with("an action's `value`: a number"),
            "{error}"
        );
    }

    /// A binding's sources are written as `input` names them.
    #[test]
    fn sources_are_written_as_input_names_them() {
        let sources = [
            Source::Key("Space".to_owned()),
            Source::Button(Button::Left),
            Source::PadButton(PadButton::South),
            Source::PadStick(Stick::Left, Direction::Up),
            Source::PadTrigger(Trigger::Right),
            Source::Unbound,
        ];
        let written = serde_json::to_string(&sources).unwrap();
        let expected = r#"[{"key":"Space"},{"button":"left"},{"pad_button":"south"},{"pad_stick":["left","up"]},{"pad_trigger":"right"},"unbound"]"#;
        assert_eq!(written, expected);
    }

    /// A control is written as `input` names what it reads, and a list without controls or an
    /// action's `does` still reads.
    #[test]
    fn controls_read_as_input_names_them() {
        let reads = [
            Reads::Source(Source::Button(Button::Left)),
            Reads::Pointer(Pointer::Motion),
            Reads::Pointer(Pointer::Scroll),
            Reads::Pointer(Pointer::Cursor),
        ];
        let written = serde_json::to_string(&reads).unwrap();
        let expected = r#"[{"button":"left"},"motion","scroll","cursor"]"#;
        assert_eq!(written, expected);
        assert_eq!(serde_json::from_str::<Vec<Reads>>(&written).unwrap(), reads);
        let error = serde_json::from_str::<Reads>(r#""wheel""#).unwrap_err();
        assert!(error.to_string().starts_with("a source, as"), "{error}");
        let old = r#"{"actions": [{"name": "Jump", "layer": "Game", "kind": "button",
            "bindings": [[{"key": "Space"}]]}]}"#;
        let list: ActionList = serde_json::from_str(old).unwrap();
        assert_eq!(
            (list.actions[0].does.as_ref(), list.controls.len()),
            (None, 0)
        );
    }

    /// A part left out is kept, `null` gives it back to the game, and a value sets it. A projection
    /// is written like reflection writes a camera's.
    #[test]
    fn viewport_settings_read_as_their_docs_say() {
        let json = r#"{"viewpoint": {"position": [1000000.3, 1, 2.5], "rotation": [0, 0, 0, 1],
            "projection": {"Perspective": {"fov": 1.0, "near": 0.01}}}, "outline": null,
            "grid": "xz"}"#;
        let settings: ViewportSettings = serde_json::from_str(json).unwrap();
        let viewpoint = Viewpoint {
            position: [1_000_000.3, 1.0, 2.5],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.01,
            },
        };
        let expected = ViewportSettings {
            viewpoint: Some(Some(viewpoint)),
            outline: Some(None),
            grid: Some(Some(Plane::Xz)),
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
        };
        assert_eq!(settings, expected);
        let written = serde_json::to_value(&settings).unwrap();
        assert_eq!(written.get("outline"), Some(&Value::Null), "given back");
        assert_eq!(written.get("colliders"), None, "kept");
        let capped: ViewportSettings = serde_json::from_str(r#"{"max_fps": 30}"#).unwrap();
        assert_eq!(capped.max_fps, Some(NonZeroU32::new(30)));
        let uncapped: ViewportSettings = serde_json::from_str(r#"{"max_fps": null}"#).unwrap();
        assert_eq!(uncapped.max_fps, Some(None), "given back");
        let scaled: ViewportSettings = serde_json::from_str(r#"{"render_scale": 0.5}"#).unwrap();
        assert_eq!(scaled.render_scale, Some(Some(0.5)));
        let own: ViewportSettings = serde_json::from_str(r#"{"render_scale": null}"#).unwrap();
        assert_eq!(own.render_scale, Some(None), "given back");
        let text = serde_json::to_string(&own).unwrap();
        assert_eq!(text, r#"{"render_scale":null}"#);
        let text = serde_json::to_string(&scaled).unwrap();
        assert_eq!(text, r#"{"render_scale":0.5}"#);
        assert_eq!(
            serde_json::from_value::<ViewportSettings>(written).unwrap(),
            settings
        );
        assert_eq!(
            serde_json::from_str::<ViewportSettings>("{}").unwrap(),
            ViewportSettings::default()
        );
        let orthographic = Projection::Orthographic {
            height: 2.0,
            near: -1.0,
            far: 1.0,
        };
        assert_eq!(
            serde_json::to_string(&orthographic).unwrap(),
            r#"{"Orthographic":{"height":2.0,"near":-1.0,"far":1.0}}"#
        );
        let set = r#"{"outline": {"ids": ["2b7e151628aed2a6", "0123456789abcdef"],
            "color": [1, 0.5, 0, 1], "width": 2}, "colliders": false}"#;
        let settings: ViewportSettings = serde_json::from_str(set).unwrap();
        let outline = Outline {
            ids: vec!["2b7e151628aed2a6".to_owned(), "0123456789abcdef".to_owned()],
            color: [1.0, 0.5, 0.0, 1.0],
            width: 2.0,
        };
        assert_eq!(settings.outline, Some(Some(outline.clone())));
        let written = serde_json::to_value(&outline).unwrap();
        assert_eq!(
            written["ids"],
            serde_json::json!(["2b7e151628aed2a6", "0123456789abcdef"])
        );
        let empty = r#"{"outline": {"ids": [], "color": [1, 0, 0, 1], "width": 1}}"#;
        let none: ViewportSettings = serde_json::from_str(empty).unwrap();
        assert_eq!(none.outline.unwrap().unwrap().ids, Vec::<String>::new());
        assert_eq!(settings.colliders, Some(Some(false)));
        // A view mode: a part of shading by its name, or an image by its own.
        let modes = [
            (r#""base_color""#, ViewMode::BaseColor),
            (r#""vertex_normal""#, ViewMode::VertexNormal),
            (r#""direct_light""#, ViewMode::DirectLight),
            (r#""specular_color""#, ViewMode::SpecularColor),
            (r#""diffuse_light""#, ViewMode::DiffuseLight),
            (r#""specular_light""#, ViewMode::SpecularLight),
            (r#""traced_reflection""#, ViewMode::TracedReflection),
            (r#""reflection_rays""#, ViewMode::ReflectionRays),
            (r#""path_traced""#, ViewMode::PathTraced),
            (
                r#"{"image": "view depth"}"#,
                ViewMode::Image("view depth".to_owned()),
            ),
        ];
        for (json, mode) in modes {
            let settings: ViewportSettings =
                serde_json::from_str(&format!(r#"{{"view_mode": {json}}}"#)).unwrap();
            assert_eq!(settings.view_mode, Some(Some(mode.clone())), "{json}");
            let written = serde_json::to_value(&mode).unwrap();
            assert_eq!(written, serde_json::from_str::<Value>(json).unwrap());
        }
        let settings: ViewportSettings = serde_json::from_str(r#"{"view_mode": null}"#).unwrap();
        assert_eq!(settings.view_mode, Some(None), "given back");
        // The passes left out, by their names, written as they're read.
        let settings: ViewportSettings =
            serde_json::from_str(r#"{"skip": ["reflections", "depth_of_field"]}"#)
                .expect("passes by their names");
        let skip = vec![Pass::Reflections, Pass::DepthOfField];
        assert_eq!(settings.skip, Some(Some(skip)));
        let written = serde_json::to_value(&settings).unwrap();
        let names = serde_json::json!({"skip": ["reflections", "depth_of_field"]});
        assert_eq!(written, names);
        let settings: ViewportSettings = serde_json::from_str(r#"{"skip": null}"#).unwrap();
        assert_eq!(settings.skip, Some(None), "given back");
        let names = Pass::ALL.map(|pass| serde_json::to_value(pass).unwrap());
        let expected = [
            "ambient_occlusion",
            "reflections",
            "shadows",
            "fog",
            "bloom",
            "depth_of_field",
            "motion_blur",
            "antialiasing",
            "color_grading",
            "lens",
            "auto_exposure",
        ];
        assert_eq!(names, expected.map(|name| serde_json::json!(name)));
        for refused in [
            r#"{"skip": ["Reflections"]}"#,
            r#"{"skip": ["tonemapper"]}"#,
            r#"{"skip": "fog"}"#,
            r#"{"view_mode": "BaseColor"}"#,
            r#"{"view_mode": "albedo"}"#,
            r#"{"view_mode": {"image": "view depth", "level": 0}}"#,
            r#"{"grid": "XZ"}"#,
            r#"{"max_fps": 0}"#,
            r#"{"max_fps": -1}"#,
            r#"{"max_fps": 2.5}"#,
            r#"{"render_scale": "half"}"#,
            r#"{"colliders": true, "camera": null}"#,
            r#"{"outline": {"ids": ["2b7e151628aed2a6"], "color": [1, 0, 0, 1]}}"#,
            r#"{"outline": {"id": "2b7e151628aed2a6", "color": [1, 0, 0, 1], "width": 2}}"#,
            r#"{"viewpoint": {"position": [0, 0, 0], "rotation": [0, 0, 0, 1],
                "projection": {"perspective": {"fov": 1.0, "near": 0.01}}}}"#,
            r#"{"viewpoint": {"position": [0, 0, 0], "rotation": [0, 0, 0, 1],
                "projection": {"Perspective": {"fov": 1.0, "near": 0.01, "far": 9}}}}"#,
        ] {
            assert!(
                serde_json::from_str::<ViewportSettings>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn images_read_and_write_by_their_names() {
        let json = serde_json::json!({"images": [
            {"name": "view depth", "kind": "depth", "size": [64, 32]},
            {"name": "bloom 1", "kind": "hdr", "size": [32, 16]},
        ]});
        let listed: ImageList = serde_json::from_value(json.clone()).expect("a list");
        let bloom = FrameImage {
            name: "bloom 1".to_owned(),
            kind: ImageKind::Hdr,
            size: [32, 16],
        };
        assert_eq!(listed.images[1], bloom);
        assert_eq!(listed.images[0].kind, ImageKind::Depth);
        assert_eq!(serde_json::to_value(&listed).expect("written"), json);
        let kinds = [
            ImageKind::Color,
            ImageKind::Hdr,
            ImageKind::Ids,
            ImageKind::Motion,
            ImageKind::Visibility,
            ImageKind::Depth,
            ImageKind::Scalar,
            ImageKind::Normals,
        ];
        let names = kinds.map(|kind| serde_json::to_value(kind).expect("a name"));
        let want = [
            "color",
            "hdr",
            "ids",
            "motion",
            "visibility",
            "depth",
            "scalar",
            "normals",
        ];
        assert_eq!(names, want.map(|name| serde_json::json!(name)));
    }

    /// Each part of the viewport is `null` where it's the game's own, beside who set the others.
    #[test]
    fn viewport_state_reads_as_its_docs_say() {
        let json = r#"{"viewpoint": null, "grid": "xy", "colliders": null,
            "outline": {"ids": ["2b7e151628aed2a6"], "color": [1, 0.5, 0, 1], "width": 2},
            "by": {"viewpoint": null, "outline": "editor", "grid": "gg", "colliders": null},
            "revision": 3, "run": 7, "seen": {"position": [0, 0, 5], "rotation": [0, 0, 0, 1],
            "projection": {"Orthographic": {"height": 2, "near": -1, "far": 1}}}}"#;
        let state: ViewportState = serde_json::from_str(json).unwrap();
        let seen = Viewpoint {
            position: [0.0, 0.0, 5.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection: Projection::Orthographic {
                height: 2.0,
                near: -1.0,
                far: 1.0,
            },
        };
        let expected = ViewportState {
            viewpoint: None,
            outline: Some(Outline {
                ids: vec!["2b7e151628aed2a6".to_owned()],
                color: [1.0, 0.5, 0.0, 1.0],
                width: 2.0,
            }),
            grid: Some(Plane::Xy),
            colliders: None,
            // An engine older than view modes, the passes it leaves out and the cap names
            // none of them.
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
            by: By {
                viewpoint: None,
                outline: Some("editor".to_owned()),
                grid: Some("gg".to_owned()),
                colliders: None,
                view_mode: None,
                skip: None,
                max_fps: None,
                render_scale: None,
            },
            revision: 3,
            run: 7,
            seen: Some(seen),
        };
        assert_eq!(state, expected);
        let moded = ViewportState {
            view_mode: Some(ViewMode::Roughness),
            skip: Some(vec![Pass::Shadows, Pass::AutoExposure]),
            max_fps: NonZeroU32::new(30),
            render_scale: Some(0.5),
            by: By {
                view_mode: Some("gg".to_owned()),
                skip: Some("agent".to_owned()),
                max_fps: Some("editor".to_owned()),
                render_scale: Some("editor".to_owned()),
                ..expected.by
            },
            ..expected
        };
        let back: ViewportState =
            serde_json::from_str(&serde_json::to_string(&moded).unwrap()).unwrap();
        assert_eq!(back, moded);
    }

    /// A sphere reads as `entity` writes `bounds`, and takes no other field.
    #[test]
    fn spheres_read_as_their_docs_say() {
        let sphere = r#"{"center": [1000000.3, 2.5, -3], "radius": 0.5}"#;
        let expected = Sphere {
            center: [1_000_000.3, 2.5, -3.0],
            radius: 0.5,
        };
        assert_eq!(serde_json::from_str::<Sphere>(sphere).unwrap(), expected);
        let written = serde_json::to_string(&expected).unwrap();
        assert_eq!(written, r#"{"center":[1000000.3,2.5,-3.0],"radius":0.5}"#);
        let extra = r#"{"center": [0, 0, 0], "radius": 1, "color": 0}"#;
        assert!(serde_json::from_str::<Sphere>(extra).is_err());
    }

    /// A pick names a pixel and answers an entity or none. A capture is of the view as shown unless
    /// it asks for the game's own.
    #[test]
    fn picks_and_captures_read_as_their_docs_say() {
        let pick: Pick = serde_json::from_str(r#"{"at": [3, 4.5]}"#).unwrap();
        assert_eq!(pick.at, [3.0, 4.5]);
        for refused in ["{}", r#"{"at": [3]}"#, r#"{"at": [3, 4], "frame": 1}"#] {
            assert!(serde_json::from_str::<Pick>(refused).is_err(), "{refused}");
        }
        // An older engine's, without a parent.
        let picked = r#"{"id": "2b7e151628aed2a6", "name": null}"#;
        let mut expected = Picked {
            id: Some("2b7e151628aed2a6".to_owned()),
            name: None,
            parent: None,
            parent_name: None,
        };
        assert_eq!(serde_json::from_str::<Picked>(picked).unwrap(), expected);
        let picked = r#"{"id": "2b7e151628aed2a6", "name": null, "parent": "00000000000000a0",
            "parent_name": "Unit 1"}"#;
        expected.parent = Some("00000000000000a0".to_owned());
        expected.parent_name = Some("Unit 1".to_owned());
        assert_eq!(serde_json::from_str::<Picked>(picked).unwrap(), expected);
        let capture: Capture = serde_json::from_str("{}").unwrap();
        assert_eq!(
            (capture.path, capture.own, capture.view_mode),
            (None, false, None)
        );
        let capture: Capture = serde_json::from_str(r#"{"own": true}"#).unwrap();
        assert!(capture.own);
        let capture: Capture = serde_json::from_str(r#"{"view_mode": "normal"}"#).unwrap();
        assert_eq!(capture.view_mode, Some(ViewMode::Normal));
        assert!(serde_json::from_str::<Capture>(r#"{"bare": true}"#).is_err());
        let capture: Capture = serde_json::from_str(r#"{"at": [3, 4.5]}"#).unwrap();
        assert_eq!((capture.at, capture.path), (Some([3.0, 4.5]), None));
        assert!(serde_json::from_str::<Capture>(r#"{"at": [3]}"#).is_err());
    }

    /// A capture's answer has a path unless it asked for only a pixel, and the pixel's bytes when
    /// asked. An older engine's answer has a path and no pixel.
    #[test]
    fn captured_reads_with_or_without_its_path_and_pixel() {
        let old = r#"{"path": "/c/a.png", "width": 4, "height": 2, "ticks": 7}"#;
        let captured: Captured = serde_json::from_str(old).unwrap();
        assert_eq!(captured.path, Some(PathBuf::from("/c/a.png")));
        assert_eq!(captured.pixel, None);
        let pixel =
            r#"{"path": null, "width": 4, "height": 2, "pixel": [1, 2, 3, 255], "ticks": 7}"#;
        let captured: Captured = serde_json::from_str(pixel).unwrap();
        assert_eq!(
            (captured.path, captured.pixel),
            (None, Some([1, 2, 3, 255]))
        );
        let bare = r#"{"width": 4, "height": 2, "ticks": 7}"#;
        assert_eq!(serde_json::from_str::<Captured>(bare).unwrap().path, None);
    }

    /// Frames need a directory and a count, and take viewpoints, a rect and a view mode. Each
    /// answered frame names its PNG and viewpoint.
    #[test]
    fn frames_read_as_their_docs_say() {
        let frames: Frames = serde_json::from_str(r#"{"dir": "/c/f", "count": 3}"#).unwrap();
        assert_eq!(
            (frames.viewpoints.len(), frames.rect, frames.view_mode),
            (0, None, None)
        );
        let given = r#"{"dir": "/c/f", "count": 2, "rect": [1, 2, 3, 4], "view_mode": "normal",
            "viewpoints": [{"position": [0, 1, 2], "rotation": [0, 0, 0, 1],
            "projection": {"Perspective": {"fov": 1.0, "near": 0.1}}}]}"#;
        let frames: Frames = serde_json::from_str(given).unwrap();
        assert_eq!(frames.viewpoints[0].position, [0.0, 1.0, 2.0]);
        assert_eq!(
            (frames.rect, frames.view_mode),
            (Some([1, 2, 3, 4]), Some(ViewMode::Normal))
        );
        for refused in [
            r#"{"count": 3}"#,
            r#"{"dir": "/c/f"}"#,
            r#"{"dir": "/c/f", "count": 3, "own": true}"#,
            r#"{"dir": "/c/f", "count": 3, "rect": [1, 2, 3]}"#,
        ] {
            assert!(
                serde_json::from_str::<Frames>(refused).is_err(),
                "{refused}"
            );
        }
        let framed = Framed {
            frames: vec![FrameShot {
                path: PathBuf::from("/c/f/frame-0001.png"),
                width: 4,
                height: 2,
                ticks: 7,
                streaming: false,
                viewpoint: frames.viewpoints[0],
            }],
        };
        let text = serde_json::to_string(&framed).unwrap();
        assert_eq!(serde_json::from_str::<Framed>(&text).unwrap(), framed);
    }

    /// A scene request names the action, with a path and `discard` when given. An older engine's
    /// status names no scene and has nothing unsaved.
    #[test]
    fn scenes_read_as_their_docs_say() {
        let scene: Scene = serde_json::from_str(r#"{"action": "new"}"#).unwrap();
        assert_eq!(
            (scene.action, scene.path, scene.discard),
            (SceneAction::New, None, false)
        );
        let open = r#"{"action": "open", "path": "scenes/arena.ron", "discard": true}"#;
        let scene: Scene = serde_json::from_str(open).unwrap();
        let path = Some(PathBuf::from("scenes/arena.ron"));
        assert_eq!(
            (scene.action, scene.path, scene.discard),
            (SceneAction::Open, path, true)
        );
        for refused in [
            "{}",
            r#"{"action": "close"}"#,
            r#"{"action": "save", "as": "a.ron"}"#,
        ] {
            assert!(serde_json::from_str::<Scene>(refused).is_err(), "{refused}");
        }
        let older = r#"{"ticks": 1, "paused": false, "frames": 2, "entities": 3, "view": null}"#;
        let status: Status = serde_json::from_str(older).unwrap();
        assert_eq!(
            (status.scene, status.unsaved, status.edited, status.cells),
            (None, false, false, None)
        );
        let streaming = r#"{"ticks": 1, "paused": false, "frames": 2, "entities": 3, "view": null,
            "cells": {"in": 4, "kept": 2}}"#;
        let status: Status = serde_json::from_str(streaming).unwrap();
        let cells = CellCounts {
            cells_in: 4,
            kept: 2,
        };
        assert_eq!(status.cells, Some(cells));
        let written = serde_json::to_value(cells).unwrap();
        assert_eq!(written, serde_json::json!({"in": 4, "kept": 2}));
    }

    /// A world's cells read as `cells` writes them: `in` for a cell in, and the viewport's
    /// viewpoint as a streaming source of no entity. No cells read as `null`.
    #[test]
    fn cell_lists_read_as_their_docs_say() {
        let json = r#"{"world": {"entity": "00000000000000a0", "folder": "scenes/cells",
            "size": 64, "sources": [{"entity": null, "position": [0, 10, 0], "radius": 512}],
            "cells": [{"cell": [3, 0, -2], "file": true, "made": false, "in": true, "coming": false,
            "refused": false, "kept": 0, "roots": 2, "unsaved": true}]}}"#;
        let list: CellList = serde_json::from_str(json).unwrap();
        let world = list.world.as_ref().unwrap();
        let cell = CellAt {
            cell: [3, 0, -2],
            file: true,
            made: false,
            is_in: true,
            coming: false,
            refused: false,
            kept: 0,
            roots: 2,
            unsaved: true,
        };
        assert_eq!(world.cells, [cell]);
        assert_eq!(
            (world.sources[0].entity.as_deref(), world.size),
            (None, 64.0)
        );
        let written = serde_json::to_value(&list).unwrap();
        assert_eq!(serde_json::from_value::<CellList>(written).unwrap(), list);
        let none: CellList = serde_json::from_str(r#"{"world": null}"#).unwrap();
        assert_eq!(none, CellList::default());
    }

    /// `assets` takes a kind or none and a page, defaulting each. Its answer gives kinds in
    /// lowercase, and a `problem` only where there is one.
    #[test]
    fn asset_lists_read_as_their_docs_say() {
        let read =
            |json: &str| serde_json::from_str::<Assets>(json).map(|a| (a.kind, a.skip, a.take));
        assert_eq!(read("{}").unwrap(), (None, 0, 100));
        let all = r#"{"kind": null, "skip": 0, "take": 100}"#;
        assert_eq!(read(all).unwrap(), (None, 0, 100), "as gg asks");
        let models = read(r#"{"kind": "model", "skip": 2}"#).unwrap();
        assert_eq!(models, (Some(asset::AssetKind::Model), 2, 100));
        for refused in [
            r#"{"kind": "sound"}"#,
            r#"{"kind": "Model"}"#,
            r#"{"with": "Sprite"}"#,
        ] {
            assert!(read(refused).is_err(), "{refused}");
        }
        let json = concat!(
            r#"{"total":2,"assets":[{"id":"5f3c9a1e07b2d846","path":"assets/sheet.png","#,
            r#""kind":"texture","loaded":true},{"id":null,"path":"assets/copy.png","#,
            r#""kind":"texture","loaded":false,"problem":{"code":"asset.duplicate_id","#,
            r#""message":"..."}}],"orphans":[{"path":"assets/gone.png.meta","kind":"texture","#,
            r#""id":"0a1b2c3d4e5f6071"}]}"#,
        );
        let expected = AssetList {
            total: 2,
            assets: vec![
                ListedAsset {
                    id: Some("5f3c9a1e07b2d846".to_owned()),
                    path: "assets/sheet.png".to_owned(),
                    kind: asset::AssetKind::Texture,
                    loaded: true,
                    problem: None,
                },
                ListedAsset {
                    id: None,
                    path: "assets/copy.png".to_owned(),
                    kind: asset::AssetKind::Texture,
                    loaded: false,
                    problem: Some(Failure::new("asset.duplicate_id", "...")),
                },
            ],
            orphans: vec![ListedOrphan {
                path: "assets/gone.png.meta".to_owned(),
                kind: asset::AssetKind::Texture,
                id: Some("0a1b2c3d4e5f6071".to_owned()),
            }],
        };
        assert_eq!(serde_json::from_str::<AssetList>(json).unwrap(), expected);
        assert_eq!(serde_json::to_string(&expected).unwrap(), json);
        let model = ListedAsset {
            kind: asset::AssetKind::Model,
            ..expected.assets[0].clone()
        };
        let written = serde_json::to_value(&model).unwrap();
        assert_eq!(written["kind"], "model");
        assert_eq!(written.get("problem"), None, "none to write");
    }

    /// A failure's `about` is in its JSON only when something is known, and reads back.
    #[test]
    fn a_failure_says_what_it_s_about_only_when_known() {
        let plain = Failure::new("ecs.no_component", "no `Spin`");
        let json = r#"{"code":"ecs.no_component","message":"no `Spin`"}"#;
        assert_eq!(serde_json::to_string(&plain).unwrap(), json);
        let empty = Failure {
            about: Some(Box::default()),
            ..plain.clone()
        };
        assert_eq!(serde_json::to_string(&empty).unwrap(), json);
        assert_eq!(plain.clone().with_about(About::default()), plain);
        let about = About::default()
            .entity(0x5f3a_9c0e_12b4_7d68)
            .component("Spin")
            .field("speed");
        let failure = plain.with_about(about);
        let line = answer_line(7, Err(&failure));
        let expected = r#"{"id":7,"error":{"code":"ecs.no_component","message":"no `Spin`","about":{"entity":"5f3a9c0e12b47d68","component":"Spin","field":"speed"}}}"#;
        assert_eq!(line, format!("{expected}\n"));
        let answer: Answer = serde_json::from_str(expected).unwrap();
        assert_eq!(answer.error, Some(failure));
    }

    #[test]
    fn lines_end_at_their_breaks_and_are_kept_short() {
        let mut reader = Cursor::new(b"first\nsecond\r\nthird, cut short".to_vec());
        assert_eq!(read_line(&mut reader).unwrap().as_deref(), Some("first"));
        assert_eq!(read_line(&mut reader).unwrap().as_deref(), Some("second"));
        assert_eq!(read_line(&mut reader).unwrap(), None);
        let mut long = vec![b'x'; MAX_LINE + 1];
        long.push(b'\n');
        let error = read_line(&mut Cursor::new(long)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let mut most = vec![b'x'; MAX_LINE];
        most.push(b'\n');
        let line = read_line(&mut Cursor::new(most)).unwrap();
        assert_eq!(line.map(|line| line.len()), Some(MAX_LINE));
    }

    /// Serves connections one at a time as a game would, answering requests with `answer`, each
    /// until the client goes or `answer` gives `None`, which closes it.
    fn serve(answer: impl Fn(Request) -> Option<String> + Send + 'static) -> Session {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                while let Ok(Some(line)) = read_line(&mut reader) {
                    let Some(answer) = answer(serde_json::from_str(&line).unwrap()) else {
                        break;
                    };
                    if writer.write_all(answer.as_bytes()).is_err() {
                        break;
                    }
                }
            }
        });
        Session {
            app: "Sandbox".to_owned(),
            pid: 1,
            address,
            token: "secret".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0x7ff6_1234_5678,
            player: None,
            project: None,
            protocol: Some(PROTOCOL),
            hot: false,
            cold: None,
        }
    }

    /// Answers `hello` with a challenge under the token `secret`, `prove` with a welcome, `status`
    /// with an object whose keys aren't in order, `slow`, `apply` and `hash` late, and anything
    /// else with an error; `close` closes the connection.
    fn game(request: Request) -> Option<String> {
        let answer = match request.method.as_str() {
            "hello" => {
                let nonce = request.params["nonce"].as_str().unwrap();
                let challenge = Challenge::new("secret", nonce).unwrap();
                Ok(serde_json::to_string(&challenge).unwrap())
            }
            "prove" => {
                Ok(r#"{"app":"Sandbox","pid":1,"engine":"0.1.0 debug","log":null}"#.to_owned())
            }
            "status" => Ok(r#"{"zebra":1,"apple":2}"#.to_owned()),
            "slow" | "apply" | "hash" => {
                thread::sleep(Duration::from_millis(500));
                Ok("{}".to_owned())
            }
            "close" => return None,
            method => Err(Failure::new(codes::API_UNKNOWN_METHOD, method)),
        };
        Some(answer_line(request.id, answer.as_ref().map(String::as_str)))
    }

    #[test]
    fn a_client_says_hello_and_gets_results_as_the_game_wrote_them() {
        let session = serve(game);
        let timeout = Duration::from_secs(10);
        let mut client = Client::connect(&session, "test", timeout).unwrap();
        assert_eq!(client.welcome().app, "Sandbox");
        let status = client.call("status", Value::Null).unwrap();
        assert_eq!(status.get(), r#"{"zebra":1,"apple":2}"#);
        let error = client.call("nonsense", Value::Null).unwrap_err();
        assert_eq!(error, Failure::new(codes::API_UNKNOWN_METHOD, "nonsense"));
        let closed = client.call("close", Value::Null).unwrap_err();
        assert_eq!(closed.code, codes::API_CLOSED.as_str());
        let after = client.call("status", Value::Null).unwrap_err();
        assert_eq!(after.code, codes::API_CLOSED.as_str());
    }

    /// The client proves the token only to a game that proved it first. A game under another
    /// token, as after a crash's port is taken, gets only the `hello`, which holds no token. A game
    /// that predates the challenge gets only the `hello` too: the client doesn't fall back to
    /// sending the token.
    #[test]
    fn a_client_proves_itself_only_to_a_game_that_proves_the_token() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hearing = |answer: fn(Request) -> Option<String>| {
            let heard = Arc::clone(&heard);
            move |request: Request| {
                heard
                    .lock()
                    .unwrap()
                    .push((request.method.clone(), request.params.clone()));
                answer(request)
            }
        };
        let session = serve(hearing(game));
        let client = Client::connect(&session, "test", Duration::from_secs(10)).unwrap();
        assert_eq!(client.welcome().app, "Sandbox");
        let said = std::mem::take(&mut *heard.lock().unwrap());
        let methods: Vec<&str> = said.iter().map(|(method, _)| method.as_str()).collect();
        assert_eq!(methods, ["hello", "prove"]);
        let (hello, prove) = (&said[0].1, &said[1].1);
        let ours = hello["nonce"].as_str().unwrap();
        assert!(is_nonce(ours), "{ours}");
        assert_eq!(hello["client"], "test");
        assert!(hello.get("token").is_none());
        assert!(
            prove["proof"]
                .as_str()
                .is_some_and(|proof| proof.len() == 64)
        );
        drop(client);

        let mut impostor = serve(hearing(game));
        impostor.token = "guess".to_owned();
        let error = Client::connect(&impostor, "test", Duration::from_secs(10)).err();
        assert_eq!(
            error.map(|error| error.code).as_deref(),
            Some(codes::API_UNPROVEN.as_str())
        );
        let said = std::mem::take(&mut *heard.lock().unwrap());
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(!said[0].1.to_string().contains("guess"));

        let old = |request: Request| {
            let refused = Failure::new(codes::API_UNAUTHORIZED, "not the token");
            Some(answer_line(request.id, Err(&refused)))
        };
        let session = serve(hearing(old));
        let error = Client::connect(&session, "test", Duration::from_secs(10)).err();
        assert_eq!(
            error.map(|error| error.code).as_deref(),
            Some(codes::API_OLD_ENGINE.as_str())
        );
        assert_eq!(heard.lock().unwrap().len(), 1);
    }

    /// A side's proof checks only as that side's, under that token and those nonces. So a game's
    /// proof handed back isn't a client's. A proof differing in a byte, or cut short, doesn't
    /// check.
    #[test]
    fn a_proof_checks_only_for_its_side_token_and_nonces() {
        let (client, game) = (nonce().unwrap(), nonce().unwrap());
        assert!(is_nonce(&client) && client != game);
        let token = "0123456789abcdef0123456789abcdef";
        let theirs = proof(token, Side::Game, &client, &game);
        assert!(proves(token, Side::Game, &client, &game, &theirs));
        assert!(!proves(token, Side::Client, &client, &game, &theirs));
        assert!(!proves("another", Side::Game, &client, &game, &theirs));
        assert!(!proves(token, Side::Game, &game, &client, &theirs));
        let mut flipped = theirs.clone().into_bytes();
        flipped[63] = if flipped[63] == b'0' { b'1' } else { b'0' };
        let flipped = String::from_utf8(flipped).unwrap();
        for given in [&flipped, &theirs[..63], "", &format!("{theirs}0")] {
            assert!(!proves(token, Side::Game, &client, &game, given), "{given}");
        }
        assert!(!is_nonce(&client.to_uppercase()) && !is_nonce(&client[1..]));
    }

    #[test]
    fn a_client_gives_up_on_slow_answers() {
        let session = serve(game);
        let mut client = Client::connect(&session, "test", Duration::from_secs(10)).unwrap();
        client.set_timeout(Some(Duration::from_millis(50))).unwrap();
        let error = client.call("slow", Value::Null).unwrap_err();
        assert_eq!(error.code, codes::API_TIMEOUT.as_str());
        assert_eq!(
            client.call("status", Value::Null).unwrap_err().code,
            codes::API_CLOSED.as_str()
        );

        let mut gone = serve(game);
        gone.address = "127.0.0.1:1".parse().unwrap();
        let error = Client::connect(&gone, "test", Duration::from_secs(10)).err();
        assert_eq!(
            error.map(|error| error.code).as_deref(),
            Some(codes::API_CONNECT.as_str())
        );
    }

    /// A read's error doesn't say so.
    #[test]
    fn an_unanswered_change_is_said_to_maybe_have_applied() {
        let mut said = Vec::new();
        for method in ["apply", "hash", "close"] {
            let session = serve(game);
            let mut client = Client::connect(&session, "test", Duration::from_secs(10)).unwrap();
            client.set_timeout(Some(Duration::from_millis(50))).unwrap();
            let error = client.call(method, Value::Null).unwrap_err();
            said.push((error.code, error.message.contains("may yet apply")));
        }
        let said: Vec<(&str, bool)> = (said.iter())
            .map(|(code, may)| (code.as_str(), *may))
            .collect();
        assert_eq!(
            said,
            [
                (codes::API_TIMEOUT.as_str(), true),
                (codes::API_TIMEOUT.as_str(), false),
                (codes::API_CLOSED.as_str(), true)
            ]
        );
        assert!(changes("apply") && changes("snapshot") && !changes("status"));
        assert!(changes("nonsense"), "an unknown method may change the game");
    }

    /// The crate's table of methods lists [`METHOD_TABLE`]'s, in its order, each with what it does
    /// and needs. So the table can't fall behind the methods a game serves.
    #[test]
    fn the_methods_table_lists_each_method_as_method_table_has_it() {
        let rows = include_str!("lib.rs")
            .lines()
            .skip_while(|line| !line.starts_with("//! | method |"))
            .skip(2)
            .take_while(|line| line.starts_with("//! |"));
        let listed: Vec<(String, String, Vec<String>)> = rows
            .map(|row| {
                let cells: Vec<&str> = row["//! ".len()..].split('|').map(str::trim).collect();
                let [_, name, does, _params, _result, needs, _] = cells[..] else {
                    panic!("a row of five cells: {row}");
                };
                let needs = match needs {
                    "-" => Vec::new(),
                    needs => needs
                        .split(", ")
                        .map(|need| need.replace('`', ""))
                        .collect(),
                };
                (name.replace('`', ""), does.to_owned(), needs)
            })
            .collect();
        let want: Vec<(String, String, Vec<String>)> = (METHOD_TABLE.iter())
            .map(|method| {
                let needs = method.needs.iter().map(|&need| need.to_owned()).collect();
                (method.name.to_owned(), method.does.to_owned(), needs)
            })
            .collect();
        assert_eq!(listed, want);
    }

    #[test]
    fn methods_are_named_once_and_listed_by_name() {
        for (at, method) in METHOD_TABLE.iter().enumerate() {
            assert_eq!(METHODS[at], method.name);
            assert_eq!(self::method(method.name), Some(method));
            let named = METHOD_TABLE
                .iter()
                .filter(|other| other.name == method.name);
            assert_eq!(named.count(), 1, "{}", method.name);
        }
        assert_eq!(self::method("nonsense"), None);
    }

    /// A refusal of what a game's engine may not know names both revisions when they differ. The
    /// welcome's revision wins over the session file's, which stands in for a welcome without one.
    #[test]
    fn a_refusal_by_a_game_of_another_revision_names_both() {
        let older = |request: Request| match request.method.as_str() {
            "prove" => {
                let welcome = json!({
                    "app": "Sandbox", "pid": 1, "engine": "0.1.0 debug", "log": null,
                    "protocol": PROTOCOL - 1,
                });
                Some(answer_line(request.id, Ok(&welcome.to_string())))
            }
            "bad" => {
                let refused = Failure::new(codes::API_BAD_PARAMS, "`bad` takes unknown field `x`");
                Some(answer_line(request.id, Err(&refused)))
            }
            "missing" => {
                let refused = Failure::new("ecs.no_entity", "no entity `Hero`");
                Some(answer_line(request.id, Err(&refused)))
            }
            _ => game(request),
        };
        let session = serve(older);
        let timeout = Duration::from_secs(10);
        let mut client = Client::connect(&session, "test", timeout).unwrap();
        assert_eq!(client.welcome().protocol, Some(PROTOCOL - 1));
        for method in ["nonsense", "bad"] {
            let refused = client.call(method, Value::Null).unwrap_err();
            let older = format!("revision {} of the tool API, older than", PROTOCOL - 1);
            assert!(refused.message.contains(&older), "{}", refused.message);
        }
        let missing = client.call("missing", Value::Null).unwrap_err();
        assert_eq!(missing.message, "no entity `Hero`");

        // The welcome of an engine older than its `protocol` leaves the session file's.
        let mut session = serve(game);
        session.protocol = None;
        let mut client = Client::connect(&session, "test", timeout).unwrap();
        assert_eq!(client.welcome().protocol, None);
        let refused = client.call("nonsense", Value::Null).unwrap_err();
        assert!(
            refused.message.contains("no revision"),
            "{}",
            refused.message
        );
        assert!(revisions(Some(PROTOCOL + 1)).is_some_and(|said| said.contains("newer")));
        assert_eq!(revisions(Some(PROTOCOL)), None);
    }
}
