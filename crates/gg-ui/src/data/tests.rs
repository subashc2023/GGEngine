//! What code sets, what moves by it, and what it's told of.

use gg_diag::Code;

use super::*;
use crate::allocations::counted;
use crate::codes;
use crate::library::Library;
use crate::testing::{NoFiles, library};

const FILE: &str = r#"
data {
    gold: 0
    over: false
    title: "SHOP"
    tint: #ffffff
    icon: image "ui/coin.png"
    slots: [
        { key: 1, label: "one", count: 3, lit: false }
        { key: 2, label: "two" }
    ]
}
"#;

struct Bench {
    library: Library,
    model: Model,
    warnings: Warnings,
}

impl Bench {
    fn new(file: &str) -> Self {
        let library = library(file);
        let model = Model::new(template(&library));
        Self {
            library,
            model,
            warnings: Warnings::new("hud", "test.ui"),
        }
    }

    fn reload(&mut self, file: &str) {
        let loaded = self.library.load("test.ui", file, &mut NoFiles);
        loaded.expect("a good file");
        self.model.adopt(template(&self.library));
    }

    fn set<'a>(&mut self, name: &str, value: impl Into<Data<'a>>) {
        self.model.set(name, value.into());
    }

    fn get(&self, name: &str) -> Data<'_> {
        self.model.slot(self.at(name))
    }

    fn at(&self, name: &str) -> u16 {
        self.model.find(name).expect("a name of the file's") as u16
    }

    /// Writes `slots` whole, each item its key, label and count.
    fn write(&mut self, items: &[(u64, &str, u32)]) {
        let mut list = self.model.list("slots", &mut self.warnings);
        for (key, label, count) in items {
            list.item(*key).set("label", *label).set("count", *count);
        }
    }

    /// Each item of `slots`: its key, label, count and whether it's lit.
    fn slots(&self) -> Vec<(Key<'_>, Data<'_>, Data<'_>, Data<'_>)> {
        let at = self.at("slots");
        let field = |item, name| {
            let items = self.model.items(at).expect("a list");
            let field = items.field(name, 0).expect("a field") as u16;
            self.model.field(at, item, field)
        };
        let item = |item| {
            (
                self.model.key(at, item),
                field(item, "label"),
                field(item, "count"),
                field(item, "lit"),
            )
        };
        (0..self.model.len(at)).map(item).collect()
    }

    /// What's warned of now, each its code and message.
    fn told(&mut self) -> Vec<(Code, String)> {
        self.model.tell(&mut self.warnings);
        let told = self.warnings.take();
        told.map(|one| (one.code, one.message)).collect()
    }
}

fn template(library: &Library) -> &Template {
    let file = library.file("test.ui").expect("a file that's loaded");
    &library.compiled(file).template
}

fn item(key: u64, label: &str, count: f64) -> (Key<'_>, Data<'_>, Data<'_>, Data<'_>) {
    let (label, count) = (Data::Text(label), Data::Number(count));
    (Key::Number(key), label, count, Data::Flag(false))
}

#[test]
fn a_value_moves_only_as_it_changes() {
    let mut bench = Bench::new(FILE);
    assert_eq!(bench.get("gold"), Data::Number(0.0));
    assert_eq!(bench.get("icon"), Data::Asset("ui/coin.png"));
    let gold = bench.at("gold");
    bench.set("gold", 0);
    let (moved, set) = (bench.model.moved(gold), bench.model.set_at(gold));
    assert_eq!((moved, set), (0, 1), "the same value again is only set");
    bench.set("gold", 12);
    assert_eq!(bench.get("gold"), Data::Number(12.0));
    assert_eq!((bench.model.moved(gold), bench.model.set_at(gold)), (2, 2));
    assert_eq!(bench.model.moved(bench.at("over")), 0, "another's");
    bench.set("title", "HALL");
    bench.model.set_fmt("title", format_args!("HALL"));
    assert_eq!(bench.model.moved(bench.at("title")), 3);
    bench.model.set_fmt("title", format_args!("{}:{:02}", 1, 2));
    assert_eq!(bench.get("title"), Data::Text("1:02"));
    // What isn't a number is the same one each time.
    bench.set("gold", f64::NAN);
    let moved = bench.model.moved(gold);
    bench.set("gold", f64::NAN);
    bench.set("tint", Vec4::NAN);
    bench.set("tint", Vec4::NAN);
    assert_eq!(bench.model.moved(gold), moved);
    assert_eq!(bench.model.moved(bench.at("tint")), moved + 2);
    assert!(!bench.model.stale());
    assert_eq!(bench.told(), []);
}

#[test]
fn text_names_an_image_and_an_image_gives_text() {
    let mut bench = Bench::new(FILE);
    bench.set("icon", "ui/gem.png");
    bench.set("title", Data::Asset("ui/gem.png"));
    assert_eq!(bench.get("icon"), Data::Asset("ui/gem.png"));
    assert_eq!(bench.get("title"), Data::Text("ui/gem.png"));
    assert_eq!(bench.told(), []);
}

/// What the file doesn't take is warned of at the next rebind, once, and changes nothing.
#[test]
fn what_the_file_doesn_t_take_is_told_once() {
    let mut bench = Bench::new(FILE);
    for _ in 0..3 {
        bench.set("glod", 1);
        bench.set("gold", "twelve");
        bench.set("slots", 1);
        let mut list = bench.model.list("slots", &mut bench.warnings);
        list.item("one").set("cuont", 1).set("count", true);
        list.item(2_u32).set("key", 3);
        drop(list);
        drop(bench.model.list("over", &mut bench.warnings));
        bench.model.list("shop", &mut bench.warnings).item(1_u32);
    }
    let told = bench.told();
    let expected = [
        (
            codes::UI_UNBOUND,
            "code sets `glod`, which UI `hud` doesn't",
        ),
        (
            codes::UI_WRONG_TYPE,
            "`gold` in UI `hud` is a number, and code",
        ),
        (
            codes::UI_WRONG_TYPE,
            "`slots` in UI `hud` is a list, and code",
        ),
        (
            codes::UI_WRONG_TYPE,
            "the `key` of `slots` in UI `hud` is a num",
        ),
        (
            codes::UI_UNBOUND,
            "code sets `cuont` of an item of `slots`, and",
        ),
        (
            codes::UI_WRONG_TYPE,
            "the `count` of `slots` in UI `hud` is a n",
        ),
        (
            codes::UI_UNBOUND,
            "code sets the `key` of an item of `slots` in",
        ),
        (
            codes::UI_WRONG_TYPE,
            "`over` in UI `hud` is a flag, and code gi",
        ),
        (
            codes::UI_UNBOUND,
            "code sets `shop`, which UI `hud` doesn't decl",
        ),
    ];
    assert_eq!(told.len(), expected.len(), "{told:#?}");
    for ((code, message), (known, start)) in told.iter().zip(expected) {
        assert!(*code == known && message.starts_with(start), "{message}");
    }
    assert!(told[0].1.ends_with("did you mean `gold`?"));
    assert!(told[4].1.ends_with("did you mean `count`?"));
    assert_eq!(bench.get("gold"), Data::Number(0.0));
    // The item of the other type of key is kept.
    assert_eq!(bench.slots()[0].0, Key::Name("one"));
    bench.set("glod", 1);
    assert_eq!(bench.told(), [], "once");
}

/// A wrong name that code sets each frame allocates only as it's first told of.
#[test]
fn a_fault_each_frame_allocates_nothing() {
    let mut bench = Bench::new(FILE);
    let run = |bench: &mut Bench| {
        bench.set("glod", 1);
        bench.set("gold", "twelve");
        bench.model.tell(&mut bench.warnings);
    };
    run(&mut bench);
    run(&mut bench);
    assert_eq!(counted(|| (0..100).for_each(|_| run(&mut bench))).0, 0);
}

/// A name set before the file that declares it was taken up is no fault.
#[test]
fn a_fault_waits_for_the_file_read_again() {
    let mut bench = Bench::new(FILE);
    bench.set("gems", 1);
    bench.set("gold", "twelve");
    bench.set("lost", 1);
    bench.reload("data { gems: 0; gold: \"\" }");
    let told = bench.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].1.contains("`lost`"));
}

#[test]
fn a_list_is_written_whole() {
    let mut bench = Bench::new(FILE);
    let two = item(2, "two", 3.0);
    assert_eq!(bench.slots(), [item(1, "one", 3.0), two], "the file's");
    bench.write(&[(1, "one", 3), (2, "2", 3)]);
    assert!(!bench.model.stale(), "the same keys");
    let at = bench.at("slots");
    let moved = |bench: &Bench, item, field| bench.model.field_moved(at, item, field) > 0;
    assert!(moved(&bench, 1, 0) && !moved(&bench, 0, 0) && !moved(&bench, 1, 1));
    // What an item leaves out is the first item's of the file, whatever it was before.
    drop({
        let mut list = bench.model.list("slots", &mut bench.warnings);
        list.item(1_u32).set("lit", true).set("count", 9);
        list.item(2_u32);
        list
    });
    let slots = bench.slots();
    assert_eq!(slots[0].2, Data::Number(9.0));
    assert_eq!(slots[0].3, Data::Flag(true));
    assert_eq!(slots[1], item(2, "one", 3.0));
    bench.write(&[(1, "", 0), (2, "", 0)]);
    assert_eq!(bench.slots()[0].3, Data::Flag(false));
    assert!(!bench.model.stale());
}

/// Any change of the keys has the tree built again, and no other does.
#[test]
fn a_list_s_keys_make_the_tree_stale() {
    let mut bench = Bench::new(FILE);
    let lists: [(&[u64], bool); 9] = [
        (&[1, 2], false),
        (&[2, 1], true),
        (&[2, 1], false),
        (&[2, 1, 7], true),
        (&[2, 7], true),
        (&[2], true),
        (&[], true),
        (&[], false),
        (&[7, 2, 1, 5], true),
    ];
    for (keys, stale) in lists {
        let items: Vec<_> = keys.iter().map(|key| (*key, "x", *key as u32)).collect();
        bench.write(&items);
        assert_eq!(bench.model.stale(), stale, "{keys:?}");
        bench.model.built();
        let expected: Vec<_> = (keys.iter())
            .map(|key| item(*key, "x", *key as f64))
            .collect();
        assert_eq!(bench.slots(), expected);
    }
}

/// The second item of a key is dropped with its fields, wherever it is.
#[test]
fn a_key_given_twice_is_dropped() {
    let mut bench = Bench::new(FILE);
    bench.write(&[(1, "a", 1), (1, "b", 2), (2, "c", 3)]);
    assert_eq!(bench.slots(), [item(1, "a", 1.0), item(2, "c", 3.0)]);
    assert!(!bench.model.stale(), "the keys are those it had");
    bench.write(&[(2, "a", 1), (2, "b", 2), (1, "c", 3), (2, "d", 4)]);
    assert_eq!(bench.slots(), [item(2, "a", 1.0), item(1, "c", 3.0)]);
    let told = bench.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, codes::UI_DUPLICATE_KEY);
    assert!(told[0].1.contains("`slots`") && told[0].1.contains("`1`"));
    // A node's name is the same for both.
    let mut list = bench.model.list("slots", &mut bench.warnings);
    list.item(7_u32);
    list.item("7").set("label", "no");
    drop(list);
    assert_eq!(bench.slots(), [item(7, "one", 3.0)]);
}

/// What code set stays by its name. What it didn't is the file's, as it's now.
#[test]
fn a_file_read_again_keeps_what_code_set() {
    let mut bench = Bench::new(FILE);
    bench.set("gold", 12);
    bench.set("over", true);
    let mut list = bench.model.list("slots", &mut bench.warnings);
    list.item(5_u32).set("label", "five").set("count", 5);
    drop(list);
    let set = bench.model.set_at(bench.at("gold"));
    bench.reload(
        r#"data {
            slots: [ { key: 1, count: 4, lit: true, extra: "new", label: 0 } ]
            over: "text now"
            title: "MARKET"
            gold: 3
        }"#,
    );
    assert_eq!(bench.get("gold"), Data::Number(12.0));
    assert_eq!(bench.model.set_at(bench.at("gold")), set);
    assert_eq!(bench.get("title"), Data::Text("MARKET"));
    assert_eq!(bench.get("over"), Data::Text("text now"), "another type");
    let at = bench.at("slots");
    assert_eq!(bench.model.len(at), 1);
    assert_eq!(bench.model.key(at, 0), Key::Number(5));
    let fields: Vec<_> = (0..4).map(|at_| bench.model.field(at, 0, at_)).collect();
    let expected = [
        Data::Number(5.0),
        // Code left it out, so it's the file's, and the file's changed.
        Data::Flag(true),
        Data::Text("new"),
        // It was text.
        Data::Number(0.0),
    ];
    assert_eq!(fields, expected);
    // A list that code never wrote shows the file's items.
    let mut bench = Bench::new(FILE);
    bench.reload("data { slots: [ { key: a }, { key: b }, { key: c } ] }");
    assert_eq!(bench.model.len(0), 3);
}

/// Nothing that isn't there is read: a tree may be a list behind.
#[test]
fn what_s_past_a_list_s_end_reads_as_nothing() {
    let bench = Bench::new(FILE);
    let slots = bench.at("slots");
    assert_eq!(bench.model.field(slots, 9, 0), Data::Number(0.0));
    assert_eq!(bench.model.field(slots, 0, 9), Data::Number(0.0));
    assert_eq!(bench.model.key(slots, 9), Key::Number(0));
    assert_eq!(bench.model.field(0, 0, 0), Data::Number(0.0));
    assert_eq!(bench.model.slot(slots), Data::Number(0.0));
    assert_eq!(bench.model.slot(99), Data::Number(0.0));
    assert_eq!(bench.model.field_moved(99, 0, 0), 0);
}

/// Texts of every length, set over and over, are each what was last set, and their buffer stays
/// within a few times what they take.
#[test]
fn texts_stay_right_and_within_bounds() {
    let mut bench = Bench::new(FILE);
    let letters = ["a", "é", "木", "🜁"];
    let text = |seed: usize| letters[seed % 4].repeat(seed * 7 % 23);
    let mut longest = 0;
    for step in 0..4000 {
        let (title, icon) = (text(step), text(step / 3));
        let labels = [text(step * 5), text(step + 2), text(step / 7)];
        bench.set("title", &title);
        bench.model.set_fmt("icon", format_args!("{icon}"));
        bench.write(&[(1, &labels[0], 0), (2, &labels[1], 0), (3, &labels[2], 0)]);
        let here = [bench.get("title"), bench.get("icon")];
        assert_eq!(here, [Data::Text(&title), Data::Asset(&icon)]);
        let [a, b, c] = &labels;
        assert_eq!(
            bench.slots(),
            [item(1, a, 0.0), item(2, b, 0.0), item(3, c, 0.0)]
        );
        longest = longest.max(bench.model.texts.buffer.len());
    }
    assert!(longest < 4 * LEAST_DEAD, "{longest}");
}

#[test]
fn values_that_change_allocate_nothing() {
    let mut bench = Bench::new(FILE);
    let labels: Vec<String> = (0..9).map(|at| "label".repeat(at)).collect();
    let frame = |bench: &mut Bench, step: usize| {
        bench.set("gold", step);
        bench.set("title", &labels[step % 9]);
        (bench.model).set_fmt("icon", format_args!("ui/{:0>1$}.png", step, step % 40 + 1));
        let mut list = bench.model.list("slots", &mut bench.warnings);
        for key in 0..20_usize {
            let text = format_args!("{key}: {}", step * key);
            let label = &labels[(key + step) % 9];
            let item = list.item(key).set("count", step + key);
            match key % 2 {
                0 => item.set_fmt("label", text),
                _ => item.set("label", label),
            };
        }
    };
    // Each text reaches its longest in the first frames.
    (0..80).for_each(|step| frame(&mut bench, step));
    let (allocations, ()) = counted(|| (80..1080).for_each(|step| frame(&mut bench, step)));
    assert_eq!(allocations, 0);
}
