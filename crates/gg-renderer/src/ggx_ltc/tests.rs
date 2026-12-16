//! [`GGX_LTC`]'s cosines against GGX's lobes, which `GG_UPDATE_REFERENCES=1` fits them to anew.
//!
//! Fitting takes about a minute in a release build (`cargo test --release -p gg-renderer --lib
//! ggx_ltc`). Otherwise the tests check the table's shares of some lobes against the lobes' own.

use std::f64::consts::PI;

use gg_core::math::{DVec3, libm};

use super::GGX_LTC;

/// The table's rows, and its entries a row.
const SIDE: usize = 32;

/// The least alpha the table's lobes take: shading's `LEAST_ROUGHNESS`, squared.
const LEAST_ALPHA: f64 = 0.045 * 0.045;

/// Draws of each of a lobe and a cosine that [`distance`] takes.
const DRAWS: usize = 1024;

/// The cosine to the normal of row `row`: (1 - n.v)'s square root is `row` / 31, kept to 1e-3.
fn n_dot_v_of_row(row: usize) -> f64 {
    let y = row as f64 / (SIDE - 1) as f64;
    (1.0 - y * y).max(1e-3)
}

/// The alpha of entry `column`: its roughness, `column` / 31, squared.
fn alpha_of_column(column: usize) -> f64 {
    let roughness = column as f64 / (SIDE - 1) as f64;
    (roughness * roughness).max(LEAST_ALPHA)
}

/// The `i`th of `count` points of the Hammersley set in the unit square.
fn hammersley(i: usize, count: usize) -> [f64; 2] {
    let reversed = u32::try_from(i).expect("a small index").reverse_bits();
    [
        (i as f64 + 0.5) / count as f64,
        f64::from(reversed) / 4_294_967_296.0,
    ]
}

/// GGX's Smith Λ toward a way at a cosine of `c` to the normal, of alpha squared `alpha2`.
fn smith_lambda(c: f64, alpha2: f64) -> f64 {
    let c2 = (c * c).max(1e-14);
    0.5 * ((1.0 + alpha2 * (1.0 - c2) / c2).sqrt() - 1.0)
}

/// GGX's distribution of normals at a cosine of `c` to the normal, of alpha squared `alpha2`.
fn ggx(c: f64, alpha2: f64) -> f64 {
    let spread = (alpha2 - 1.0) * c * c + 1.0;
    alpha2 / (PI * spread * spread)
}

/// GGX's lobe toward a view, of Fresnel 1: D G2 / (4 n.v) where n.l > 0, over its albedo, so it
/// sums to 1. The normal is +Z, and the view is in the XZ plane toward +X.
struct Lobe {
    view: DVec3,
    alpha: f64,
    alpha2: f64,
    lambda_v: f64,
    albedo: f64,
}

impl Lobe {
    fn new(n_dot_v: f64, alpha: f64) -> Self {
        let view = DVec3::new((1.0 - n_dot_v * n_dot_v).max(0.0).sqrt(), 0.0, n_dot_v);
        let alpha2 = alpha * alpha;
        let mut lobe = Self {
            view,
            alpha,
            alpha2,
            lambda_v: smith_lambda(n_dot_v, alpha2),
            albedo: 1.0,
        };
        // The mean of G2 over G1 at the ways drawn.
        const ALBEDO_DRAWS: usize = 4096;
        let sum: f64 = (0..ALBEDO_DRAWS)
            .filter_map(|i| lobe.draw(hammersley(i, ALBEDO_DRAWS)))
            .map(|l| (1.0 + lobe.lambda_v) / (1.0 + lobe.lambda_v + smith_lambda(l.z, alpha2)))
            .sum();
        lobe.albedo = sum / ALBEDO_DRAWS as f64;
        lobe
    }

    /// Its density toward unit `l`.
    fn density(&self, l: DVec3) -> f64 {
        if l.z <= 0.0 {
            return 0.0;
        }
        let h = (self.view + l).normalize();
        let g2 = 1.0 / (1.0 + self.lambda_v + smith_lambda(l.z, self.alpha2));
        ggx(h.z, self.alpha2) * g2 / (4.0 * self.view.z * self.albedo)
    }

    /// The density of [`Lobe::draw`]'s ways toward unit `l`: G1 D / (4 n.v).
    fn draw_density(&self, l: DVec3) -> f64 {
        if l.z <= 0.0 {
            return 0.0;
        }
        let h = (self.view + l).normalize();
        ggx(h.z, self.alpha2) / ((1.0 + self.lambda_v) * 4.0 * self.view.z)
    }

    /// The view reflected off a normal visible from it, drawn from `u` in the unit square as Heitz
    /// draws them ("Sampling the GGX Distribution of Visible Normals", 2018); `None` below the
    /// horizon.
    fn draw(&self, u: [f64; 2]) -> Option<DVec3> {
        let stretched = DVec3::new(
            self.alpha * self.view.x,
            self.alpha * self.view.y,
            self.view.z,
        )
        .normalize();
        let across = stretched.x * stretched.x + stretched.y * stretched.y;
        let t1 = if across > 0.0 {
            DVec3::new(-stretched.y, stretched.x, 0.0) / across.sqrt()
        } else {
            DVec3::X
        };
        let t2 = stretched.cross(t1);
        let r = u[0].sqrt();
        let (sine, cosine) = libm::sincos(2.0 * PI * u[1]);
        let p1 = r * cosine;
        let s = 0.5 * (1.0 + stretched.z);
        let p2 = (1.0 - s) * (1.0 - p1 * p1).max(0.0).sqrt() + s * r * sine;
        let up = (1.0 - p1 * p1 - p2 * p2).max(0.0).sqrt();
        let normal = t1 * p1 + t2 * p2 + stretched * up;
        let m = DVec3::new(
            self.alpha * normal.x,
            self.alpha * normal.y,
            normal.z.max(0.0),
        )
        .normalize();
        let l = 2.0 * self.view.dot(m) * m - self.view;
        (l.z > 0.0).then_some(l)
    }

    /// The mean way of its light, as an angle from the normal toward -X.
    fn mean_angle(&self) -> f64 {
        let sum: DVec3 = (0..DRAWS)
            .filter_map(|i| self.draw(hammersley(i, DRAWS)))
            .map(|l| l * (self.density(l) / self.draw_density(l)))
            .sum();
        libm::atan2(-sum.x, sum.z)
    }

    /// Its share above the planes of unit normals `planes`, by `count` draws.
    fn share_above(&self, planes: &[DVec3], count: usize) -> f64 {
        let (mut above, mut all) = (0.0, 0.0);
        for i in 0..count {
            if let Some(l) = self.draw(hammersley(i, count)) {
                let weight = self.density(l) / self.draw_density(l);
                all += weight;
                if planes.iter().all(|plane| plane.dot(l) > 0.0) {
                    above += weight;
                }
            }
        }
        above / all
    }
}

/// A clamped cosine whose ways M = [[a, 0, b], [0, 1, 0], [d, 0, e]] takes to a lobe's.
#[derive(Clone, Copy, Debug)]
struct Cosine {
    a: f64,
    b: f64,
    d: f64,
    e: f64,
}

impl Cosine {
    /// From a fit's four numbers: M is a frame turned `fit[3]` radians from the normal toward -X,
    /// times [[fit[0], 0, fit[2]], [0, fit[1], 0], [0, 0, 1]], over its middle entry.
    fn of(fit: [f64; 4]) -> Self {
        let (sine, cosine) = libm::sincos(fit[3]);
        // The frame's Z, (-sin, 0, cos), and its X, (cos, 0, sin), square to it.
        let [m11, m22, m13] = [fit[0], fit[1], fit[2]];
        Self {
            a: cosine * m11 / m22,
            b: (cosine * m13 - sine) / m22,
            d: sine * m11 / m22,
            e: (sine * m13 + cosine) / m22,
        }
    }

    /// The table's cosine at a cosine of `n_dot_v` to the normal and `roughness`, its inverse's
    /// entries linear between the table's, as shading.slang's `ggx_ltc` reads them.
    fn in_table(n_dot_v: f64, roughness: f64) -> Self {
        let y = (1.0 - n_dot_v).clamp(0.0, 1.0).sqrt() * 31.0;
        let x = roughness.clamp(0.0, 1.0) * 31.0;
        let (row, column) = ((y as usize).min(31), (x as usize).min(31));
        let (next_row, next_column) = ((row + 1).min(31), (column + 1).min(31));
        let (down, across) = (y - row as f64, x - column as f64);
        let read = |table: usize| {
            let at =
                |row: usize, column: usize| f64::from(GGX_LTC[1024 * table + 32 * row + column]);
            let low = at(row, column) + (at(row, next_column) - at(row, column)) * across;
            let high =
                at(next_row, column) + (at(next_row, next_column) - at(next_row, column)) * across;
            low + (high - low) * down
        };
        // M's inverse is [[p, 0, q], [0, 1, 0], [r, 0, s]], so M is [[s, 0, -q], [0, 1, 0], [-r, 0,
        // p]] over p s - q r.
        let [p, q, r, s] = [0, 1, 2, 3].map(read);
        let det = p * s - q * r;
        Self {
            a: s / det,
            b: -q / det,
            d: -r / det,
            e: p / det,
        }
    }

    /// Its inverse's entries p, q, r and s, as the table holds them.
    fn inverse(&self) -> [f64; 4] {
        let det = self.a * self.e - self.b * self.d;
        [self.e / det, -self.b / det, -self.d / det, self.a / det]
    }

    /// Its density toward unit `l`, uncut.
    fn density(&self, l: DVec3) -> f64 {
        let det = self.a * self.e - self.b * self.d;
        let o = DVec3::new(
            (self.e * l.x - self.b * l.z) / det,
            l.y,
            (self.a * l.z - self.d * l.x) / det,
        );
        if o.z <= 0.0 {
            return 0.0;
        }
        let length = o.length();
        o.z / (PI * det.abs() * length * length * length * length)
    }

    /// The plane of unit normal `plane` as the clamped cosine sees it: M's transpose turns it.
    fn plane(&self, plane: DVec3) -> DVec3 {
        DVec3::new(
            self.a * plane.x + self.d * plane.z,
            plane.y,
            self.b * plane.x + self.e * plane.z,
        )
        .normalize()
    }

    /// Its share above the horizon.
    fn above_horizon(&self) -> f64 {
        0.5 + 0.5 * self.plane(DVec3::Z).z
    }

    /// Its share above the horizon and the plane of unit normal `shown`, and of `sky` too if given,
    /// of that above the horizon, as shading.slang's `split_sum_light` finds it: the horizon and
    /// `sky` turned apart by [`NUDGE`].
    fn share_above(&self, shown: DVec3, sky: Option<DVec3>) -> f64 {
        let horizon = (self.plane(DVec3::Z) + DVec3::new(NUDGE, 0.0, 0.0)).normalize();
        let shown = self.plane(shown);
        let share = match sky {
            None => cosine_share_of_two(horizon, shown),
            Some(sky) => {
                let sky = (self.plane(sky) + DVec3::new(0.0, NUDGE, 1.3 * NUDGE)).normalize();
                cosine_share_of_three(horizon, shown, sky)
            }
        };
        share / (0.5 + 0.5 * horizon.z)
    }

    /// A way of it: M takes a clamped cosine's way drawn from `u`.
    fn draw(&self, u: [f64; 2]) -> DVec3 {
        let r = u[0].sqrt();
        let (sine, cosine) = libm::sincos(2.0 * PI * u[1]);
        let o = DVec3::new(r * cosine, r * sine, (1.0 - u[0]).max(0.0).sqrt());
        DVec3::new(
            self.a * o.x + self.b * o.z,
            o.y,
            self.d * o.x + self.e * o.z,
        )
        .normalize()
    }
}

/// The angle between the ways unit `q` and `r` lean along the circle of unit `p`, as
/// shading.slang's `lean_between` finds it.
fn lean_between(p: DVec3, q: DVec3, r: DVec3) -> f64 {
    let q_part = q - p * p.dot(q);
    let r_part = r - p * p.dot(r);
    libm::atan2(
        p.dot(q_part.cross(r_part)).abs(),
        q_part.dot(r_part) + 1e-30,
    )
}

/// The arc of the circle of unit `p` that the half-spaces of unit `q`, `r` and `s` leave, as
/// shading.slang's `arc_left` finds it.
fn arc_left(p: DVec3, q: DVec3, r: DVec3, s: DVec3) -> f64 {
    let around = lean_between(p, q, r) + lean_between(p, r, s) + lean_between(p, s, q);
    (PI - 0.5 * around).max(0.0)
}

/// The clamped cosine about +Z's share above the planes +Z, `p1` and `p2`, as shading.slang's
/// `cosine_share` of two finds it.
fn cosine_share_of_two(p1: DVec3, p2: DVec3) -> f64 {
    let z = DVec3::Z;
    let sum = PI - lean_between(z, p1, p2)
        + (PI - lean_between(p1, z, p2)) * p1.z
        + (PI - lean_between(p2, z, p1)) * p2.z;
    (sum / (2.0 * PI)).max(0.0)
}

/// The clamped cosine about +Z's share above the planes +Z, `p1`, `p2` and `p3`, as
/// shading.slang's `cosine_share` of three finds it.
fn cosine_share_of_three(p1: DVec3, p2: DVec3, p3: DVec3) -> f64 {
    let z = DVec3::Z;
    let sum = arc_left(z, p1, p2, p3)
        + arc_left(p1, z, p2, p3) * p1.z
        + arc_left(p2, z, p1, p3) * p2.z
        + arc_left(p3, z, p1, p2) * p3.z;
    (sum / (2.0 * PI)).max(0.0)
}

/// shading.slang's `NUDGE`: how far the planes that could be one with others are turned apart.
const NUDGE: f64 = 1e-3;

/// Nelder and Mead's simplex from `start`, its first corners `steps` away along each axis, for
/// `turns` turns: the least of `objective` found, and where.
fn simplex(
    objective: &dyn Fn([f64; 4]) -> f64,
    start: [f64; 4],
    steps: [f64; 4],
    turns: usize,
) -> ([f64; 4], f64) {
    let mut corners = vec![(start, objective(start))];
    for axis in 0..4 {
        let mut corner = start;
        corner[axis] += steps[axis];
        corners.push((corner, objective(corner)));
    }
    for _ in 0..turns {
        corners.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut middle = [0.0; 4];
        for (corner, _) in &corners[..4] {
            for axis in 0..4 {
                middle[axis] += corner[axis] / 4.0;
            }
        }
        let worst = corners[4];
        let along =
            |t: f64| std::array::from_fn(|axis| middle[axis] + t * (worst.0[axis] - middle[axis]));
        let reflected = along(-1.0);
        let at_reflected = objective(reflected);
        if at_reflected < corners[0].1 {
            let expanded = along(-2.0);
            let at_expanded = objective(expanded);
            corners[4] = if at_expanded < at_reflected {
                (expanded, at_expanded)
            } else {
                (reflected, at_reflected)
            };
        } else if at_reflected < corners[3].1 {
            corners[4] = (reflected, at_reflected);
        } else {
            let contracted = along(if at_reflected < worst.1 { -0.5 } else { 0.5 });
            let at_contracted = objective(contracted);
            if at_contracted < worst.1.min(at_reflected) {
                corners[4] = (contracted, at_contracted);
            } else {
                let best = corners[0].0;
                for corner in &mut corners[1..] {
                    corner.0 = std::array::from_fn(|axis| {
                        best[axis] + 0.5 * (corner.0[axis] - best[axis])
                    });
                    corner.1 = objective(corner.0);
                }
            }
        }
    }
    corners.sort_by(|a, b| a.1.total_cmp(&b.1));
    corners[0]
}

/// The L1 distance between `lobe` and `cosine` cut at the horizon, each summing to 1: [`DRAWS`]
/// draws of each, weighed by the balance heuristic.
fn distance(lobe: &Lobe, cosine: &Cosine) -> f64 {
    let kept = cosine.above_horizon();
    if kept.is_nan() || kept <= 1e-9 {
        return f64::MAX;
    }
    let off = |l: DVec3| {
        let cut = if l.z > 0.0 {
            cosine.density(l) / kept
        } else {
            0.0
        };
        let densities = lobe.draw_density(l) + cosine.density(l);
        if densities > 0.0 {
            (lobe.density(l) - cut).abs() / (DRAWS as f64 * densities)
        } else {
            0.0
        }
    };
    (0..DRAWS)
        .map(|i| {
            let u = hammersley(i, DRAWS);
            lobe.draw(u).map_or(0.0, off) + off(cosine.draw(u))
        })
        .sum()
}

/// The fit of the cosine nearest `lobe`, as [`Cosine::of`] takes it: a simplex from each of
/// `starts` and from guesses about the lobe's mean way, then the best found refined.
fn fit(lobe: &Lobe, starts: &[[f64; 4]]) -> [f64; 4] {
    let alpha = lobe.alpha;
    let objective = |fit: [f64; 4]| {
        if fit[0] > 1e-6 && fit[1] > 1e-6 {
            distance(lobe, &Cosine::of(fit))
        } else {
            f64::MAX
        }
    };
    let mean = lobe.mean_angle();
    let guesses = [0.7, 1.0, 1.5, 2.5].map(|wider| [wider * alpha, wider * alpha, 0.0, mean]);
    let mut best = (guesses[0], f64::MAX);
    for &start in starts.iter().chain(&guesses) {
        let steps = [0.2 * start[0], 0.2 * start[1], 0.2 * alpha.max(0.01), 0.1];
        let found = simplex(&objective, start, steps, 200);
        if found.1 < best.1 {
            best = found;
        }
    }
    for _ in 0..3 {
        let steps = [
            0.05 * best.0[0],
            0.05 * best.0[1],
            0.05 * alpha.max(0.01),
            0.03,
        ];
        let found = simplex(&objective, best.0, steps, 300);
        if found.1 < best.1 {
            best = found;
        }
    }
    best.0
}

/// Fits the table, row by row down each entry: the head-on row first, from the roughest entry to
/// the smoothest, each fit from the last; then each entry's other rows from the row above, a
/// thread an entry.
fn fit_table() -> Vec<Cosine> {
    let mut head_on = vec![[0.0; 4]; SIDE];
    let mut last: Option<[f64; 4]> = None;
    for column in (0..SIDE).rev() {
        let lobe = Lobe::new(n_dot_v_of_row(0), alpha_of_column(column));
        let found = fit(&lobe, last.as_slice());
        head_on[column] = found;
        last = Some(found);
    }
    let columns: Vec<Vec<[f64; 4]>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..SIDE)
            .map(|column| {
                let first = head_on[column];
                scope.spawn(move || {
                    let mut rows = vec![first];
                    for row in 1..SIDE {
                        let lobe = Lobe::new(n_dot_v_of_row(row), alpha_of_column(column));
                        let above = rows[row - 1];
                        rows.push(fit(&lobe, &[above]));
                    }
                    rows
                })
            })
            .collect();
        (threads.into_iter())
            .map(|thread| thread.join().expect("an entry's rows"))
            .collect()
    });
    (0..SIDE * SIDE)
        .map(|i| Cosine::of(columns[i % SIDE][i / SIDE]))
        .collect()
}

/// Writes src/ggx_ltc.rs's table from `cosines`, row by row: each of p, q, r and s of their
/// inverses as [`entry`] writes it, in lines of 99 characters at most, as rustfmt keeps them.
fn write_table(cosines: &[Cosine]) {
    let values: Vec<f64> = (0..4)
        .flat_map(|table| cosines.iter().map(move |cosine| cosine.inverse()[table]))
        .collect();
    let mut text = String::new();
    let mut line = String::from("   ");
    for value in values {
        let entry = format!(" {},", entry(value));
        if line.len() + entry.len() > 99 {
            text.push_str(&line);
            text.push('\n');
            line = String::from("   ");
        }
        line.push_str(&entry);
    }
    text.push_str(&line);
    text.push('\n');
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/ggx_ltc.rs");
    let source = std::fs::read_to_string(path).expect("src/ggx_ltc.rs");
    let start = source.find("= [\n").expect("the table") + 4;
    let end = start + source[start..].find("];").expect("its end");
    let written = format!("{}{text}{}", &source[..start], &source[end..]);
    std::fs::write(path, written).expect("src/ggx_ltc.rs written");
}

/// `value` as text of 10 characters at most: the f32 nearest it to 6 significant digits, or fewer
/// where the text would be longer, written as its shortest exact text. So clippy finds no excess
/// precision, and rustfmt keeps the table's entries side by side.
fn entry(value: f64) -> String {
    for digits in (1..=6).rev() {
        let rounded: f32 = format!("{:.*e}", digits - 1, value)
            .parse()
            .expect("a number");
        let mut text = format!("{rounded}");
        if !text.contains('.') {
            text.push_str(".0");
        }
        if text.len() <= 10 {
            return text;
        }
    }
    String::from("0.0")
}

/// A way `tilt` degrees from +Z, turned `round` degrees about it from +X.
fn leaning(tilt: f64, round: f64) -> DVec3 {
    let (sine, cosine) = libm::sincos(tilt * (PI / 180.0));
    let (round_sine, round_cosine) = libm::sincos(round * (PI / 180.0));
    DVec3::new(sine * round_cosine, sine * round_sine, cosine)
}

/// The table's shares of twelve GGX lobes above an interpolated normal's horizon, and above it and
/// the world's, hold the lobes' own: within 0.065 where the view is at a cosine of 0.1 or more to
/// the normal, and 0.16 nearer grazing, where the cosines fit GGX worst. `GG_UPDATE_REFERENCES=1`
/// fits the table anew.
#[test]
fn the_table_holds_ggx_lobes_shares() {
    if std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1") {
        write_table(&fit_table());
        return;
    }
    // The view's cosine and roughness, then the interpolated normal and the world's up, each as
    // degrees of tilt from the normal and of turn from the view's side.
    let cases: [[f64; 6]; 12] = [
        [0.31, 0.5, 64.0, 0.0, 90.0, 90.0],
        [0.31, 0.5, 64.0, 180.0, 45.0, 0.0],
        [0.26, 0.5, 30.0, 90.0, 120.0, 200.0],
        [0.95, 0.5, 64.0, 90.0, 90.0, 0.0],
        [0.71, 0.5, 30.0, 0.0, 60.0, 180.0],
        [0.61, 0.25, 30.0, 180.0, 90.0, 45.0],
        [0.5, 0.75, 45.0, 135.0, 30.0, 300.0],
        [0.8, 1.0, 60.0, 270.0, 100.0, 90.0],
        [0.2, 0.3, 20.0, 180.0, 80.0, 10.0],
        [0.4, 0.1, 15.0, 0.0, 70.0, 180.0],
        [0.05, 0.5, 40.0, 0.0, 90.0, 0.0],
        [0.08, 0.2, 25.0, 180.0, 60.0, 90.0],
    ];
    let mut missed = Vec::new();
    for [n_dot_v, roughness, tilt, round, up_tilt, up_round] in cases {
        let lobe = Lobe::new(n_dot_v, (roughness * roughness).max(LEAST_ALPHA));
        let cosine = Cosine::in_table(n_dot_v, roughness);
        let interpolated = leaning(tilt, round);
        let up = leaning(up_tilt, up_round);
        let near = if n_dot_v >= 0.1 { 0.065 } else { 0.16 };
        for planes in [vec![interpolated], vec![interpolated, up]] {
            let held = cosine.share_above(planes[0], planes.get(1).copied());
            let own = lobe.share_above(&planes, 1 << 16);
            if (held - own).abs() > near {
                missed.push(format!(
                    "n.v {n_dot_v}, roughness {roughness}, {} planes: {held:.3} held, {own:.3} \
                     the lobe's",
                    planes.len()
                ));
            }
        }
    }
    assert!(missed.is_empty(), "{}", missed.join("; "));
}

/// The shares of the clamped cosine above two and three planes besides +Z hold its integral within
/// 0.005 of a sum over 256 by 512 ways, as shading.slang's `split_sum_light` takes them: the first
/// and last planes turned apart by [`NUDGE`]. Among the planes are the cases where two would be
/// one: a head-on view's horizon on +Z, a level floor's or ceiling's world horizon on the
/// interpolated normal's, and planes a hair apart.
#[test]
fn the_cosines_shares_are_its_integral() {
    let mut seed = 0x9e37_79b9_u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        f64::from(seed) / 4_294_967_296.0
    };
    let mut random = || leaning(180.0 * libm::acos(1.0 - 2.0 * next()) / PI, 360.0 * next());
    let (rows, columns) = (256, 512);
    let summed = |planes: &[DVec3]| {
        let mut sum = 0.0;
        for row in 0..rows {
            let tilt = (row as f64 + 0.5) * PI / rows as f64;
            let (sine, cosine) = libm::sincos(tilt);
            let solid = sine * (PI / rows as f64) * (2.0 * PI / columns as f64);
            for column in 0..columns {
                let round = (column as f64 + 0.5) * 2.0 * PI / columns as f64;
                let (round_sine, round_cosine) = libm::sincos(round);
                let way = DVec3::new(sine * round_cosine, sine * round_sine, cosine);
                if way.z > 0.0 && planes.iter().all(|plane| plane.dot(way) >= 0.0) {
                    sum += way.z * solid / PI;
                }
            }
        }
        sum
    };
    for case in 0..48 {
        let (mut p1, mut p2, mut p3) = (random(), random(), random());
        match case % 8 {
            1 => p1 = DVec3::Z,
            2 => p3 = p2,
            3 => p3 = -p2,
            4 => p2 = (p1 + DVec3::new(0.0, 2e-3, 0.0)).normalize(),
            5 => p3 = (p2 + DVec3::new(0.0, 2e-3, 2e-3)).normalize(),
            6 => (p1, p3) = (DVec3::Z, DVec3::Z),
            _ => {}
        }
        let horizon = (p1 + DVec3::new(NUDGE, 0.0, 0.0)).normalize();
        let sky = (p3 + DVec3::new(0.0, NUDGE, 1.3 * NUDGE)).normalize();
        for (formula, planes) in [
            (cosine_share_of_two(horizon, p2), vec![p1, p2]),
            (cosine_share_of_three(horizon, p2, sky), vec![p1, p2, p3]),
        ] {
            let sum = summed(&planes);
            assert!(
                (formula - sum).abs() < 0.005,
                "case {case}, {} planes: {formula} by the formula, {sum} summed",
                planes.len()
            );
        }
    }
}
