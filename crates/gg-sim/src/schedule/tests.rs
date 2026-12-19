//! Schedules' tests: picking entries by weekday and season, walking to places round walls,
//! arriving, turning mid-walk, failing, and ticks that allocate nothing.

use gg_core::math::{DVec3, Vec2, Vec3};
use gg_world::WorldInternal;

use super::*;
use crate::reflect::Value;
use crate::{
    BodyType, NavMeshVolume2D, RigidBody2D, Tick, Tile, TileMap, step_animation, step_navigation,
};

/// Two rooms a wall apart, joined by the row along the bottom. The map's top left is at the origin,
/// so its tiles span x from 0 to 9 and y from 0 down to -6.
const ROOMS: [&str; 6] = [
    "#########",
    "#   #   #",
    "#   #   #",
    "#   #   #",
    "#       #",
    "#########",
];

/// A world of `rows`, `#` solid, with a 2D volume over them and a clock that runs a minute a
/// tick from `hour` of day 1.
fn world_of(rows: &[String], hour: f64) -> World {
    let mut world = World::default();
    let map = TileMap {
        tiles: rows.to_vec(),
        legend: vec![Tile::new('#', 0).solid(), Tile::new(' ', 1)].into(),
        ..TileMap::default()
    };
    let body = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    world.spawn((Transform::IDENTITY, body, map));
    let size = Vec2::new(rows[0].len() as f32, rows.len() as f32);
    let placed = Transform::from_translation(DVec3::new(
        f64::from(size.x) / 2.0,
        -f64::from(size.y) / 2.0,
        0.0,
    ));
    let volume = NavMeshVolume2D {
        size,
        ..NavMeshVolume2D::default()
    };
    world.spawn((placed, volume));
    let mut clock = Clock {
        seconds_per_minute: Tick::SECONDS,
        ..Clock::default()
    };
    clock.set(1, hour);
    world.spawn(clock);
    world
}

/// `rows` as owned strings.
fn owned(rows: &[&str]) -> Vec<String> {
    rows.iter().map(|&row| row.to_owned()).collect()
}

/// A walker at `at` following `entries`.
fn walker(world: &mut World, at: Vec2, speed: f32, entries: Vec<ScheduleEntry>) -> Entity {
    let placed = Transform::from_translation(at.extend(0.0).as_dvec3());
    let agent = NavAgent {
        speed,
        radius: 0.25,
        ..NavAgent::default()
    };
    let schedule = Schedule {
        entries,
        ..Schedule::default()
    };
    world.spawn((placed, agent, schedule))
}

/// An entity named `name` at `at`, a place to go.
fn place(world: &mut World, name: &str, at: Vec2) -> Entity {
    let placed = Transform::from_translation(at.extend(0.0).as_dvec3());
    world.spawn((placed, Name(name.to_owned())))
}

/// Runs a tick as a layer would, and gives the `Arrived` events the tick before it sent: each one's
/// entity and fields.
fn tick(world: &mut World) -> Vec<(Entity, Value)> {
    world.turn_events();
    let arrived = (0..)
        .map_while(|at| world.received_event(at))
        .filter(|(_, name, _)| *name == "Arrived")
        .map(|(to, _, event)| (to, event.clone()))
        .collect();
    step_animation(world);
    step_navigation(world);
    arrived
}

/// Where `entity` stands, across.
fn at(world: &World, entity: Entity) -> Vec2 {
    let transform = world.get::<Transform>(entity).expect("placed");
    transform.translation.as_vec3().truncate()
}

/// The field `name` of an event.
fn field<'v>(event: &'v Value, name: &str) -> &'v Value {
    let Value::Struct(fields) = event else {
        panic!("{event:?}");
    };
    let found = fields.iter().find(|(field, _)| field.as_ref() == name);
    &found.unwrap_or_else(|| panic!("{name}: {event:?}")).1
}

/// Today's entries replace the everyday ones by the most specific kind that holds: weekdays and
/// seasons both, then weekdays, then seasons. Before today's first, yesterday's last holds, and of
/// equal times the first listed.
#[test]
fn entries_are_picked_by_weekday_and_season_the_more_specific_winning() {
    let spot = |name: &str| Spot::Named(name.to_owned());
    let schedule = Schedule {
        entries: vec![
            ScheduleEntry::new(8.0, spot("Shop")),
            ScheduleEntry::new(18.0, spot("Home")),
            ScheduleEntry::new(10.0, spot("Beach")).on(&["Saturday"]),
            ScheduleEntry::new(9.0, spot("Hearth")).in_seasons(&["Winter"]),
            ScheduleEntry::new(12.0, spot("Rink"))
                .on(&["Saturday"])
                .in_seasons(&["Winter"]),
            ScheduleEntry::new(18.0, spot("Inn")),
        ],
        ..Schedule::default()
    };
    let picked = |day: u32, hour: f64| {
        let mut clock = Clock::default();
        clock.set(day, hour);
        let at = schedule.current(&clock).expect("an entry");
        (clock.weekday().to_owned(), clock.season().to_owned(), at)
    };
    let say = |weekday: &str, season: &str, at: usize| (weekday.to_owned(), season.to_owned(), at);
    assert_eq!(picked(1, 9.0), say("Monday", "Spring", 0));
    assert_eq!(
        picked(1, 8.0),
        say("Monday", "Spring", 0),
        "from its hour on"
    );
    assert_eq!(
        picked(1, 19.0),
        say("Monday", "Spring", 1),
        "the first of equal times"
    );
    assert_eq!(
        picked(2, 7.0),
        say("Tuesday", "Spring", 1),
        "yesterday's last"
    );
    assert_eq!(
        picked(1, 7.0),
        say("Monday", "Spring", 3),
        "the day before day 1's, a winter's Sunday"
    );
    assert_eq!(picked(6, 11.0), say("Saturday", "Spring", 2));
    assert_eq!(
        picked(6, 20.0),
        say("Saturday", "Spring", 2),
        "Saturday's entries replace the everyday ones all day"
    );
    assert_eq!(
        picked(6, 9.0),
        say("Saturday", "Spring", 1),
        "Friday's last"
    );
    assert_eq!(
        picked(7, 7.0),
        say("Sunday", "Spring", 2),
        "Saturday's last"
    );
    assert_eq!(
        picked(7, 9.0),
        say("Sunday", "Spring", 0),
        "every day's again"
    );
    assert_eq!(
        picked(85, 10.0),
        say("Monday", "Winter", 3),
        "a season beats every day"
    );
    assert_eq!(picked(85, 20.0), say("Monday", "Winter", 3));
    assert_eq!(
        picked(90, 13.0),
        say("Saturday", "Winter", 4),
        "both beat either"
    );
    assert_eq!(
        picked(90, 11.0),
        say("Saturday", "Winter", 3),
        "Friday's last, in winter"
    );

    let none = Schedule::default();
    assert_eq!(none.current(&Clock::default()), None);
    let saturdays = Schedule {
        entries: vec![ScheduleEntry::new(10.0, spot("Beach")).on(&["Saturday"])],
        ..Schedule::default()
    };
    let mut clock = Clock::default();
    clock.set(2, 12.0);
    assert_eq!(
        saturdays.current(&clock),
        None,
        "none holds today or yesterday"
    );
}

/// At an entry's hour, the walker walks round the wall to the entity it names and arrives: it
/// turns and plays as the entry says, and its scripts get `Arrived` once, at the next tick.
#[test]
fn an_entity_walks_round_walls_to_its_place_and_arrives() {
    let mut world = world_of(&owned(&ROOMS), 0.0);
    place(&mut world, "Well", Vec2::new(7.0, -2.0));
    let flipbook = Flipbook {
        columns: 4,
        rows: 4,
        frames: 4,
        ..Flipbook::default()
    };
    let well = ScheduleEntry {
        face: Some(1.0),
        clip: Some(ScheduleClip {
            first: 8,
            frames: 2,
        }),
        ..ScheduleEntry::new(1.0, Spot::Named("Well".to_owned()))
    };
    let start = Vec2::new(2.0, -2.0);
    let entries = vec![ScheduleEntry::new(0.0, Spot::Point(start)), well];
    let walker = walker(&mut world, start, 3.0, entries);
    world
        .insert(walker, crate::Sprite::default())
        .expect("alive");
    world.insert(walker, flipbook).expect("alive");
    let mut arrivals = Vec::new();
    let mut lowest = 0.0f32;
    for _ in 0..60 * 12 {
        arrivals.extend(tick(&mut world));
        lowest = lowest.min(at(&world, walker).y);
    }
    let schedule = world.get::<Schedule>(walker).expect("scheduled");
    assert_eq!((schedule.entry, schedule.arrived), (Some(1), true));
    assert!(
        at(&world, walker).distance(Vec2::new(7.0, -2.0)) < 0.15,
        "{}",
        at(&world, walker)
    );
    assert!(lowest < -4.0, "it went down round the wall: {lowest}");
    let places: Vec<_> = (arrivals.iter())
        .map(|(to, event)| {
            (
                *to,
                field(event, "place").clone(),
                field(event, "hour").clone(),
            )
        })
        .collect();
    let named = |name: &str| Value::String(name.to_owned());
    assert_eq!(
        places,
        [
            (walker, named(""), Value::F32(0.0)),
            (walker, named("Well"), Value::F32(1.0))
        ]
    );
    assert_eq!(
        field(&arrivals[1].1, "at"),
        &Value::Vec3(Vec3::new(7.0, -2.0, 0.0))
    );
    let turned = world.get::<Transform>(walker).expect("placed").rotation;
    assert!(
        turned.abs_diff_eq(Quat::from_rotation_z(1.0), 1e-6),
        "{turned}"
    );
    let playing = world.get::<Flipbook>(walker).expect("a flipbook");
    assert_eq!((playing.first, playing.frames), (8, 2));
}

/// A walker loaded at 13:00 goes to the noon entry's place, not the morning's. When an entry
/// changes while it walks, it turns to the new place.
#[test]
fn an_entity_loaded_mid_day_goes_to_the_current_entry_and_turns_as_entries_change() {
    let mut world = world_of(&owned(&ROOMS), 13.0);
    let (left, right) = (Vec2::new(2.0, -2.0), Vec2::new(7.0, -2.0));
    let entries = vec![
        ScheduleEntry::new(8.0, Spot::Point(Vec2::new(2.0, -3.0))),
        ScheduleEntry::new(12.0, Spot::Point(right)),
        ScheduleEntry::new(13.5, Spot::Point(left)),
    ];
    let walker = walker(&mut world, left, 2.0, entries);
    tick(&mut world);
    let schedule = world.get::<Schedule>(walker).expect("scheduled");
    assert_eq!((schedule.entry, schedule.arrived), (Some(1), false));
    let agent = world.get::<NavAgent>(walker).expect("an agent");
    assert_eq!(agent.destination, Some(right.extend(0.0)));
    // Half an hour on, it's on its way round the wall, and turns back.
    let mut arrivals = Vec::new();
    for _ in 0..29 {
        arrivals.extend(tick(&mut world));
    }
    let way = at(&world, walker);
    assert!(way.distance(left) > 0.5 && way.x < 4.0, "on its way: {way}");
    for _ in 0..60 * 8 {
        arrivals.extend(tick(&mut world));
    }
    let schedule = world.get::<Schedule>(walker).expect("scheduled");
    assert_eq!((schedule.entry, schedule.arrived), (Some(2), true));
    assert!(at(&world, walker).distance(left) < 0.15);
    let at_places: Vec<_> = arrivals
        .iter()
        .map(|(_, event)| field(event, "at").clone())
        .collect();
    assert_eq!(
        at_places,
        [Value::Vec3(left.extend(0.0))],
        "never at the right room"
    );
}

/// A place no path reaches warns once, and the walker stays put until its next entry, which it
/// walks to. A name no entity has warns once too.
#[test]
fn an_unreachable_place_warns_once_and_the_entity_stays_put() {
    let logged = crate::testing::logged();
    let walled = owned(&["#######", "# # # #", "#######"]);
    let mut world = world_of(&walled, 0.0);
    let start = Vec2::new(1.5, -1.5);
    let entries = vec![
        ScheduleEntry::new(0.0, Spot::Point(Vec2::new(3.5, -1.5))),
        ScheduleEntry::new(1.0, Spot::Named("Nowhere".to_owned())),
        ScheduleEntry::new(2.0, Spot::Point(Vec2::new(1.5, -1.2))),
    ];
    let walker = walker(&mut world, start, 2.0, entries);
    for _ in 0..59 {
        tick(&mut world);
    }
    let schedule = world.get::<Schedule>(walker).expect("scheduled");
    assert_eq!((schedule.entry, schedule.unreachable), (Some(0), true));
    assert_eq!(
        world.get::<NavAgent>(walker).expect("an agent").destination,
        None
    );
    assert_eq!(at(&world, walker), start, "it stays put");
    for _ in 0..60 {
        tick(&mut world);
    }
    let schedule = world.get::<Schedule>(walker).expect("scheduled");
    assert_eq!((schedule.entry, schedule.unreachable), (Some(1), true));
    for _ in 0..60 {
        tick(&mut world);
    }
    let schedule = world.get::<Schedule>(walker).expect("scheduled");
    assert_eq!((schedule.entry, schedule.arrived), (Some(2), true));
    let codes: Vec<String> = logged
        .codes
        .try_iter()
        .filter(|code| code.starts_with("schedule."))
        .collect();
    assert_eq!(codes, ["schedule.unreachable", "schedule.no_place"]);
}

/// Once walking, the clock and schedules allocate nothing over 1,000 ticks, an entry turning every
/// walker back among them.
#[test]
fn walking_to_schedules_allocates_nothing() {
    // A hall 40 tiles wide, a wall down its middle to the bottom row.
    let mut rows = vec!["#".repeat(40)];
    for row in 1..7 {
        let wall = if row < 6 { '#' } else { ' ' };
        rows.push(format!("#{}{wall}{}#", " ".repeat(18), " ".repeat(19)));
    }
    rows.push("#".repeat(40));
    let mut world = world_of(&rows, 0.0);
    place(&mut world, "East", Vec2::new(37.5, -3.5));
    place(&mut world, "West", Vec2::new(1.5, -3.5));
    for i in 0..4 {
        let entries = vec![
            ScheduleEntry::new(0.0, Spot::Named("East".to_owned())),
            ScheduleEntry::new(10.0, Spot::Named("West".to_owned())),
        ];
        walker(&mut world, Vec2::new(2.5, -1.5 - i as f32), 0.8, entries);
    }
    for _ in 0..64 {
        assert!(tick(&mut world).is_empty());
    }
    let (allocated, ()) = crate::allocations::counted(|| {
        for _ in 0..1_000 {
            world.turn_events();
            step_animation(&mut world);
            step_navigation(&mut world);
        }
    });
    assert_eq!(allocated, 0);
    let turned = world
        .query::<&Schedule>()
        .filter(|schedule| schedule.entry == Some(1));
    assert_eq!(turned.count(), 4, "each turned back at 10:00");
    assert_eq!(
        world
            .query::<&Schedule>()
            .filter(|schedule| schedule.arrived)
            .count(),
        0
    );
}
