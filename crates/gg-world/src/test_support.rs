//! What tests share, the world's and the engine's.
//!
//! - The codes of logged events, and their bytes.
//! - The lock that keeps core-hungry tests from running beside clock-paced ones.
//! - Model draws.
//! - Transforms along x.
//! - A world whose rows' room a load from another run refuses.
//! - A test's temporary directory.

use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use gg_core::math::{DVec3, Vec2, Vec3, Vec4};
use gg_renderer::{
    AlphaMode, Material, Materials, MeshDraw, Meshes, ModelMesh, ModelVertex, Shaders,
};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{self, Layer};

use crate::Transform;

/// Keeps core-hungry tests from running beside clock-paced ones.
///
/// Clock-paced tests (peers, a server and its clients, a link) tolerate a busy machine only so far.
/// [`real_time`] holds the lock shared, and [`alone`] holds it exclusive. It guards no data, so a
/// panic while holding it leaves it usable.
static REAL_TIME: RwLock<()> = RwLock::new(());

/// Held for a whole test of peers, a server and its clients, or a link.
///
/// These tests run beside each other and the rest, never beside [`alone`]. Take it once, at the
/// start. A second take, while another test waits for [`alone`], may wait for good.
pub fn real_time() -> RwLockReadGuard<'static, ()> {
    REAL_TIME.read().unwrap_or_else(PoisonError::into_inner)
}

/// Held for a whole test that loads cores for seconds, like a 3D world's physics and animation in
/// a debug build.
///
/// Such a test runs beside no [`real_time`] test, because on a runner of few cores it would starve
/// their threads.
pub fn alone() -> RwLockWriteGuard<'static, ()> {
    REAL_TIME.write().unwrap_or_else(PoisonError::into_inner)
}

/// Sends the code of each event that reaches it.
pub struct Codes(pub Sender<String>);

impl<S: Subscriber> Layer<S> for Codes {
    fn on_event(&self, event: &Event<'_>, _: layer::Context<'_, S>) {
        let mut code = Code::default();
        event.record(&mut code);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test may have ended, and then nothing reads the code"
        )]
        let _ = self.0.send(code.0);
    }
}

/// An event's `code` field, empty if it has none.
#[derive(Default)]
struct Code(String);

impl Visit for Code {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "code" {
            value.clone_into(&mut self.0);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn fmt::Debug) {}
}

/// Sends the bytes of each event that reaches it: its fields' and its message's, as its log line
/// writes them.
struct Bytes(Sender<usize>);

impl<S: Subscriber> Layer<S> for Bytes {
    fn on_event(&self, event: &Event<'_>, _: layer::Context<'_, S>) {
        let mut bytes = Counted(0);
        event.record(&mut bytes);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the test may have ended, and then nothing reads the bytes"
        )]
        let _ = self.0.send(bytes.0);
    }
}

/// The bytes of an event's fields and message.
struct Counted(usize);

impl Visit for Counted {
    fn record_str(&mut self, _: &Field, value: &str) {
        self.0 += value.len();
    }

    fn record_debug(&mut self, _: &Field, value: &dyn fmt::Debug) {
        self.0 += format!("{value:?}").len();
    }
}

/// The codes of events logged on a thread while it's held, and their bytes, from [`logged`].
///
/// The receivers come first, so the guards drop after them. The guard set later drops first.
pub struct Logged {
    pub codes: std::sync::mpsc::Receiver<String>,
    /// Each event's bytes, as `Bytes` counts them.
    pub bytes: std::sync::mpsc::Receiver<usize>,
    _codes: tracing::subscriber::DefaultGuard,
    _other: tracing::subscriber::DefaultGuard,
}

/// Sends the code and bytes of each event logged on this thread to the returned [`Logged`] while
/// it's held.
///
/// Other tests' logs from their threads don't reach it. Two dispatchers stay registered, so
/// tracing-core combines every live dispatcher's interest in a callsite that another thread
/// registers first. With one dispatcher, tracing-core would ask only that thread's dispatcher. That
/// dispatcher has no interest, so the callsite would stay off for good (tracing-core 0.1.36's
/// `has_just_one`).
pub fn logged() -> Logged {
    logged_with(tracing_subscriber::layer::Identity::new())
}

/// [`logged`], with `layer` given each event too.
pub fn logged_with(layer: impl Layer<Registry> + Send + Sync + 'static) -> Logged {
    use tracing_subscriber::layer::SubscriberExt;

    let other = tracing::subscriber::set_default(tracing_subscriber::registry());
    let (sender, codes) = std::sync::mpsc::channel();
    let (counter, bytes) = std::sync::mpsc::channel();
    let subscriber = (tracing_subscriber::registry())
        .with(layer)
        .with(Codes(sender))
        .with(Bytes(counter));
    let set = tracing::subscriber::set_default(subscriber);
    Logged {
        codes,
        bytes,
        _codes: set,
        _other: other,
    }
}

/// An untinted draw of a model's triangle, with a material of alpha mode `alpha`.
///
/// It draws through `shaders`' model shader for that material.
pub fn model_draw(shaders: &mut Shaders, alpha: AlphaMode) -> MeshDraw {
    let corner = ModelVertex {
        position: Vec3::ZERO,
        uv: Vec2::ZERO,
        color: Vec4::ONE,
        normal: Vec3::Z,
        tangent: Vec4::X,
    };
    let packed = ModelMesh::pack("triangle", &[corner; 3], vec![0, 1, 2], Vec::new());
    let mesh = (Meshes::default()).add_model("triangle", &packed.expect("a mesh"));
    let mut materials = Materials::default();
    let material = materials.add(&Material {
        alpha,
        ..Material::default()
    });
    MeshDraw::with_material(mesh.expect("a mesh"), material, &materials, shaders)
}

/// A transform at `x` along the x axis.
pub fn at(x: f32) -> Transform {
    Transform {
        translation: DVec3::new(f64::from(x), 0.0, 0.0),
        ..Transform::IDENTITY
    }
}

/// A component that takes 512 KiB in place.
#[derive(Clone, crate::Component)]
#[doc(hidden)]
pub struct Huge {
    data: [u64; 1 << 16],
}

/// A world's text of 3,000 rows of [`Huge`], whose values aren't values.
///
/// A load of a world from another run refuses it before it reads a row, because the rows' room
/// takes more than its 4 GiB (`snapshot.too_large`). An unbounded load refuses the first row's
/// values (`snapshot.syntax`).
pub fn huge_rows() -> String {
    use std::fmt::Write as _;

    let rows = 3000;
    let mut text = format!("stream 0000000000000001\nslots {rows}\nfree\nvacant\ntable Huge\n");
    for row in 0..rows {
        writeln!(text, "row {row} {:016x} x", row + 1).expect("a string takes any text");
    }
    text
}

/// A test's temporary directory: emptied, not made, removed as the test ends, failed or not.
///
/// It's this one's alone, so tests that run at once may give one name.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let (process, made) = (std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(format!("gg-{name}-{process}-{made}"));
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a leftover directory is only clutter, and the test makes it again"
        )]
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a leftover temporary directory is only clutter"
        )]
        let _ = fs::remove_dir_all(&self.0);
    }
}
