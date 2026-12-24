//! Velvet over a ball and cotton over a chair, by a window.

use gg_engine::math::{DVec3, dvec2, dvec3, libm};

use super::glb::{Material, Model, srgb};
use super::mesh::{Mesh, Opening};
use super::props::{bar, boards, oak_wood};
use super::sculpt::{ball, slab};
use super::window::{paint, shell, skirting};

pub(super) const MODELS: super::views::Models =
    &[("room", room), ("velvet", velvet), ("cotton", cotton)];

/// The ball the velvet lies on, on a box, and where the chair stands under the cotton.
const BALL: DVec3 = dvec3(-0.5, 0.70, -0.15);
const BALL_RADIUS: f64 = 0.24;
const BOX: [f64; 3] = [0.5, 0.46, 0.5];
const CHAIR: DVec3 = dvec3(0.55, 0.0, -0.2);
/// How far the chair is turned from facing +Z, in degrees.
const TURN: f64 = -28.0;

/// A sheet of cloth: `side` + 1 points each way, `step` apart.
struct Sheet {
    side: usize,
    step: f64,
    points: Vec<DVec3>,
    /// The points that stay where they are, as if tucked there.
    held: Vec<bool>,
}

impl Sheet {
    /// Lets the sheet fall onto what `far` gives the distance to, for `ticks` of 1/120 s, by
    /// position-based dynamics: each point falls, then each thread between two is brought back to
    /// its length.
    ///
    /// `soft` is how stiffly it bends, and `grip` the share of a point's way along what it lies on
    /// that it loses, from 0 to 1.
    ///
    /// Only sums, products, quotients and roots, so it falls the same on every machine.
    fn fall(
        &mut self,
        ticks: usize,
        rounds: usize,
        soft: f64,
        grip: f64,
        far: impl Fn(DVec3) -> f64,
    ) {
        const GRAVITY: f64 = 9.81 / (120.0 * 120.0);
        // How far the cloth's middle keeps from what it lies on.
        const THICK: f64 = 0.003;
        // How stiffly it holds its slant: woven cloth gives way there, so it falls into cones.
        const SLANT: f64 = 0.12;
        let across = self.side + 1;
        let mut threads: Vec<(usize, usize, f64, f64)> = Vec::new();
        // Threads each way, then the cloth's slant, then its stiffness over two threads.
        for (i, j, stiff) in [
            (1, 0, 1.0),
            (0, 1, 1.0),
            (1, 1, SLANT),
            (-1, 1, SLANT),
            (2, 0, soft),
            (0, 2, soft),
        ] {
            let long = self.step * f64::from(i * i + j * j).sqrt();
            for y in 0..across as i32 {
                for x in 0..across as i32 {
                    let (u, v) = (x + i, y + j);
                    if (0..across as i32).contains(&u) && v < across as i32 {
                        let at = |x: i32, y: i32| y as usize * across + x as usize;
                        threads.push((at(x, y), at(u, v), long, stiff));
                    }
                }
            }
        }
        let mut before = self.points.clone();
        for _ in 0..ticks {
            for (at, (point, before)) in self.points.iter_mut().zip(&mut before).enumerate() {
                if self.held[at] {
                    continue;
                }
                let moved = (*point - *before) * 0.985;
                *before = *point;
                *point += moved - DVec3::Y * GRAVITY;
            }
            for _ in 0..rounds {
                for &(a, b, long, stiff) in &threads {
                    let between = self.points[b] - self.points[a];
                    let length = between.length();
                    // Cloth doesn't push back as it's pressed together, except against bends.
                    if stiff == soft && length > long {
                        continue;
                    }
                    let free = [a, b].map(|of| f64::from(!self.held[of]));
                    let by = between * (stiff * (length - long) / length);
                    let share = free[0] + free[1];
                    if share > 0.0 {
                        self.points[a] += by * (free[0] / share);
                        self.points[b] -= by * (free[1] / share);
                    }
                }
            }
            for (point, before) in self.points.iter_mut().zip(&mut before) {
                let off = far(*point) - THICK;
                if off < 0.0 {
                    const STEP: f64 = 1e-4;
                    let along = |way: DVec3| far(*point + way * STEP) - far(*point - way * STEP);
                    let out = dvec3(along(DVec3::X), along(DVec3::Y), along(DVec3::Z)).normalize();
                    *point -= out * off;
                    *before = before.lerp(*point, grip);
                }
            }
        }
    }

    /// The point at `u`, `v` of 0 to 1 on a smooth surface through the sheet's points.
    fn at(&self, u: f64, v: f64) -> DVec3 {
        let last = self.side as f64;
        let (x, y) = ((u * last).clamp(0.0, last), (v * last).clamp(0.0, last));
        let (i, j) = (x.floor().min(last - 1.0), y.floor().min(last - 1.0));
        // A uniform cubic B-spline's weights, which bends more smoothly than what it goes through.
        let weights = |t: f64| {
            let (t2, t3) = (t * t, t * t * t);
            [
                (1.0 - 3.0 * t + 3.0 * t2 - t3) / 6.0,
                (4.0 - 6.0 * t2 + 3.0 * t3) / 6.0,
                (1.0 + 3.0 * t + 3.0 * t2 - 3.0 * t3) / 6.0,
                t3 / 6.0,
            ]
        };
        let (across, up) = (weights(x - i), weights(y - j));
        let point = |i: i64, j: i64| {
            // Past an edge, the sheet goes on as it came.
            let side = self.side as i64;
            let on = |i: i64, j: i64| self.points[(j * (side + 1) + i) as usize];
            let (a, b) = (i.clamp(0, side), j.clamp(0, side));
            on(a, b) * 2.0 - on((2 * a - i).clamp(0, side), (2 * b - j).clamp(0, side))
        };
        let mut sum = DVec3::ZERO;
        for (l, up) in up.into_iter().enumerate() {
            for (k, across) in across.into_iter().enumerate() {
                sum += point(i as i64 + k as i64 - 1, j as i64 + l as i64 - 1) * (across * up);
            }
        }
        sum
    }

    /// The sheet with `times` as many threads.
    fn finer(&self, times: usize) -> Self {
        let side = self.side * times;
        let place = |at: usize| at as f64 / side as f64;
        let rows = (0..=side).flat_map(|j| (0..=side).map(move |i| (i, j)));
        let held = |(i, j): (usize, usize)| self.held[j / times * (self.side + 1) + i / times];
        Self {
            side,
            step: self.step / times as f64,
            held: rows.clone().map(held).collect(),
            points: rows.map(|(i, j)| self.at(place(i), place(j))).collect(),
        }
    }

    /// Its mesh, `across` quads each way, with a hem round it. Texture coordinates are meters.
    fn mesh(&self, across: usize, hem: f64) -> Mesh {
        let size = self.step * self.side as f64;
        let mut mesh = Mesh::surface(across, across, |u, v| self.at(u, 1.0 - v));
        for vertex in &mut mesh.vertices {
            vertex.uv *= size;
        }
        let place = |at: usize| at as f64 / across as f64;
        let mut edge: Vec<DVec3> = Vec::new();
        for side in 0..4 {
            edge.extend((0..across).map(|at| match side {
                0 => self.at(place(at), 0.0),
                1 => self.at(1.0, place(at)),
                2 => self.at(1.0 - place(at), 1.0),
                _ => self.at(0.0, 1.0 - place(at)),
            }));
        }
        edge.push(edge[0]);
        mesh.add(Mesh::tube(&edge, |_| hem, 5));
        mesh
    }
}

/// A sheet `size` across at `middle`, turned by `turn` degrees. It's gathered along its X into
/// waves `long` across, by the share `gather` of its width, so that it falls into folds.
fn laid(size: f64, side: usize, middle: DVec3, turn: f64, gather: f64, long: f64) -> Sheet {
    let turn = turn * std::f64::consts::PI / 180.0;
    let (sin, cos) = (libm::sin(turn), libm::cos(turn));
    let step = size / side as f64;
    // As high as keeps the threads' length.
    let kept = 1.0 - gather;
    let high = long / std::f64::consts::TAU * (2.0 * (1.0 - kept * kept)).sqrt();
    let rows = (0..=side).flat_map(|j| (0..=side).map(move |i| (i, j)));
    let points = rows.map(|(i, j)| {
        let (x, z) = (i as f64 * step - size / 2.0, j as f64 * step - size / 2.0);
        // Each wave wanders a little along its way.
        let wander = 0.5 * libm::sin(5.0 * z + 9.0 * x) + 0.4 * libm::sin(8.0 * z - 4.0 * x + 1.0);
        let wave = high * libm::sin(std::f64::consts::TAU * x / long + wander)
            + 0.004 * libm::sin(9.0 * x + 5.0 * z);
        let x = x * kept;
        middle + dvec3(cos * x + sin * z, wave, cos * z - sin * x)
    });
    let points: Vec<DVec3> = points.collect();
    Sheet {
        side,
        step,
        held: vec![false; points.len()],
        points,
    }
}

/// Velvet over the ball, and the box under it, which shows where the velvet doesn't cover it.
fn velvet() -> Model {
    let mut model = Model::default();
    let velvet = Material {
        double_sided: true,
        sheen: Some((dvec3(0.42, 0.05, 0.075), 0.35)),
        ..Material::new("Velvet", [0.115, 0.010, 0.018], 0.85)
    };
    let mut sheet = laid(
        1.25,
        30,
        BALL + DVec3::Y * (BALL_RADIUS + 0.03),
        17.0,
        0.04,
        0.3,
    );
    let under = |at: DVec3| {
        let block = at - dvec3(BALL.x, BOX[1] / 2.0, BALL.z);
        let block = slab(block, BOX.map(|size| size / 2.0 + 0.014), 0.03);
        ball(at, BALL.to_array(), BALL_RADIUS).min(block).min(at.y)
    };
    sheet.fall(120, 16, 0.10, 0.6, under);
    let mut sheet = sheet.finer(2);
    sheet.fall(70, 16, 0.05, 0.6, under);
    model.add(&velvet, sheet.mesh(70, 0.0022));
    let wood = oak_wood();
    let block = Mesh::block(BOX.into(), 0.008, 1).texels(1.2, dvec2(0.1, 0.6));
    model.add(&wood, block.at(BALL.x, 0.0, BALL.z));
    model
}

/// Cotton over the chair, which is a model of its own.
fn cotton() -> Model {
    let mut model = Model::default();
    let cotton = Material {
        double_sided: true,
        normals: Some(("weave", 0.7)),
        sheen: Some((dvec3(0.12, 0.12, 0.115), 0.6)),
        ..Material::new("Cotton", srgb(0xe0d8c6), 0.92)
    };
    let turn = TURN * std::f64::consts::PI / 180.0;
    let (sin, cos) = (libm::sin(turn), libm::cos(turn));
    let chair = |at: DVec3| {
        let at = at - CHAIR;
        let at = dvec3(cos * at.x - sin * at.z, at.y, cos * at.z + sin * at.x);
        // Solid down from the seat, and a slab for the back, so that no fast point passes them.
        let seat = slab(at - dvec3(0.0, 0.38, -0.005), [0.226, 0.119, 0.221], 0.010);
        let back = at - dvec3(0.0, 0.68, -0.236);
        let back = dvec3(
            back.x,
            back.y * 0.98 - back.z * 0.2,
            back.z * 0.98 + back.y * 0.2,
        );
        seat.min(slab(back, [0.224, 0.214, 0.036], 0.024)).min(at.y)
    };
    // Laid over the back a third of its way from one end, and tucked there.
    let middle = CHAIR + dvec3(sin * -0.06, 0.915, cos * -0.06);
    let mut sheet = laid(1.3, 30, middle, TURN + 3.0, 0.14, 0.17);
    let top = CHAIR + dvec3(sin * -0.275, 0.0, cos * -0.275);
    for (held, point) in sheet.held.iter_mut().zip(&mut sheet.points) {
        let off = *point - top;
        let (across, along) = (cos * off.x - sin * off.z, sin * off.x + cos * off.z);
        if along.abs() < 0.024 && across.abs() < 0.215 {
            *held = true;
            point.y = 0.906;
        }
    }
    sheet.fall(130, 16, 0.10, 0.7, chair);
    let mut sheet = sheet.finer(2);
    sheet.fall(80, 16, 0.05, 0.7, chair);
    model.add(
        &cotton,
        sheet.mesh(70, 0.0018).texels(0.02, dvec2(0.0, 0.0)),
    );
    model
}

fn room() -> Model {
    let mut model = Model::default();
    let (left, right, far, near, tall) = (-1.9, 2.4, -1.6, 2.8, 2.8);
    let window = Opening {
        x: -0.25,
        width: 2.3,
        sill: 0.55,
        top: 2.5,
        arched: false,
    };
    let walls = Material {
        normals: Some(("plaster", 0.5)),
        ..paint("Studio wall", 0xb3a792, 0.88)
    };
    model.add(
        &walls,
        shell(
            [left, far],
            [right, near],
            tall,
            [0.2, 0.25, 0.2, 0.2],
            [Some(&[]), Some(&[window]), Some(&[]), Some(&[])],
        ),
    );
    model.add(&oak_wood(), boards([left, far], [right, near], 0.14));
    let middle = (near + far) / 2.0;
    let gaps = Material::new("Gaps", [0.045, 0.032, 0.022], 0.9);
    let under = Mesh::plate(dvec2(right - left + 0.2, near - far + 0.2));
    model.add(&gaps, under.at((left + right) / 2.0, -0.004, middle));
    let gloss = paint("White gloss", 0xdcd8cc, 0.3);
    model.add(
        &gloss,
        skirting(right - left).at((left + right) / 2.0, 0.0, far),
    );
    model.add(
        &gloss,
        skirting(near - far).turned(90.0).at(left, 0.0, middle),
    );
    let high = window.top - window.sill;
    let mut frame = Mesh::default();
    for x in [-1.12, -0.38, 0.38, 1.12] {
        frame.add(bar([0.05, high, 0.06], [x, 0.0, 0.0]));
    }
    for y in [0.0, high * 0.66, high - 0.05] {
        frame.add(bar([2.3, 0.05, 0.06], [0.0, y, 0.0]));
    }
    let at = middle - window.x;
    model.add(&gloss, frame.turned(90.0).at(left - 0.16, window.sill, at));
    // The ground outside, which the sun lights and which lights the ceiling.
    let ground = Material::new("Yard", [0.22, 0.2, 0.17], 0.9);
    model.add(
        &ground,
        Mesh::plate(dvec2(40.0, 40.0)).at(left - 20.3, -0.3, at),
    );
    model
}
