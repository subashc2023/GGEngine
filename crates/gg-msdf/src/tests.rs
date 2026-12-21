use super::*;

/// The sides of every test's cell, in texels, and the distances' reach.
const SIZE: [u32; 2] = [32, 32];
const RANGE: f64 = 8.0;

fn at(x: f64, y: f64) -> DVec2 {
    DVec2::new(x, y)
}

/// The closed contour of straight lines through `points`.
fn polygon(points: &[DVec2]) -> Vec<Curve> {
    let next = points.iter().cycle().skip(1);
    let lines = points.iter().zip(next);
    lines.map(|(&from, &to)| Curve::Line([from, to])).collect()
}

/// The box from `low` to `high`, counterclockwise.
fn rectangle(low: DVec2, high: DVec2) -> Vec<Curve> {
    polygon(&[low, at(high.x, low.y), high, at(low.x, high.y)])
}

/// `contour` the other way around.
fn reversed(contour: &[Curve]) -> Vec<Curve> {
    let curves = contour.iter().rev().map(|curve| match *curve {
        Curve::Line([a, b]) => Curve::Line([b, a]),
        Curve::Quad([a, b, c]) => Curve::Quad([c, b, a]),
        Curve::Cubic([a, b, c, d]) => Curve::Cubic([d, c, b, a]),
    });
    curves.collect()
}

/// Four curves about `middle`, a circle to a thousandth of `radius`.
fn circle(middle: DVec2, radius: f64) -> Vec<Curve> {
    // How far along a quarter's tangents its control points are.
    const REACH: f64 = 0.552_284_75;
    let quarters = [at(1.0, 0.0), at(0.0, 1.0), at(-1.0, 0.0), at(0.0, -1.0)];
    let curves = quarters.map(|from| {
        let to = from.perp();
        let points = [from, from + to * REACH, to + from * REACH, to];
        Curve::Cubic(points.map(|point| middle + point * radius))
    });
    curves.to_vec()
}

/// What the text shader draws of `field` at `scale` pixels a texel, by the channel or channels
/// `read` reads.
fn drawn(field: &[[u8; 4]], scale: f64, read: fn([f64; 4]) -> f64) -> Vec<f32> {
    let [width, height] = SIZE.map(|side| side as usize);
    let texel = |x: usize, y: usize| field[y.min(height - 1) * width + x.min(width - 1)];
    let side = (width as f64 * scale) as usize;
    let pixel = |index: usize| {
        let point = at((index % side) as f64, (index / side) as f64);
        let point = ((point + 0.5) / scale - 0.5).max(DVec2::ZERO);
        let (x, y) = (point.x as usize, point.y as usize);
        let share = point - point.floor();
        let four = [
            texel(x, y),
            texel(x + 1, y),
            texel(x, y + 1),
            texel(x + 1, y + 1),
        ];
        let mixed = [0, 1, 2, 3].map(|channel| {
            let [a, b, c, d] = four.map(|texel| f64::from(texel[channel]) / 255.0);
            let (low, high) = (a + (b - a) * share.x, c + (d - c) * share.x);
            low + (high - low) * share.y
        });
        ((read(mixed) - 0.5) * RANGE * scale + 0.5).clamp(0.0, 1.0) as f32
    };
    (0..side * side).map(pixel).collect()
}

fn by_median([r, g, b, _]: [f64; 4]) -> f64 {
    field::median(r, g, b)
}

fn by_alpha([.., a]: [f64; 4]) -> f64 {
    a
}

fn baked(contours: &[Vec<Curve>]) -> Vec<[u8; 4]> {
    let field = cell(contours, SIZE, RANGE).expect("a plain outline");
    assert_eq!(field.len(), (SIZE[0] * SIZE[1]) as usize);
    field
}

/// How many pixels `scale` to a texel are drawn over half wrong, and how many are covered.
fn wrong(contours: &[Vec<Curve>], scale: f64, read: fn([f64; 4]) -> f64) -> (usize, usize) {
    let size = SIZE.map(|side| (f64::from(side) * scale) as usize);
    let real = truth::coverage(contours, |point| point * scale, size);
    let drawn = drawn(&baked(contours), scale, read);
    assert_eq!(real.len(), drawn.len(), "coverage for every pixel");
    let wrong = real
        .iter()
        .zip(&drawn)
        .filter(|(a, b)| (*a - *b).abs() > 0.5);
    (
        wrong.count(),
        real.iter().filter(|real| **real > 0.0).count(),
    )
}

/// The truth covers shapes' areas, by the nonzero rule.
#[test]
fn the_truth_covers_shapes_areas() {
    let size = SIZE.map(|side| side as usize);
    let area = |contours: &[Vec<Curve>]| -> f32 {
        truth::coverage(contours, |point| point, size).iter().sum()
    };
    let near = |got: f32, want: f64| {
        let off = (f64::from(got) - want).abs();
        assert!(off < want * 5e-4, "{got} against {want}");
    };
    let square = rectangle(at(4.25, 5.5), at(20.75, 22.0));
    near(area(std::slice::from_ref(&square)), 16.5 * 16.5);
    near(
        area(&[polygon(&[at(4.0, 4.0), at(28.0, 4.0), at(9.0, 28.0)])]),
        288.0,
    );
    let ring = circle(at(16.0, 16.0), 10.0);
    let disk = std::f64::consts::PI * 100.0;
    near(area(std::slice::from_ref(&ring)), disk);
    // A parabola's arch is two thirds of the box about it.
    let (left, right) = (at(4.0, 8.0), at(28.0, 8.0));
    let arch = vec![
        Curve::Line([left, right]),
        Curve::Quad([right, at(16.0, 28.0), left]),
    ];
    near(area(&[arch]), 24.0 * 10.0 * 2.0 / 3.0);
    // A hole goes the other way around. One going the same way is filled, and so is an overlap.
    let hole = rectangle(at(12.0, 12.0), at(20.0, 20.0));
    near(area(&[ring.clone(), reversed(&hole)]), disk - 64.0);
    near(area(&[ring, hole]), disk);
    let beside = rectangle(at(12.75, 5.5), at(28.75, 22.0));
    near(area(&[square, beside]), 24.5 * 16.5);
}

/// Every shape a font's outlines are made of draws as it covers, small and large, whichever way
/// its contours go.
#[test]
fn fields_draw_shapes_as_they_cover() {
    let star: Vec<DVec2> = [
        (16.0, 28.0),
        (9.0, 5.0),
        (27.5, 19.5),
        (4.5, 19.5),
        (23.0, 5.0),
    ]
    .map(|(x, y)| at(x, y))
    .to_vec();
    let (left, right) = (at(5.0, 9.0), at(27.0, 12.0));
    let shapes: [(&str, Vec<Vec<Curve>>); 12] = [
        ("a box", vec![rectangle(at(5.3, 6.1), at(26.2, 21.7))]),
        (
            "a spike",
            vec![polygon(&[at(5.0, 5.0), at(27.0, 14.0), at(5.0, 16.0)])],
        ),
        ("a star through itself", vec![polygon(&star)]),
        ("a disk", vec![circle(at(16.0, 15.0), 10.5)]),
        (
            "a ring",
            vec![
                circle(at(16.0, 16.0), 11.0),
                reversed(&circle(at(16.0, 16.0), 10.0)),
            ],
        ),
        (
            "a leaf of two curves",
            vec![vec![
                Curve::Quad([left, at(20.0, 1.0), right]),
                Curve::Cubic([right, at(24.0, 30.0), at(8.0, 26.0), left]),
            ]],
        ),
        (
            "a drop of one corner",
            vec![vec![Curve::Cubic([
                left,
                at(60.0, -14.0),
                at(20.0, 56.0),
                left,
            ])]],
        ),
        (
            "a bar half a texel thick",
            vec![rectangle(at(5.0, 15.3), at(27.0, 15.8))],
        ),
        (
            "boxes across each other",
            vec![
                rectangle(at(5.0, 12.5), at(27.0, 18.0)),
                rectangle(at(13.0, 5.0), at(18.5, 27.0)),
            ],
        ),
        (
            "boxes side by side",
            vec![
                rectangle(at(5.0, 8.0), at(16.0, 20.0)),
                rectangle(at(16.0, 8.0), at(27.0, 24.0)),
            ],
        ),
        (
            "a disk drawn twice, and one within it",
            vec![
                circle(at(16.0, 16.0), 10.0),
                circle(at(16.0, 16.0), 10.0),
                circle(at(16.0, 16.0), 5.0),
            ],
        ),
        (
            "a box whose corner is a hook",
            vec![polygon(&[
                at(6.0, 6.0),
                at(26.0, 6.0),
                at(26.0, 25.0),
                at(26.01, 25.0),
                at(6.0, 25.004),
            ])],
        ),
    ];
    for (name, shape) in shapes {
        let back: Vec<_> = shape.iter().map(|contour| reversed(contour)).collect();
        for contours in [shape, back] {
            for scale in [0.25, 0.5, 1.0, 2.5, 8.0] {
                let (wrong, covered) = wrong(&contours, scale, by_median);
                assert!(
                    covered > 0 && wrong * 100 <= covered,
                    "{name} at {scale} pixels a texel: {wrong} of {covered} drawn wrong"
                );
            }
        }
    }
}

/// Corners stay sharp far above a field's size, where the distance alone rounds them off.
#[test]
fn corners_stay_sharp_where_the_distance_rounds_them() {
    let corners = [at(6.3, 5.2), at(25.6, 9.7), at(16.4, 26.1)];
    let triangle = [polygon(&corners)];
    let (sharp, _) = wrong(&triangle, 16.0, by_median);
    let (round, _) = wrong(&triangle, 16.0, by_alpha);
    assert!(round > 100 && sharp * 20 < round, "{sharp} against {round}");
}

/// Contours that overlap have the field of their union, and its corners: no seam where one goes
/// through the other.
#[test]
fn overlapping_contours_have_their_unions_field() {
    let across = rectangle(at(5.0, 12.5), at(27.0, 18.0));
    let up = rectangle(at(13.0, 5.0), at(18.5, 27.0));
    let cross = polygon(&[
        at(5.0, 12.5),
        at(13.0, 12.5),
        at(13.0, 5.0),
        at(18.5, 5.0),
        at(18.5, 12.5),
        at(27.0, 12.5),
        at(27.0, 18.0),
        at(18.5, 18.0),
        at(18.5, 27.0),
        at(13.0, 27.0),
        at(13.0, 18.0),
        at(5.0, 18.0),
    ]);
    let median = |[r, g, b, a]: [u8; 4]| [r.min(g).max(r.max(g).min(b)), a];
    let field = |contours: &[Vec<Curve>]| -> Vec<[u8; 2]> {
        baked(contours).into_iter().map(median).collect()
    };
    let united = field(&[cross]);
    assert!(united == field(&[across.clone(), up.clone()]));
    assert!(united == field(&[up, across]));
}

/// Alpha is the true distance to the outline, above half inside, out to the range's ends.
#[test]
fn alpha_is_the_true_distance() {
    let (middle, radius) = (at(16.2, 15.7), 8.0);
    let field = baked(&[circle(middle, radius)]);
    for (index, texel) in field.iter().enumerate() {
        let (x, y) = (index % SIZE[0] as usize, index / SIZE[0] as usize);
        let distance = radius - (at(x as f64, y as f64) + 0.5).distance(middle);
        let want = (distance / RANGE + 0.5).clamp(0.0, 1.0) * 255.0;
        // A step of rounding, and the circle's own thousandth.
        let off = (f64::from(texel[3]) - want).abs();
        assert!(off < 1.0, "{off} at {x}, {y}");
    }
}

/// Contours of nothing, or of no area, leave a cell outside.
#[test]
fn contours_of_no_area_draw_nothing() {
    let point = vec![Curve::Line([at(9.0, 9.0); 2])];
    let there_and_back = polygon(&[at(6.0, 6.0), at(26.0, 20.0)]);
    for contours in [vec![], vec![vec![]], vec![point], vec![there_and_back]] {
        let field = baked(&contours);
        assert!(field.iter().all(|texel| *texel == [0; 4]), "{contours:?}");
    }
}

/// A crafted outline is refused in a moment, whatever makes it long: lines that cross each other at
/// every point, curves without number, or pieces that each go over a vast cell. One that crosses
/// itself as often as a busy font's bakes.
#[test]
fn a_crafted_outline_is_refused_in_time() {
    // Up and down `count` times, then left and right, in an ordinary cell.
    let lattice = |count: usize| -> Vec<Vec<Curve>> {
        let at = |step: usize| 5.0 + 45.0 * (step as f64 / count as f64);
        let end = |step: usize| if step.is_multiple_of(2) { 5.0 } else { 50.0 };
        let up = (0..count).map(|step| DVec2::new(at(step), end(step)));
        let across = (0..count).map(|step| DVec2::new(end(step), at(step)));
        let points: Vec<DVec2> = up.chain(across).collect();
        let next = points.iter().cycle().skip(1);
        let lines = points.iter().zip(next);
        vec![lines.map(|(&from, &to)| Curve::Line([from, to])).collect()]
    };
    let start = std::time::Instant::now();
    assert!(cell(&lattice(24), [56, 56], RANGE).is_some());
    for count in [2_000, 30_000] {
        assert_eq!(cell(&lattice(count), [56, 56], RANGE), None, "{count}");
    }
    let [low, high] = [5.0, 8_000.0].map(DVec2::splat);
    let bends = Curve::Cubic([
        low,
        DVec2::new(8_000.0, 5.0),
        DVec2::new(5.0, 8_000.0),
        high,
    ]);
    let back = Curve::Line([high, low]);
    assert_eq!(cell(&vec![vec![bends, back]; 5_000], [64, 64], RANGE), None);
    let spans = vec![vec![Curve::Line([low, high]), back]; 60_000];
    assert_eq!(cell(&spans, [1_024, 8_192], RANGE), None);
    let took = start.elapsed();
    assert!(took.as_secs() < 30, "{took:?}");
}

/// Cells with no 2x2 patches, 0 or 1 texel wide or high, bake without underflow and collapse each
/// texel's channels to its median.
#[test]
fn cells_without_patches_bake_cleanly() {
    let square = [rectangle(at(0.25, 0.25), at(3.75, 3.75))];
    for size in [[0, 0], [0, 4], [4, 0], [1, 0], [0, 1]] {
        assert_eq!(cell(&square, size, RANGE), Some(Vec::new()), "{size:?}");
    }
    for size in [[1, 1], [1, 4], [4, 1]] {
        let field = cell(&square, size, RANGE).expect("a cell");
        assert_eq!(field.len(), (size[0] * size[1]) as usize, "{size:?}");
        assert!(
            field.iter().all(|&[r, g, b, _]| r == g && g == b),
            "{size:?}: {field:?}"
        );
    }

    let mut empty: [[u8; 4]; 0] = [];
    for size in [[0, 0], [0, 4], [4, 0]] {
        correct::correct(&mut empty, size, RANGE, &[], &[]);
    }
    for size in [[1, 1], [1, 4], [4, 1]] {
        let count = size[0] * size[1];
        let mut texels = vec![[10, 200, 90, 255]; count];
        let inside = vec![true; count * correct::CHECKS * correct::CHECKS];
        correct::correct(&mut texels, size, RANGE, &[], &inside);
        assert_eq!(texels, vec![[90, 90, 90, 255]; count], "{size:?}");
    }
}
