//! Tests of the bodies and the styles' kits as a game's own files use them.

use gg_model::{Bone, Built, Fineness, Track};

use super::*;

/// Runs `text` in a look whose palette is `colors`.
fn ran_in(colors: &[(&str, &str)], text: &str) -> Result<Ran, String> {
    let color = |&(name, color): &(&str, &str)| {
        let color = hex(color).expect("a color").truncate();
        (name.to_owned(), color)
    };
    let given = Given {
        palette: colors.iter().map(color).collect(),
    };
    let none = |_: &Path| Err(io::Error::from(io::ErrorKind::NotFound));
    run(Path::new("art/one.model"), text, given, none)
}

fn printed_in(colors: &[(&str, &str)], text: &str) -> Vec<String> {
    let text = format!("{text}\nreturn gg.box({{0, 0, 0}}, {{1, 1, 1}})");
    ran_in(colors, &text).expect("a file").printed
}

fn wrong(text: &str) -> String {
    match ran_in(&[], text) {
        Ok(_) => panic!("{text} ran"),
        Err(why) => why,
    }
}

fn built(colors: &[(&str, &str)], text: &str) -> Built {
    let made = match ran_in(colors, text).expect("a file").made {
        Made::Model(model) => model,
        Made::Set(_) => panic!("a set, not a model"),
    };
    let built = made.build(Fineness::Across(24.0));
    built.unwrap_or_else(|why| panic!("{why}: {text}"))
}

/// The most of a model across, whatever faces it draws.
fn wide(built: &Built) -> f32 {
    let places = built.meshes.iter().flat_map(|mesh| &mesh.positions);
    places.map(|at| at.x).fold(0.0, f32::max)
}

fn track<'a>(built: &'a Built, name: &str) -> &'a Track {
    let clip = built.clips.iter().find(|clip| clip.name == name);
    clip.unwrap_or_else(|| panic!("no {name}"))
}

fn bone(bones: &[Bone], name: &str) -> usize {
    let found = bones.iter().position(|bone| &*bone.name == name);
    found.unwrap_or_else(|| panic!("no bone {name}"))
}

/// Every example in the guides is a file that builds, in the look its page is for.
#[test]
fn the_guides_examples_build() {
    macro_rules! page {
        ($path:literal, $count:literal) => {
            (
                $path,
                include_str!(concat!("../../../../../.agents/skills/", $path)),
                $count,
            )
        };
    }
    let flat = include_str!("../../../../gg-api/src/looks/flat.ron");
    let colors: Vec<(&str, &str)> = (flat.lines())
        .filter_map(|line| line.trim().strip_suffix(',')?.split_once(": "))
        .map(|(name, color)| (name.trim_matches('"'), color.trim_matches('"')))
        .filter(|(_, color)| color.starts_with('#'))
        .collect();
    for (path, page, count) in [
        page!("gg-art/styles/flat.md", 1),
        page!("gg-art/styles/hd2d.md", 2),
        page!("gg-art/styles/people.md", 3),
        page!("gg-art/styles/real.md", 1),
        page!("gg-art/styles/toys.md", 1),
        page!("gg-model/bodies.md", 2),
        page!("gg-model/SKILL.md", 2),
    ] {
        let examples = page.split("```lua\n").skip(1);
        let examples: Vec<&str> = examples.filter_map(|it| it.split("```").next()).collect();
        assert_eq!(examples.len(), count, "{path}");
        let colors = if path.contains("flat") {
            &colors[..]
        } else {
            &[]
        };
        for text in examples {
            let made = ran_in(colors, text).unwrap_or_else(|why| panic!("{path}: {why}"));
            let built = match made.made {
                Made::Model(model) => model.build(Fineness::Across(40.0)).map(drop),
                Made::Set(set) => set.build(Fineness::Across(40.0)).map(drop),
            };
            assert!(built.is_ok(), "{path}: {:?}: {text}", built.err());
        }
    }
}

/// A look's palette is ramps for every kit, over their own of the same name and beside them, and a
/// file may add one. Without either, the kits' colors are as they were written.
#[test]
fn a_looks_colors_reach_every_kit() {
    let show = "local K, Q = gg.toys, gg.diorama\n\
                for _, name in { 'red', 'moss', 'teal' } do\n\
                    local ramp = rawget(K.ramps, name)\n\
                    print(name, if ramp then ramp[1] .. ramp[2] else 'none')\n\
                end\n\
                print(K.flat.red, Q.ramps.red[3], K.ramps.skin[1])";
    let plain = printed_in(&[], show);
    let usual = [
        "red #d0534f#fe6d40",
        "moss #4a6a3c#8aa955",
        "teal none",
        "#cf534f #b93b3c #f3c997",
    ];
    assert_eq!(plain, usual);

    let look = [
        ("red", "#a04040"),
        ("teal", "#308080"),
        ("teal_shade", "#104050"),
        ("teal_light", "#70c0b0"),
    ];
    let given = printed_in(&look, show);
    assert_eq!(given[1], usual[1], "what the look lacks is the kit's");
    assert_eq!(given[2], "teal #104050#70c0b0", "both its ends are given");
    assert_eq!(given[3], "#a04040 #a04040 #f3c997");
    // From one color, a dark foot and a light head.
    let red = given[0].strip_prefix("red ").expect("a red");
    let light = |color: &str| hex(color).expect("a color").truncate().element_sum();
    let own = light("#a04040");
    assert!(
        light(&red[..7]) < own * 0.8 && light(&red[7..]) > own * 1.1,
        "{red}"
    );

    let added = "local K = gg.toys\nK.color('sea', '#204060', '#60a0c0')\nK.color('sand', '#c0a070')\n\
                 print(K.ramps.sea[1], K.ramps.sea[2], K.flat.sand)";
    assert_eq!(printed_in(&look, added), ["#204060 #60a0c0 #c0a070"]);
    // People wear them.
    let person = "return gg.people.person{ skin = 'teal' }:coat('sea'):model()";
    let sea = "gg.toys.color('sea', '#204060')\n";
    assert!(built(&look, &format!("{sea}{person}")).meshes.len() > 3);
    assert!(
        wrong(person).contains("no ramp \"teal\""),
        "{}",
        wrong(person)
    );
}

/// Hair, hats, beards, ears and glasses go round whatever head a person has: nothing of the skull
/// shows through a helmet, and each is as much wider as the head is.
#[test]
fn what_is_worn_fits_every_head() {
    let own = "function() return gg.ellipsoid({ 0, 0.05, 0.6 }, { 0.66, 0.5, 0.6 }) end";
    let heads = [
        "'toy'", "'round'", "'square'", "'long'", "'heart'", "'broad'", own,
    ];
    let mut widths = Vec::new();
    for head in heads {
        let on = |more: &str| {
            let text = format!(
                "local P = gg.people\nlocal p = P.person{{ head = {head}, ears = false }}\n{more}\n\
                 return p:model{{ clips = {{ 'idle' }} }}"
            );
            text
        };
        let bare = wide(&built(&[], &on("")));
        let hooded = wide(&built(&[], &on("p:hat('hood', 'red')")));
        let helmed = wide(&built(&[], &on("p:hair('bob', 'raven')")));
        assert!(
            hooded > bare * 1.05 && hooded < bare * 1.45,
            "{head}: {bare} {hooded}"
        );
        assert!(
            helmed > bare * 1.02 && helmed < bare * 1.45,
            "{head}: {bare} {helmed}"
        );
        widths.push(bare);
        built(
            &[],
            &on("p:beard('full', 'raven'):glasses():hat('helm'):idle{ blinks = { 0.5 } }"),
        );
    }
    assert!(
        widths[3] < widths[0] * 0.9 && widths[5] > widths[0] * 1.1,
        "{widths:?}"
    );
}

/// Each part of a face takes a name, settings or a function, and "none" is none.
#[test]
fn a_face_is_as_its_person_says() {
    let count = |given: &str| {
        let text = format!("return gg.people.person{{ {given} }}:model{{ clips = {{ 'idle' }} }}");
        let made = built(&[], &text);
        let across = wide(&made);
        let triangles: usize = made.meshes.iter().map(|mesh| mesh.indices.len()).sum();
        (made.meshes.len(), across, triangles)
    };
    let bare = "eyes = 'none', brows = 'none', nose = 'none', mouth = 'none', cheeks = 0";
    let (none, _, _) = count(&format!("{bare}, ears = 'none'"));
    for part in [
        "ears = 'round'",
        "eyes = 'almond'",
        "eyes = { like = 'open', color = 'moss', up = 0.45 }",
        "eyes = function() return gg.sphere({ 0, 0, 0 }, 0.08):paint('#ffffff') end",
        "brows = 'bushy'",
        "nose = 'button'",
        "nose = { like = 'long', size = 1.4 }",
        "mouth = 'open'",
        "mouth = { wide = 1.4, up = 0.14 }",
    ] {
        let name = part.split(' ').next().expect("a name");
        let left = bare.split(", ").filter(|it| !it.starts_with(name));
        let mut all: Vec<&str> = left.collect();
        all.push(part);
        if name != "ears" {
            all.push("ears = false");
        }
        assert!(count(&all.join(", ")).0 > none, "{part} draws nothing");
    }
    let [round, pointed] = ["round", "pointed"].map(|ears| count(&format!("ears = '{ears}'")).1);
    assert!(pointed > round * 1.2, "{round} {pointed}");

    for (given, said) in [
        ("waist = 0.7", "a person has no \"waist\""),
        ("flesh = 'bones'", "a person has no \"flesh\""),
        ("ears = 'long'", "no ears \"long\": there is pointed, round"),
        ("eyes = { wide = 2, hight = 1 }", "eyes has no \"hight\""),
        ("head = 'cube'", "no a head \"cube\""),
    ] {
        let why = wrong(&format!("return gg.people.person{{ {given} }}:model()"));
        assert!(why.contains(said), "{given}: {why}");
    }
}

/// A toy of more heads is slimmer for its height, and its limbs and trunk go by what's asked.
#[test]
fn a_taller_person_is_slimmer() {
    let trunk = |given: &str| {
        let text = format!(
            "local p = gg.people.person{{ height = 1.5, {given} }}\n\
             return {{ parts = {{ p:barrel({{ {{ 0.3, 0.9 }}, {{ 0.3, 0.4 }} }}) }} }}"
        );
        wide(&built(&[], &text))
    };
    let [toy, tall, stout] = ["heads = 2.3", "heads = 5", "heads = 5, girth = 1.5"].map(trunk);
    assert!(
        tall < toy * 0.7 && stout > tall * 1.4,
        "{toy} {tall} {stout}"
    );
}

/// What a person takes off in a clip is off there, and the hair it pressed is whole.
#[test]
fn a_hat_comes_off_to_sleep() {
    let made = built(
        &[],
        "local P = gg.people\nlocal p = P.person{}:hair('crop', 'raven')\n\
         return p:doff('sleep', function() p:hat('wool', 'red') end):model{ clips = { 'idle', 'sleep' } }",
    );
    let shown =
        |clip: &str, name: &str| track(&made, clip).bones[bone(&made.bones, name)][0].2.x > 0.5;
    assert!(shown("idle", "doffed") && !shown("sleep", "doffed"));
    assert!(!shown("idle", "unpressed") && shown("sleep", "unpressed"));
}

/// Every softness a blob may have keeps it a blob: it's never flat, nor turned inside out.
#[test]
fn a_blob_of_any_softness_squashes_and_comes_back() {
    for soft in [0.0, 1.0, 1.5, 2.0, 2.5] {
        let text = format!(
            "local b = gg.blob{{ soft = {soft} }}\nreturn {{ body = b, parts = {{ b.skin }} }}"
        );
        let made = built(&[], &text);
        for clip in &made.clips {
            for &(_, _, size) in clip.bones.iter().flatten() {
                let fits = size.min_element() > 0.25 && size.max_element() < 2.2;
                assert!(fits, "{size} in {} of {soft}", clip.name);
            }
        }
    }
}

/// A flyer stands on the legs it's told, whatever its tail, and one without any keeps its wings open.
#[test]
fn a_flyers_legs_are_what_was_asked() {
    let tall = |given: &str| {
        let text = format!(
            "local b = gg.flyer{{ height = 1, {given} }}\nprint(b.measures.ball ~= nil, b.at.back[3], b.measures.beast)"
        );
        printed_in(&[], &text)
    };
    let beast = |given: &str| tall(given)[0].ends_with("true");
    assert!(!beast("like = 'bat', tail = 1") && !beast("like = 'bat', tail = 3"));
    assert!(beast("like = 'dragon'") && beast("like = 'dragon', tail = 0.5"));
    assert!(beast("like = 'bat', stands = 'beast'"));

    for (legs, shut) in [(0.0, false), (1.0, true)] {
        let made = built(
            &[],
            &format!(
                "local b = gg.beasts.beast(gg.flyer{{ legs = {legs} }}, 0.05)\n\
                 return b:wings('bark', {{ edge = 'sand' }}):head(0.3):model{{ clips = {{ 'idle', 'fly' }} }}"
            ),
        );
        let sail = bone(&made.bones, "sail1.l");
        let open = |clip: &str| track(&made, clip).bones[sail].iter().all(|at| at.2.x > 0.5);
        assert!(open("fly"));
        assert_eq!(open("idle"), !shut, "with legs of {legs}");
        assert_eq!(made.bones.iter().any(|bone| &*bone.name == "shut.l"), shut);
    }
}

/// The diorama tells a setting it doesn't take and what's left out, and leaves are a list as the rest are.
#[test]
fn the_dioramas_mistakes_are_told() {
    for (text, said) in [
        (
            "Q.window(1, 1, 9, 9, { flower = true })",
            "a window has no \"flower\"",
        ),
        (
            "Q.leaves({}, 1, 2, 3, 4, 5, 6, 20, 1)",
            "x must be a number, not a table",
        ),
        (
            "Q.stones(48, 30)",
            "seed is missing: it's stones(w, h, seed, ramp?, course?)",
        ),
        ("Q.all(Q.plaster(9, 9, 1), nil)", "all's list 2 is nothing"),
    ] {
        let why = wrong(&format!("local Q = gg.diorama\nreturn {text}"));
        assert!(why.contains(said), "{text}: {why}");
    }
    let leaves = "local Q = gg.diorama\nprint(#Q.all(Q.block(0, 0, 0, 4, 4, 30, '#654321'), Q.leaves(0, 0, 40, 12, 12, 9, 40, 2)))";
    let count: usize = printed_in(&[], leaves)[0].parse().expect("a count");
    assert!(count > 40, "{count}");
}

/// Clips of a file's own go where they say: a wrist and a foot, on a body of any size.
#[test]
fn a_bodys_poses_go_where_they_say() {
    for body in ["like = 'hero'", "like = 'toy'", "like = 'ogre'"] {
        let made = built(
            &[],
            &format!(
                "local M = gg.motion\nlocal b = gg.biped{{ {body} }}\n\
                 local s = {{ hips = {{ 0, 0, -0.04 }}, l = {{ y = -0.05 }}, r = {{ y = 0.06, heel = 20 }}, lh = {{ 0.1, -0.12, 0.6 }} }}\n\
                 local up = M.with(s, {{ rh = {{ 0.16, -0.1, 0.62 }} }})\n\
                 local clips = {{ point = b:cells(8, {{ s, M.mix(s, up, 0.5), up }}), sway = b:cells(8, {{ s, up }}, true) }}\n\
                 return {{ body = b, parts = {{ b.skin }}, clips = clips }}"
            ),
        );
        let point = track(&made, "point");
        assert!(!point.loops && track(&made, "sway").loops);
        assert!((point.times.last().expect("times") - 0.25).abs() < 0.04);
        let height = made.bones[bone(&made.bones, "head")].ends[1].z;
        let last = point.times.len() - 1;
        let stands = super::tests::stands(&made.bones, point, last);
        let wrist = stands[bone(&made.bones, "hand.r")][0];
        assert!(
            wrist.x < 0.0 && wrist.y < 0.0,
            "{body}: {wrist} of {height}"
        );
    }
    let why = wrong("return gg.biped{}:cells(8, { { hip = { 0, 0, 0 } }, {} })");
    assert!(why.contains("a pose has no `hip`"), "{why}");
    let why = wrong("return gg.motion.lerp(1, 2, 0.5)");
    assert!(why.contains("gg.motion has no `lerp`"), "{why}");
}
