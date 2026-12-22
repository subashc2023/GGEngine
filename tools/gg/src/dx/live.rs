//! Native patch loading on hosts without Vulkan. The game test lives in `tests/hotpatch.rs`.

use super::*;

const PROBE: &str = r#"
use std::io::{self, Write};
use subsecond::HotFn;

fn tick(x: u64) -> u64 {
    x + 1
}

fn main() {
    println!("{}", subsecond::aslr_reference());
    let mut x = 0;
    let mut step = HotFn::current(tick);
    loop {
        x = step.call((x,));
        println!("{x}");
        io::stdout().flush().unwrap();
        let mut line = String::new();
        if io::stdin().read_line(&mut line).unwrap() == 0 {
            break;
        }
        let table = serde_json::from_str(&line).unwrap();
        // SAFETY: the test alone writes this pipe. It patches this executable at its reported
        // address, changing only a number in tick, between calls on this one thread.
        unsafe { subsecond::apply_patch(table) }.unwrap();
    }
}
"#;

struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Two saves must move the same value by the new amount each time. A successful link alone
/// wouldn't catch a missing jump table entry or a broken Windows thunk.
#[test]
#[ignore = "builds and patches a native executable, needs dx outside macOS"]
fn native_patches_change_a_running_function() {
    let root = env::temp_dir().join(format!("gg-native-{}", std::process::id()));
    fs::create_dir(&root).expect("a new folder");
    let _clean = Project(root.clone());
    let workspace = include_str!("../../../../Cargo.toml")
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let deps = &workspace["workspace"]["dependencies"];
    let mut manifest = r#"[package]
name = "gg-native-probe"
version = "0.1.0"
edition = "2024"

[dependencies]
"#
    .parse::<toml_edit::DocumentMut>()
    .unwrap();
    for name in ["subsecond", "serde_json"] {
        manifest["dependencies"][name] = deps[name].clone();
    }
    fs::write(root.join("Cargo.toml"), manifest.to_string()).unwrap();
    fs::write(
        root.join("Cargo.lock"),
        include_bytes!("../../../../Cargo.lock"),
    )
    .unwrap();
    fs::create_dir(root.join("src")).unwrap();
    let source = root.join("src/main.rs");
    fs::write(&source, PROBE).unwrap();
    let package = build::package("gg-native-probe", Some(&root)).unwrap();
    if !own_patches() {
        check(package.subsecond.as_deref().unwrap()).unwrap();
    }
    let dx = Dx::new(&package);
    if own_patches() {
        dx.build().expect("first patchable build");
    }
    let fat = dx.build().expect("patchable build, even with no edits");
    let mut child = Command::new(&fat.exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the patchable executable starts");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut number = || {
        lines
            .next()
            .expect("probe answered")
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let reference = number();
    assert_ne!(reference, 0, "the build exports main");
    assert_eq!(number(), 1);
    for (step, expected) in [(3, 4), (7, 11)] {
        fs::write(&source, PROBE.replace("x + 1", &format!("x + {step}"))).unwrap();
        let table = dx.hotpatch(&fat, reference, None).expect("patch linked");
        writeln!(child.stdin.as_mut().unwrap(), "{table}").unwrap();
        assert_eq!(number(), expected);
    }
    assert!(child.wait().unwrap().success());
}
