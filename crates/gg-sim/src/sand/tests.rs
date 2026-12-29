//! Sand, tested: powders pile, liquids level and layer by weight, fire burns wood to smoke, acid
//! eats rock, settled chunks sleep, and a grid read from text steps as the original does.

use gg_core::math::{Vec2, Vec4};

use super::*;
use crate::{Reflect, Transform};

/// The materials the tests step: air, rock, sand, water, oil, wood, fire, smoke, acid and burning
/// wood, which stays put, lights wood round it and gives off fire.
fn materials() -> Vec<SandMaterial> {
    let color = Vec4::ONE;
    vec![
        SandMaterial::new("air", SandMotion::Static, 0.0, Vec4::ZERO),
        SandMaterial::new("rock", SandMotion::Static, 3.0, color),
        SandMaterial::new("sand", SandMotion::Powder, 1.6, color),
        SandMaterial {
            flow: 6,
            ..SandMaterial::new("water", SandMotion::Liquid, 1.0, color)
        },
        SandMaterial::new("oil", SandMotion::Liquid, 0.8, color)
            .reacting(SandReaction::new("fire", "fire", 0.5)),
        SandMaterial::new("wood", SandMotion::Static, 0.7, color)
            .reacting(SandReaction::new("fire", "burning", 0.2))
            .reacting(SandReaction::new("burning", "burning", 0.03)),
        SandMaterial::new("fire", SandMotion::Gas, 0.1, color).decaying(0.08, "smoke"),
        SandMaterial::new("smoke", SandMotion::Gas, 0.3, color).decaying(0.02, "air"),
        SandMaterial::new("acid", SandMotion::Liquid, 1.1, color)
            .reacting(SandReaction::new("rock", "smoke", 0.2).other("air")),
        SandMaterial::new("burning", SandMotion::Static, 0.7, color)
            .decaying(0.01, "smoke")
            .reacting(SandReaction::new("air", "burning", 0.2).other("fire")),
    ]
}

/// A grid `rows` draws, a character a cell: `#` rock, `s` sand, `w` water, `o` oil, `W` wood,
/// `f` fire, `a` acid, anything else air.
fn grid(rows: &[&str]) -> Sand {
    let (width, height) = (rows[0].len() as u32, rows.len() as u32);
    let mut sand = Sand::new(width, height, materials());
    for (y, row) in (0..).zip(rows) {
        for (x, symbol) in (0..).zip(row.chars()) {
            let name = match symbol {
                '#' => "rock",
                's' => "sand",
                'w' => "water",
                'o' => "oil",
                'W' => "wood",
                'f' => "fire",
                'a' => "acid",
                _ => continue,
            };
            let index = sand.material(name).expect("a material");
            sand.set(x, y, index);
        }
    }
    sand
}

/// The grid as `grid` draws it, with `.` for air, `~` for smoke and `B` for burning wood.
fn rows(sand: &Sand) -> Vec<String> {
    let symbols = [' ', '#', 's', 'w', 'o', 'W', 'f', '~', 'a', 'B'];
    (0..sand.cells.height)
        .map(|y| {
            (0..sand.cells.width)
                .map(|x| symbols[usize::from(sand.cells.material(x, y).expect("in"))])
                .collect::<String>()
                .replace(' ', ".")
        })
        .collect()
}

/// Steps `sand` `steps` times, alone in a world.
fn stepped(sand: Sand, steps: u32) -> Sand {
    let mut world = World::seeded(1);
    let entity = world.spawn((sand,));
    for _ in 0..steps {
        step(&mut world);
    }
    world.get::<Sand>(entity).expect("a grid").clone()
}

/// How many cells of `name` the grid holds.
fn count(sand: &Sand, name: &str) -> usize {
    let index = sand.material(name).expect("a material");
    (sand.cells.cells.iter())
        .filter(|&&cell| cell as u8 == index)
        .count()
}

/// Whether no chunk is awake: the next step looks at nothing.
fn asleep(sand: &Sand) -> bool {
    !sand.cells.awake.is_empty() && sand.cells.awake.iter().all(|rect| rect.x0 >= rect.x1)
}

/// Sand falls, piles no steeper than 45° and keeps every grain, then sleeps.
#[test]
fn sand_falls_and_piles() {
    let mut rows_in = vec!["..........."; 8];
    rows_in[0] = "...sssss...";
    rows_in[1] = "....sss....";
    rows_in[2] = ".....s.....";
    let sand = stepped(grid(&rows_in), 40);
    assert_eq!(count(&sand, "sand"), 9);
    let shown = rows(&sand);
    let is_sand = |x: u32, y: u32| sand.cells.material(x, y) == Some(2);
    for (x, y) in (0..11).flat_map(|x| (0..7).map(move |y| (x, y))) {
        if is_sand(x, y) {
            let held = (x.saturating_sub(1)..=x + 1).all(|below| is_sand(below, y + 1));
            assert!(held, "a grain at {x}, {y} rests on three: {shown:#?}");
        }
    }
    assert!(
        shown[..5].iter().all(|row| !row.contains('s')),
        "{shown:#?}"
    );
    assert!(asleep(&sand), "a settled pile sleeps");
}

/// Water poured in a basin spreads and levels to within a cell, and sleeps.
#[test]
fn water_levels_out() {
    let mut rows_in = vec!["#..................#"; 10];
    rows_in[9] = "####################";
    for row in rows_in.iter_mut().take(8) {
        *row = "#.......www........#";
    }
    let sand = stepped(grid(&rows_in), 300);
    assert_eq!(count(&sand, "water"), 24);
    let shown = rows(&sand);
    // 24 cells over 18 columns: a full row and part of another.
    assert_eq!(shown[8].matches('w').count(), 18, "{shown:#?}");
    assert_eq!(shown[7].matches('w').count(), 6, "{shown:#?}");
    assert!(asleep(&sand), "a level pool sleeps: {:?}", sand.cells.awake);
}

/// Oil under water rises through it and floats on top, and sand sinks through both: down each
/// column, air, then oil, then water, then sand.
#[test]
fn liquids_layer_by_weight() {
    let rows_in = [
        "#......#", "#.ssss.#", "#wwwwww#", "#wwwwww#", "#oooooo#", "#oooooo#", "########",
    ];
    let sand = stepped(grid(&rows_in), 600);
    let shown = rows(&sand);
    for x in 1..7 {
        let order = (0..6).map(|y| match &shown[y][x..=x] {
            "." => 0,
            "o" => 1,
            "w" => 2,
            _ => 3,
        });
        assert!(order.is_sorted(), "column {x}: {shown:#?}");
    }
    assert_eq!(shown[5].matches('s').count(), 4, "{shown:#?}");
    assert_eq!([count(&sand, "oil"), count(&sand, "water")], [12, 12]);
}

/// Fire lights wood, which burns where it is to smoke, lighting the wood round it; the smoke rises
/// and clears.
#[test]
fn fire_burns_wood_to_smoke() {
    let mut rows_in = vec!["...................."; 24];
    rows_in[20] = "....WWWWWWWWWWWW....";
    rows_in[21] = "....WWWWWWWWWWWW....";
    rows_in[22] = "........ff..........";
    let start = grid(&rows_in);
    let early = stepped(start.clone(), 30);
    assert!(count(&early, "burning") > 0, "fire lights wood");
    assert!(count(&early, "smoke") > 0, "fire burns to smoke");
    let late = stepped(start, 1500);
    assert_eq!(count(&late, "wood"), 0, "{:#?}", rows(&late));
    assert_eq!(
        count(&late, "fire") + count(&late, "smoke") + count(&late, "burning"),
        0
    );
    assert!(asleep(&late));
}

/// Acid eats down through rock, giving off smoke, and is spent doing it.
#[test]
fn acid_eats_rock() {
    let mut rows_in = vec!["#..........#"; 12];
    rows_in[2] = "#...aaaa...#";
    for row in &mut rows_in[6..] {
        *row = "############";
    }
    let mut world = World::seeded(1);
    let sand = grid(&rows_in);
    let rock = count(&sand, "rock");
    let entity = world.spawn(sand);
    let mut smoked = false;
    for _ in 0..200 {
        step(&mut world);
        smoked |= count(world.get::<Sand>(entity).expect("a grid"), "smoke") > 0;
    }
    let sand = world.get::<Sand>(entity).expect("a grid");
    assert!(smoked, "acid gives off smoke before it clears");
    assert_eq!(count(sand, "acid"), 0);
    assert_eq!(count(sand, "rock"), rock - 4, "one rock per acid cell");
}

/// Steps alike whether every chunk is awake or only those a step woke: a grid read back from its
/// text, waking every chunk, goes on exactly as the grid it was read from.
#[test]
fn a_grid_read_from_text_steps_as_its_original() {
    let mut sand = Sand {
        seed: 7,
        shapes: vec![
            SandShape {
                material: "rock".into(),
                form: SandForm::Rect {
                    x: 0,
                    y: 150,
                    width: 200,
                    height: 10,
                },
                ..SandShape::default()
            },
            SandShape {
                material: "sand".into(),
                form: SandForm::Circle {
                    x: 60,
                    y: 40,
                    radius: 25,
                },
                fill: 0.7,
                ..SandShape::default()
            },
            SandShape {
                material: "water".into(),
                form: SandForm::Rect {
                    x: 110,
                    y: 20,
                    width: 60,
                    height: 50,
                },
                ..SandShape::default()
            },
            SandShape {
                material: "wood".into(),
                form: SandForm::Rect {
                    x: 10,
                    y: 120,
                    width: 30,
                    height: 20,
                },
                ..SandShape::default()
            },
            SandShape {
                material: "fire".into(),
                form: SandForm::Rect {
                    x: 20,
                    y: 141,
                    width: 3,
                    height: 2,
                },
                ..SandShape::default()
            },
        ],
        ..Sand::new(200, 160, materials())
    };
    sand.make();
    let mut world = World::seeded(1);
    let original = world.spawn((sand,));
    for _ in 0..80 {
        step(&mut world);
    }
    let text = world
        .get::<Sand>(original)
        .expect("a grid")
        .cells
        .to_value();
    let mut read = world.get::<Sand>(original).expect("a grid").clone();
    read.cells = SandCells::from_value(&text).expect("cells read back");
    assert_eq!(
        read.cells,
        world.get::<Sand>(original).expect("a grid").cells
    );
    let copy = world.spawn((read,));
    for _ in 0..200 {
        step(&mut world);
        let [a, b] = [original, copy].map(|grid| &world.get::<Sand>(grid).expect("a grid").cells);
        assert!(a == b, "the copy parted from its original");
    }
    let sand = world.get::<Sand>(original).expect("a grid");
    let awake: u64 = (sand.cells.awake.iter())
        .map(|r| u64::from(r.x1.saturating_sub(r.x0)) * u64::from(r.y1.saturating_sub(r.y0)))
        .sum();
    assert!(
        awake < 200 * 160 / 2,
        "most of the grid sleeps: {awake} cells awake"
    );
}

/// Cells read back from their text, which runs keep short.
#[test]
fn cells_read_back_from_compact_text() {
    let sand = grid(&["..s..", "..s..", "#####"]);
    let text = sand.cells.text();
    assert_eq!(text, "5x3:0*2,2,0*4,2,0*2,1*5");
    let read = SandCells::from_text(&text).expect("read back");
    assert_eq!(read, sand.cells);
    assert_eq!(
        SandCells::from_text("").expect("empty"),
        SandCells::default()
    );
    for bad in [
        "5x3",
        "5x3:0*14",
        "5x3:0*16",
        "5x3:300*15",
        "9000x9000:0",
        "2x2:1*4,2*1",
        "2x2:1*4,garbage",
    ] {
        let error = SandCells::from_text(bad).expect_err(bad);
        assert_eq!(error.code(), "sand.bad_cells", "{bad}");
    }
}

/// What grids measure, pinned: one unmade and one made, before and after a fill makes the first,
/// and cells' text as a script gives it, which reads as the grid it makes.
#[test]
fn grids_measure_as_pinned() {
    use crate::ecs::{Measured, text_bytes};

    let mut world = World::seeded(1);
    let mut kept = Measured::default();
    let unmade = Sand {
        cells: SandCells::default(),
        ..Sand::new(64, 32, materials())
    };
    let grid = world.spawn((Transform::IDENTITY, unmade));
    world.spawn(Sand::new(16, 8, materials()));
    let before = world.measure(&mut kept);
    fill(&mut world);
    let after = world.measure(&mut kept);
    let id = world.component::<Sand>().expect("registered");
    let Value::Struct(fields) = Sand::default().to_value() else {
        panic!("a struct");
    };
    let cells = fields.iter().position(|(name, _)| name == "cells");
    let cells = u32::try_from(cells.expect("a field")).expect("few");
    let text = world.get::<Sand>(grid).expect("a grid").cells.text();
    let given = world.given_text_bytes(&mut kept, id, cells, text.as_bytes());
    let given_other = world.given_text_bytes(&mut kept, id, 0, text.as_bytes());
    let field: &dyn Reflect = &world.get::<Sand>(grid).expect("a grid").cells;
    let read = text_bytes(field, b"100x100:");
    let plain = text_bytes(&String::new(), b"100x100:");
    assert_eq!(
        [before, after, given, given_other, read, plain],
        [8774, 8774, 4368, 20, 21266, 16],
        "{text}"
    );
}

/// Shapes make the grid in order, and a scene saves the grid without its cells until some change.
#[test]
fn shapes_make_the_grid_and_scenes_save_them_alone() {
    let mut sand = Sand {
        shapes: vec![
            SandShape {
                material: "rock".into(),
                form: SandForm::Rect {
                    x: -2,
                    y: 2,
                    width: 20,
                    height: 9,
                },
                ..SandShape::default()
            },
            SandShape {
                material: "water".into(),
                form: SandForm::Polygon {
                    points: vec![
                        Vec2::new(2.0, 0.0),
                        Vec2::new(8.0, 0.0),
                        Vec2::new(5.0, 6.0),
                    ],
                },
                over: "rock".into(),
                ..SandShape::default()
            },
        ],
        ..Sand::new(10, 4, materials())
    };
    sand.cells = SandCells::default();
    sand.make();
    // Cells whose middles the triangle holds: 4 of row 2 and 2 of row 3.
    assert_eq!(
        rows(&sand),
        ["..........", "..........", "###wwww###", "####ww####"]
    );
    let made = sand.made;
    assert_ne!(made, 0);
    sand.shapes[0].form = SandForm::Rect {
        x: 0,
        y: 3,
        width: 10,
        height: 1,
    };
    sand.make();
    // Water fills only rock: none is left in row 2.
    assert_eq!(rows(&sand)[2..], ["..........", "####ww####"]);
    assert_ne!(sand.made, made);
    let mut world = World::seeded(1);
    let entity = world.spawn((sand,));
    let component = world.component::<Sand>().expect("registered");
    let as_saved = |world: &World| {
        let value = world.get::<Sand>(entity).expect("a grid").to_value();
        Sand::from_value(&saved(world, entity, component, value)).expect("a grid")
    };
    let made = as_saved(&world);
    assert_eq!((made.cells, made.made), (SandCells::default(), 0));
    // A material put before others moves their places. The shapes find theirs, saved or not.
    let grid = world.get_mut::<Sand>(entity).expect("a grid");
    grid.materials.insert(1, SandMaterial::default());
    let mut moved = as_saved(&world);
    moved.make();
    assert_eq!(moved.name_at(0, 3), Some("rock"));
    let grid = world.get_mut::<Sand>(entity).expect("a grid");
    grid.make();
    assert_eq!(grid.name_at(0, 3), Some("rock"));
    assert!(world.get_mut::<Sand>(entity).expect("a grid").set(1, 0, 1));
    let mut dug = as_saved(&world);
    dug.make();
    assert_eq!(&dug, world.get::<Sand>(entity).expect("a grid"));
}

/// A shape paints a material given after it, and paints the same one once others move its place in
/// the list.
#[test]
fn shapes_follow_the_materials_they_name() {
    let lava = SandMaterial::new("lava", SandMotion::Liquid, 2.0, Vec4::ONE);
    let form = SandForm::Rect {
        x: 0,
        y: 0,
        width: 4,
        height: 1,
    };
    let mut sand = Sand {
        shapes: vec![SandShape {
            material: "lava".into(),
            form,
            ..SandShape::default()
        }],
        ..Sand::new(4, 2, materials())
    };
    sand.make();
    assert_eq!(sand.name_at(0, 0), Some("air"));
    sand.materials.push(lava);
    sand.make();
    assert_eq!(sand.name_at(0, 0), Some("lava"));
    sand.materials.insert(1, SandMaterial::default());
    sand.make();
    assert_eq!(sand.name_at(0, 0), Some("lava"));
    // A material no shape names leaves the grid as play has it.
    sand.set(3, 1, 1);
    sand.materials.push(SandMaterial::default());
    sand.make();
    assert_eq!(sand.cells.material(3, 1), Some(1));
}

/// Frames of a stopped game show a drawn grid at the size and shapes it's given, and lose none of
/// its cells: another size, an undo or a restart finds them. A step takes the grid as shown.
#[test]
fn a_drawn_grid_keeps_its_cells_until_a_step() {
    use crate::ecs::{Log, Operation};

    let mut world = World::seeded(1);
    let entity = world.spawn((grid(&[".......#", "########"]),));
    let id = world.id(entity).expect("alive");
    let drawn = world.get::<Sand>(entity).expect("a grid").clone();
    let mut log = Log::default();
    let mut edit = |world: &mut World, path: &str, value: Value| {
        let set = Operation::Set {
            entity: id,
            component: "Sand".into(),
            path: path.into(),
            value,
        };
        log.apply(world, set).expect("set");
        show(world);
    };
    let shown = |world: &World| rows(world.get::<Sand>(entity).expect("a grid"));
    edit(&mut world, "width", Value::UInt(1));
    assert_eq!(shown(&world), [".", "#"]);
    edit(&mut world, "width", Value::UInt(9));
    assert_eq!(shown(&world), [".......#.", "########."], "typed over");
    let rock = SandShape {
        material: "rock".into(),
        form: SandForm::Rect {
            x: 0,
            y: 0,
            width: 9,
            height: 2,
        },
        ..SandShape::default()
    };
    edit(&mut world, "shapes", vec![rock].to_value());
    assert_eq!(shown(&world), ["#########"; 2]);
    let held = world.get::<Sand>(entity).expect("a grid").to_value();
    for _ in 0..3 {
        assert!(log.undo(&mut world).expect("undone"));
        show(&mut world);
    }
    assert_eq!(world.get::<Sand>(entity), Some(&drawn));
    assert_eq!(shown(&world), [".......#", "########"]);

    // As a restart reads it back, shaped still.
    let mut read = Sand::from_value(&held).expect("read back");
    read.shapes.clear();
    read.width = 3;
    *world.get_mut::<Sand>(entity).expect("a grid") = read;
    show(&mut world);
    step(&mut world);
    world.get_mut::<Sand>(entity).expect("a grid").width = 8;
    show(&mut world);
    assert_eq!(shown(&world), ["........", "###....."], "a step cropped it");
}

/// A grid that had shapes since it was made keeps what the last of them painted once they go, not
/// what earlier shapes did. From then on its cells are its own: a new first shape hides them, and an
/// undo finds them. All of it holds with a restart before each edit.
#[test]
fn a_grid_keeps_what_its_last_shapes_painted() {
    let row = |material: &str, y: i32| SandShape {
        material: material.into(),
        form: SandForm::Rect {
            x: 0,
            y,
            width: 9,
            height: 1,
        },
        ..SandShape::default()
    };
    for restarts in [false, true] {
        // As a scene's grid with shapes loads.
        let mut sand = Sand {
            shapes: vec![row("rock", 0)],
            cells: SandCells::default(),
            ..Sand::new(4, 2, materials())
        };
        let edited = |sand: &mut Sand, shapes: &[SandShape], width: u32| {
            if restarts {
                *sand = Sand::from_value(&sand.to_value()).expect("read back");
            }
            let mut world = World::seeded(1);
            let entity = world.spawn((std::mem::take(sand),));
            // An edit shows the grids before and after it.
            show(&mut world);
            let grid = world.get_mut::<Sand>(entity).expect("a grid");
            (grid.shapes, grid.width) = (shapes.to_vec(), width);
            show(&mut world);
            assert!(!world.query::<&Sand>().any(Sand::unshown));
            *sand = world.get::<Sand>(entity).expect("a grid").clone();
            rows(sand)
        };
        let mut edit = |shapes: &[SandShape], width: u32| edited(&mut sand, shapes, width);
        assert_eq!(edit(&[row("rock", 0)], 4), ["####", "...."]);
        assert_eq!(edit(&[row("wood", 1)], 4), ["....", "WWWW"]);
        assert_eq!(edit(&[row("wood", 1)], 6), ["......", "WWWWWW"]);
        assert_eq!(edit(&[], 6), ["......", "WWWWWW"], "the shapes went");
        assert_eq!(edit(&[], 2), ["..", "WW"]);
        assert_eq!(edit(&[row("rock", 0)], 2), ["##", ".."]);
        assert_eq!(edit(&[row("rock", 1)], 2), ["..", "##"]);
        assert_eq!(edit(&[], 6), ["......", "WWWWWW"], "undone");
        // The undos before that paint the shapes again.
        assert_eq!(edit(&[row("wood", 1)], 6), ["......", "WWWWWW"]);
        assert_eq!(edit(&[row("rock", 0)], 4), ["####", "...."]);
        assert_eq!(edit(&[], 4), ["####", "...."]);
        assert_eq!(sand.cells.text(), "4x2:1*4,0*4");
        // What was dug since the shapes made it stays as they go and come back.
        edited(&mut sand, &[row("rock", 0)], 4);
        assert!(sand.set(1, 0, 0));
        assert_eq!(edited(&mut sand, &[], 4), ["#.##", "...."]);
        assert_eq!(edited(&mut sand, &[row("rock", 0)], 4), ["#.##", "...."]);
        // A file with its shapes taken out saves alike before and after a frame shows it.
        sand.shapes.clear();
        let mut world = World::seeded(1);
        let entity = world.spawn((sand,));
        let text = world.save_scene(&[entity]).expect("saved");
        show(&mut world);
        assert_eq!(world.save_scene(&[entity]).expect("saved"), text);
    }
}

/// Painting pours a circle of a material where a point is in the world, over what it's told, and
/// reading finds the material there.
#[test]
fn painting_pours_where_the_world_says() {
    let mut world = World::seeded(1);
    let at = Transform::from_xyz(10.0, 20.0, 0.0).with_scale(gg_core::math::Vec3::splat(0.5));
    world.spawn((Sand::new(40, 40, materials()), at));
    // Cell 10 of row 10 is 5 units right of the grid and 5 down.
    let middle = Vec2::new(15.25, 14.75);
    assert_eq!(world_sand(&world, middle), Some("air"));
    let painted = paint_sand(&mut world, middle, 1.5, "sand", None);
    // 3 cells' radius: the cells whose middles are within it.
    assert_eq!(painted, 29);
    assert_eq!(world_sand(&world, middle), Some("sand"));
    assert_eq!(paint_sand(&mut world, middle, 1.5, "water", Some("air")), 0);
    assert_eq!(paint_sand(&mut world, middle, 1.5, "lava", None), 0);
    assert_eq!(world_sand(&world, Vec2::new(9.0, 20.0)), None);
}

/// Extreme circles and polygons stay within the grid without overflowing.
#[test]
fn extreme_sand_forms_stay_within_the_grid() {
    let circle = SandForm::Circle {
        x: i32::MIN,
        y: 0,
        radius: u32::MAX,
    };
    assert_eq!(circle.bounds(4, 4), [0, 0, 4, 4]);
    assert!(circle.covers(0, 0));

    let polygon = SandForm::Polygon {
        points: vec![Vec2::ZERO, Vec2::new(1.0e20, 0.0), Vec2::new(0.0, 1.0e20)],
    };
    assert_eq!(polygon.bounds(8, 8), [0, 0, 8, 8]);
}

/// Two sand grids with distinct unknown-material digests each warn `sand.unknown_material` once
/// instead of ping-ponging warnings every tick.
#[test]
fn two_grids_with_unknown_materials_warn_once_each() {
    let logged = crate::testing::logged();
    let mut world = World::default();
    let grid = |name: &str, missing: &str| Sand {
        width: 4,
        height: 4,
        materials: vec![
            SandMaterial::default(),
            SandMaterial {
                name: name.to_owned(),
                motion: SandMotion::Powder,
                decay: 0.1,
                decays_into: missing.to_owned(),
                ..SandMaterial::default()
            },
        ],
        ..Sand::default()
    };
    let a = world.spawn((grid("ash", "missing_a"),));
    world.spawn((grid("ember", "missing_b"),));

    for _ in 0..10 {
        step(&mut world);
    }
    let warnings: Vec<_> = logged
        .codes
        .try_iter()
        .filter(|code| code == "sand.unknown_material")
        .collect();
    assert_eq!(warnings.len(), 2, "once per distinct broken digest");

    // Editing a grid to a new unknown material digest warns once more.
    world.get_mut::<Sand>(a).expect("alive").materials[1].decays_into = "missing_c".to_owned();
    for _ in 0..5 {
        step(&mut world);
    }
    let warnings: Vec<_> = logged
        .codes
        .try_iter()
        .filter(|code| code == "sand.unknown_material")
        .collect();
    assert_eq!(warnings.len(), 1, "new broken digest warns once");
}
