//! Baked sheets' models and clips by name: the component that plays one, and what shows it.

use gg_core::math::{Vec2, Vec3};
use gg_renderer::{Sampler, Sprite, Texture};

use super::{Flipbook, Playback};
use crate::ecs::{Mut, Without};
use crate::{Component, Entity, Stands, Transform, World, codes};
use gg_world::sheet::{NamedCells, SheetCells};

/// Shows a model of a baked sheet, or plays one of its clips, by name.
///
/// The sheet is the one its entity's [`Sprite`] shows, whose `<name>.sheet` `gg art bake` wrote. At
/// each tick, [`step_animation`](super::step_animation) finds the name's cells there and has the
/// entity's [`Flipbook`] play them. So a game changes the clip by its name, as with
/// `gg set hero SheetClip.name '"run"'`, and a sheet baked again plays on, whatever cells it has now.
///
/// It needs a `Sprite`, a `Flipbook` and a [`Transform`], as [`WorldAnimation::baked`] gives them.
/// The transform sizes the cell: a bake of another size scales it by as much, which keeps what the
/// game did to it. One that [`Stands`] on a tile world keeps its own, as that draws its cell at its
/// size.
///
/// [`WorldAnimation::baked`]: super::WorldAnimation::baked
#[derive(Clone, Debug, Default, PartialEq, Component)]
pub struct SheetClip {
    /// The clip (`"run"`), the model (`"tree"`), or both for a clip several models have
    /// (`"fox/run"`).
    pub name: String,
    /// The row of the sheet it faces, for a look that draws several directions.
    pub direction: u32,
    /// The name the last tick looked up. Another in `name` starts from its first cell, looping if
    /// the clip ends where it starts.
    pub shown: String,
    /// The clip's own cells a second, as the last tick found it. A sheet baked at another rate
    /// changes the flipbook's by as much, which keeps a speed the game set. -1 while the sheet
    /// lacks the clip, which starts once a bake brings it.
    pub rate: f32,
    /// The size in metres of the cell the transform fits. 0 before the first tick sizes it.
    pub span: Vec2,
    /// Where the model's origin is in that cell as shown, from -0.5 to 0.5, across then up.
    pub pivot: Vec2,
}

impl SheetClip {
    /// Plays `name` from the next tick on, from its start unless it plays already.
    pub fn play(&mut self, name: &str) {
        if self.name != name {
            self.name.clear();
            self.name.push_str(name);
        }
    }
}

/// What shows a model or clip of a baked sheet: components for an entity, usually a child of what
/// it pictures.
#[derive(Clone, Debug, PartialEq)]
pub struct BakedSprite {
    /// The cell the model stands in, or its clip's first, lit through the sheet's maps.
    pub sprite: Sprite,
    /// Plays the clip from its start: round if the clip ends where it starts, else once.
    pub flipbook: Flipbook,
    pub clip: SheetClip,
    /// Sizes the cell in metres and puts the model's origin, the middle of its base, on the
    /// parent's origin.
    pub transform: Transform,
}

impl BakedSprite {
    /// It mirrored, left for right, about the model's origin.
    pub fn flipped(mut self) -> Self {
        let [left, right] = &mut self.sprite.rect;
        std::mem::swap(&mut left.x, &mut right.x);
        let across = 2.0 * self.clip.pivot.x * self.transform.scale.x;
        self.transform.translation += (self.transform.rotation * Vec3::X * across).as_dvec3();
        self.clip.pivot.x = -self.clip.pivot.x;
        self
    }
}

/// What shows `name` of baked sheet `sheet`, as [`WorldAnimation::baked`] says.
///
/// [`WorldAnimation::baked`]: super::WorldAnimation::baked
pub(super) fn baked(world: &World, sheet: Texture, name: &str) -> Option<BakedSprite> {
    let described = world.assets().sheet(sheet)?;
    let cells = &described.cells;
    let named = cells.named(name)?;
    let mut clip = SheetClip {
        name: name.to_owned(),
        shown: name.to_owned(),
        rate: named.rate,
        ..SheetClip::default()
    };
    let mut transform = Transform::IDENTITY;
    fit(&mut clip, &mut transform, cells, false);
    let mut flipbook = Flipbook::default();
    start(&mut flipbook, named);
    aim(&mut flipbook, cells, named, 0);
    Some(BakedSprite {
        sprite: Sprite {
            texture: Some(sheet),
            rect: cells.rect(named.first),
            lit: true,
            normal_map: described.normal,
            surface_map: described.surface,
            sampler: match cells.crisp {
                true => Sampler::NearestClamp,
                false => Sprite::default().sampler,
            },
            ..Sprite::default()
        },
        flipbook,
        clip,
        transform,
    })
}

/// Starts `book` on `named`'s clip.
pub(super) fn start(book: &mut Flipbook, named: &NamedCells) {
    book.rate = named.rate;
    book.playback = match named.loops {
        true => Playback::Loop,
        false => Playback::Once,
    };
    book.delay = 0.0;
    book.time = 0.0;
}

/// Has `book` play the cells `named` has in `cells`, facing `direction`.
fn aim(book: &mut Flipbook, cells: &SheetCells, named: &NamedCells, direction: u32) {
    let direction = direction.min(cells.directions.max(1) - 1);
    let [columns, rows] = cells.grid();
    let first = direction.saturating_mul(named.turn);
    (book.columns, book.rows) = (columns, rows);
    (book.first, book.frames) = (named.first.saturating_add(first), named.frames);
}

/// Whether `sprite` shows its cell mirrored, left for right.
pub(super) fn mirrored(sprite: &Sprite) -> bool {
    let [left, right] = sprite.rect;
    left.x > right.x
}

/// Where the models' origin is in a cell of `cells` shown `mirrored` or not.
fn pivot(cells: &SheetCells, mirrored: bool) -> Vec2 {
    let [across, up] = cells.pivot;
    match mirrored {
        true => Vec2::new(-across, up),
        false => Vec2::new(across, up),
    }
}

/// Sizes `transform` for `cells`' cell, shown `mirrored` or not, from the one it fit.
fn fit(clip: &mut SheetClip, transform: &mut Transform, cells: &SheetCells, mirrored: bool) {
    let (span, pivot) = (Vec2::from(cells.tiles), pivot(cells, mirrored));
    if clip.span == span && clip.pivot == pivot {
        return;
    }
    // The origin's place from the cell's middle, in the cell's scale, before and after.
    let scale = transform.scale.truncate();
    let was = match clip.span.cmpgt(Vec2::ZERO).all() {
        true => clip.span,
        false => Vec2::ONE,
    };
    let grown = scale * span / was;
    let moved = clip.pivot * scale - pivot * grown;
    transform.translation += (transform.rotation * moved.extend(0.0)).as_dvec3();
    transform.scale = Vec3::new(grown.x, grown.y, transform.scale.z);
    (clip.span, clip.pivot) = (span, pivot);
}

/// Has each flipbook with a [`SheetClip`] play the cells its sheet has under that name.
///
/// It writes only what differs, so a clip that plays on marks nothing changed.
pub(super) fn step(world: &mut World) {
    if world.component::<SheetClip>().is_none() {
        return;
    }
    let assets = world.shared_assets().clone();
    type Playing<'a> = (
        &'a mut SheetClip,
        &'a Sprite,
        &'a mut Flipbook,
        Mut<Transform>,
        Without<Stands>,
    );
    for (clip, sprite, book, mut transform, _) in world.query_mut::<Playing<'_>>() {
        let Some(sheet) = sprite.texture.and_then(|texture| assets.sheet(texture)) else {
            continue;
        };
        let cells = &sheet.cells;
        play(clip, book, cells);
        let mirrored = mirrored(sprite);
        if cells.named(&clip.name).is_some()
            && (clip.span != Vec2::from(cells.tiles) || clip.pivot != pivot(cells, mirrored))
        {
            fit(clip, &mut transform, cells, mirrored);
        }
    }
    // What stands on a tile world draws at its cell's size, whatever its transform.
    type Standing<'a> = (&'a mut SheetClip, &'a Sprite, &'a mut Flipbook, &'a Stands);
    for (clip, sprite, book, _) in world.query_mut::<Standing<'_>>() {
        if let Some(sheet) = sprite.texture.and_then(|texture| assets.sheet(texture)) {
            play(clip, book, &sheet.cells);
        }
    }
}

/// Each flipbook in `world` without a [`SheetClip`] that cuts a baked sheet into another grid than the
/// sheet has, and the sheet's grid.
fn miscut(world: &World) -> impl Iterator<Item = (Entity, [u32; 2], [u32; 2])> {
    let books = world.query::<(Entity, &Sprite, &Flipbook, Without<SheetClip>)>();
    books.filter_map(|(entity, sprite, book, _)| {
        let sheet = world.assets().sheet(sprite.texture?)?;
        let (cut, has) = ([book.columns, book.rows], sheet.cells.grid());
        (cut != has).then_some((entity, cut, has))
    })
}

/// Warns of each flipbook in `world` that cuts a baked sheet into another grid than it has, as one does
/// whose sheet was laid out anew: it shows parts of several cells.
#[doc(hidden)]
pub fn warn_of_miscut(world: &World) {
    for (entity, [columns, rows], [across, down]) in miscut(world) {
        let Some(id) = world.id(entity) else {
            continue;
        };
        tracing::warn!(
            code = codes::ANIMATION_MISCUT.as_str(),
            entity = %id,
            "Entity {id}'s Flipbook cuts its sheet into {columns} by {rows} cells, but the sheet has \
             {across} by {down}: it shows other art than its cells'. Name its clip in a `SheetClip`, or \
             give it the sheet's grid"
        );
    }
}

/// [`SheetClip::rate`] while the sheet lacks the clip.
const LACKED: f32 = -1.0;

/// Whether the next [`step`] starts `clip` if its sheet has it. Until then, its flipbook is the
/// last clip's.
pub(super) fn unstarted(clip: &SheetClip) -> bool {
    clip.shown != clip.name || clip.rate == LACKED
}

/// Has `book` play the clip `clip` names in `cells`, from its start if it's new.
fn play(clip: &mut SheetClip, book: &mut Flipbook, cells: &SheetCells) {
    let (starts, renamed) = (unstarted(clip), clip.shown != clip.name);
    if renamed {
        clip.shown.clone_from(&clip.name);
    }
    let Some(named) = cells.named(&clip.name) else {
        // Said once, as the name changes.
        if renamed {
            clip.rate = LACKED;
            tracing::warn!(
                code = codes::ANIMATION_NO_CLIP.as_str(),
                clip = &*clip.name,
                "A sheet clip plays {:?}, which its sheet hasn't: it stays on what it showed",
                clip.name
            );
        }
        return;
    };
    if starts {
        start(book, named);
        clip.rate = named.rate;
    }
    if clip.rate != named.rate {
        book.rate = match clip.rate > 0.0 {
            true => named.rate * (book.rate / clip.rate),
            false => named.rate,
        };
        clip.rate = named.rate;
    }
    aim(book, cells, named, clip.direction);
}

#[cfg(test)]
mod tests {
    use gg_core::math::DVec3;
    use gg_renderer::{Mipmaps, Textures};
    use gg_world::WorldInternal;

    use super::*;
    use crate::{WorldAnimation, step_animation};
    use gg_world::sheet::Described;

    type Named = ([String; 2], [u32; 3], (f32, bool, f32));

    fn named(model: &str, clip: &str, first: u32, frames: u32, loops: bool) -> Named {
        let names = [model, clip].map(String::from);
        (names, [first, frames, frames], (12.0, loops, 0.0))
    }

    /// A sheet of 4 by 2 cells, each a metre across and `tall` metres up, and its texture.
    fn world(names: Vec<Named>) -> (World, Texture) {
        let mut textures = Textures::default();
        let texture = textures.add("sheet", [1, 1], &[0; 4], Mipmaps::None);
        let texture = texture.expect("a texture");
        let mut world = World::seeded(1);
        (world.assets_mut()).add_texture(texture, "a.png".into(), "a".into());
        set(&mut world, texture, 64, names);
        (world, texture)
    }

    fn set(world: &mut World, texture: Texture, tall: u32, names: Vec<Named>) {
        let cells = SheetCells::from_parts(
            [[128, tall * 2], [32, tall]],
            (0, 4),
            (None, 1.0),
            [0.0, -0.25],
            &[],
        );
        let described = Described {
            cells: cells.with_names((2, 0.0), names),
            normal: None,
            surface: None,
            packed: None,
        };
        world.assets_mut().set_sheet(texture, Some(described));
    }

    fn show(world: &mut World, shown: BakedSprite) -> Entity {
        world.spawn((shown.transform, shown.sprite, shown.flipbook, shown.clip))
    }

    fn book(world: &World, entity: Entity) -> Flipbook {
        *world.get::<Flipbook>(entity).expect("a flipbook")
    }

    /// Pixel art's sprites sample the nearest texel, and other sheets' the usual way.
    #[test]
    fn pixel_art_keeps_its_pixels_square() {
        let (mut world, texture) = world(vec![named("cat", "", 0, 1, false)]);
        let sampler = |world: &World| world.baked(texture, "cat").expect("a cat").sprite.sampler;
        assert_eq!(sampler(&world), Sprite::default().sampler);
        let mut described = world.assets().sheet(texture).expect("a sheet").clone();
        described.cells = described.cells.with_crisp(true);
        world.assets_mut().set_sheet(texture, Some(described));
        assert_eq!(sampler(&world), Sampler::NearestClamp);
    }

    /// A flipbook that numbers a sheet's cells by another grid is told of. One that names its clip isn't,
    /// as it takes the sheet's grid at the next tick, nor one whose texture no sheet describes.
    #[test]
    fn a_flipbook_of_another_grid_is_told() {
        let (mut world, sheet) = world(vec![named("cat", "run", 0, 4, true)]);
        let grid = |columns, rows| Flipbook {
            columns,
            rows,
            ..Flipbook::default()
        };
        let sprite = |texture| Sprite {
            texture,
            ..Sprite::default()
        };
        world.spawn((sprite(Some(sheet)), grid(4, 2)));
        world.spawn((sprite(None), grid(3, 2)));
        let clip = world.baked(sheet, "run").expect("a clip").clip;
        world.spawn((sprite(Some(sheet)), grid(3, 2), clip));
        let old = world.spawn((sprite(Some(sheet)), grid(3, 2)));
        let told: Vec<_> = miscut(&world).collect();
        assert_eq!(told, [(old, [3, 2], [4, 2])]);
    }

    /// A clip is found by its name or its model's, sized in metres, its model's origin on its own.
    #[test]
    fn a_clip_is_shown_by_its_name() {
        let names = vec![
            named("cat", "idle", 0, 1, true),
            named("dog", "run", 2, 3, true),
        ];
        let (world, sheet) = world(names);
        let run = world.baked(sheet, "run").expect("a clip");
        for name in ["dog/run", "dog"] {
            let same = world.baked(sheet, name).expect("the clip");
            assert_eq!(same.flipbook, run.flipbook, "{name}");
        }
        assert_eq!(world.baked(sheet, "cat/run"), None);
        assert_eq!((run.flipbook.first, run.flipbook.frames), (2, 3));
        assert_eq!(run.flipbook.playback, Playback::Loop);
        assert_eq!(run.sprite.rect, [Vec2::new(0.5, 0.0), Vec2::new(0.75, 0.5)]);
        assert_eq!(run.transform.scale, Vec3::new(1.0, 2.0, 1.0));
        // The origin is a quarter of the cell below its middle, so the cell stands half up.
        assert_eq!(run.transform.translation, DVec3::new(0.0, 0.5, 0.0));
        let flipped = [Vec2::new(0.75, 0.0), Vec2::new(0.5, 0.5)];
        assert_eq!(run.flipped().sprite.rect, flipped);
    }

    /// What stands on a tile world draws at its cell's size already, so its clip plays without
    /// sizing or moving it.
    #[test]
    fn what_stands_on_a_tile_world_keeps_its_transform() {
        let (mut world, sheet) = world(vec![named("cat", "run", 2, 3, true)]);
        let mut run = world.baked(sheet, "run").expect("a clip");
        run.transform = Transform::from_xyz(3.5, -2.5, 0.3);
        run.clip.span = Vec2::ZERO;
        let placed = run.transform;
        let entity = show(&mut world, run);
        world.insert(entity, Stands).expect("alive");
        for _ in 0..9 {
            step_animation(&mut world);
        }
        assert_eq!(world.get::<Transform>(entity), Some(&placed));
        assert!(book(&world, entity).cell() > 2, "it plays");
    }

    /// A cell in a gutter is sized and shown without it, so its texels keep their size as it plays,
    /// flipped or not. A flipbook alone shows the whole cell, as it's sized by hand.
    #[test]
    fn a_cell_shows_without_its_gutter() {
        let names = vec![named("boss", "fly", 1, 3, true)];
        let (mut world, sheet) = world(Vec::new());
        let size = [4 * 70, 2 * 62];
        let cells = SheetCells::from_parts(
            [size, [68, 60]],
            (1, 4),
            (None, 68.0 / 16.0),
            [0.0, 0.0],
            &[],
        );
        let described = Described {
            cells: cells.with_names((1, 0.0), names),
            normal: None,
            surface: None,
            packed: None,
        };
        world.assets_mut().set_sheet(sheet, Some(described));
        let fly = world.baked(sheet, "fly").expect("a clip");
        let entity = show(&mut world, fly.clone());
        let left = show(&mut world, fly.clone().flipped());
        let alone = world.spawn((fly.transform, fly.sprite, fly.flipbook));
        let texels = |world: &World, entity| {
            let [least, most] = world.get::<Sprite>(entity).expect("a sprite").rect;
            [least, most].map(|at| (at * Vec2::from(size.map(|side| side as f32))).round())
        };
        for _ in 0..20 {
            step_animation(&mut world);
            let cell = book(&world, entity).cell() as f32;
            let [least, most] = [Vec2::new(cell * 70.0 + 1.0, 1.0), Vec2::new(68.0, 60.0)];
            let most = least + most;
            assert_eq!(texels(&world, entity), [least, most]);
            let across = [Vec2::new(most.x, least.y), Vec2::new(least.x, most.y)];
            assert_eq!(texels(&world, left), across);
            let scale = world.get::<Transform>(entity).expect("its place").scale;
            assert_eq!(scale.truncate() * 16.0, most - least, "a texel is a pixel");
            assert_eq!(texels(&world, alone), [least - 1.0, most + 1.0]);
        }
    }

    /// A clip named on the component plays from its start, facing its direction. One the sheet
    /// lacks leaves the last playing.
    #[test]
    fn a_clip_changes_by_its_name() {
        let names = vec![
            named("cat", "idle", 0, 1, true),
            named("cat", "leap", 2, 3, false),
        ];
        let (mut world, sheet) = world(names);
        let idle = world.baked(sheet, "idle").expect("a clip");
        let entity = show(&mut world, idle);
        for _ in 0..9 {
            step_animation(&mut world);
        }
        let clip = world.get_mut::<SheetClip>(entity).expect("its clip");
        clip.play("leap");
        clip.direction = 1;
        step_animation(&mut world);
        let leaps = book(&world, entity);
        assert_eq!((leaps.first, leaps.frames), (5, 3));
        assert_eq!((leaps.playback, leaps.time), (Playback::Once, 1.0 / 64.0));
        let clip = world.get_mut::<SheetClip>(entity).expect("its clip");
        clip.play("swim");
        step_animation(&mut world);
        let still = book(&world, entity);
        assert_eq!((still.first, still.time), (5, 2.0 / 64.0));
    }

    /// A clip named before its sheet has it starts once a bake brings it, as one named after would,
    /// and warns of itself once until then.
    #[test]
    fn a_clip_named_before_its_bake_starts_once_it_s_there() {
        let logged = crate::testing::logged();
        let idle = named("cat", "idle", 0, 2, true);
        let (mut world, sheet) = world(vec![idle.clone()]);
        let shown = world.baked(sheet, "idle").expect("a clip");
        let entity = show(&mut world, shown);
        step_animation(&mut world);
        let clip = world.get_mut::<SheetClip>(entity).expect("its clip");
        clip.play("leap");
        for _ in 0..3 {
            step_animation(&mut world);
        }
        let still = book(&world, entity);
        assert_eq!((still.first, still.time), (0, 4.0 / 64.0), "idle plays on");
        let warned = logged.codes.try_iter();
        assert_eq!(warned.filter(|it| it == "animation.no_clip").count(), 1);
        let leap = named("cat", "leap", 2, 3, false);
        set(&mut world, sheet, 64, vec![idle, leap]);
        step_animation(&mut world);
        let leaps = book(&world, entity);
        assert_eq!((leaps.first, leaps.frames), (2, 3));
        assert_eq!((leaps.playback, leaps.time), (Playback::Once, 1.0 / 64.0));
    }

    /// A sheet baked again has other cells of another size. What plays its clip goes on at its time
    /// in the new ones, its model where it stood, as does a world restored after the bake.
    #[test]
    fn a_playing_clip_follows_its_sheet() {
        let (mut world, sheet) = world(vec![named("cat", "run", 4, 2, true)]);
        let run = world.baked(sheet, "run").expect("a clip");
        let entity = show(&mut world, run);
        // The game plays it at half its speed and draws it twice as large, which a bake keeps.
        world.get_mut::<Flipbook>(entity).expect("a flipbook").rate = 6.0;
        let place = world.get_mut::<Transform>(entity).expect("its place");
        place.scale *= 2.0;
        place.translation *= 2.0;
        step_animation(&mut world);
        let (names, cells, (_, loops, speed)) = named("cat", "run", 0, 3, true);
        set(
            &mut world,
            sheet,
            96,
            vec![(names, cells, (16.0, loops, speed))],
        );
        step_animation(&mut world);
        let runs = book(&world, entity);
        assert_eq!((runs.first, runs.frames, runs.rate), (0, 3, 8.0));
        assert_eq!(runs.time, 2.0 / 64.0);
        let place = world.get::<Transform>(entity).expect("its place");
        assert_eq!(place.scale, Vec3::new(2.0, 6.0, 2.0));
        assert_eq!(place.translation, DVec3::new(0.0, 1.5, 0.0));
    }

    /// A scene names a clip alone, and the first tick sizes and plays it.
    #[test]
    fn a_name_alone_is_enough() {
        let (mut world, sheet) = world(vec![named("cat", "run", 4, 2, true)]);
        let sprite = Sprite {
            texture: Some(sheet),
            ..Sprite::default()
        };
        let clip = SheetClip {
            name: "run".into(),
            ..SheetClip::default()
        };
        let entity = world.spawn((Transform::IDENTITY, sprite, Flipbook::default(), clip));
        step_animation(&mut world);
        let shown = world.baked(sheet, "run").expect("a clip");
        assert_eq!(world.get::<Transform>(entity), Some(&shown.transform));
        assert_eq!(book(&world, entity).first, 4);
    }
}
