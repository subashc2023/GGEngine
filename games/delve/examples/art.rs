//! Writes delve's art: the tile, hero, enemy, boss and item sheets, the HUD's icons, the sound
//! effects and the dungeon music.
//!
//! Run it with `cargo run -p delve --example art`. It writes into the crate's `textures/`,
//! `sounds/` and `music/`. Its output is the same bytes on every run and platform: pixels come from
//! integer work and a fixed-seed PRNG, and sound from plain arithmetic, with no `sin` or `exp`.
//!
//! Sheets pack cells edge to edge from the top left, counted row by row. Each sheet's function
//! says what its cells hold.

use std::fs;
use std::io;
use std::path::Path;

fn main() -> io::Result<()> {
    let items = items();
    write("textures/tiles.png", &sheet(8, 4, &tiles()).png())?;
    write("textures/hero.png", &sheet(6, 4, &hero_cells()).png())?;
    write("textures/enemies.png", &sheet(4, 6, &enemy_cells()).png())?;
    write("textures/boss.png", &sheet(4, 2, &boss_cells()).png())?;
    write("textures/items.png", &sheet(8, 2, &items).png())?;
    let hud = [
        ("heart_full", 0),
        ("heart_half", 1),
        ("heart_empty", 2),
        ("key", 3),
        ("coin", 4),
        ("boss_key", 6),
    ];
    for (name, cell) in hud {
        write(&format!("textures/hud/{name}.png"), &items[cell].png())?;
    }
    let sounds: [(&str, Synth); 13] = [
        ("swing", swing),
        ("hit", hit),
        ("hurt", hurt),
        ("die", die),
        ("coin", coin),
        ("key", key),
        ("heart", heart),
        ("door", door_sound),
        ("unlock", unlock),
        ("stairs", stairs),
        ("shoot", shoot),
        ("slam", slam),
        ("chest", chest),
    ];
    for (name, make) in sounds {
        write(&format!("sounds/{name}.wav"), &wav(&finish(make(), PEAK)))?;
    }
    write("music/dungeon.wav", &wav(&music()))
}

/// Makes a sound's samples, before [`finish`] scales them.
type Synth = fn() -> Vec<f64>;

/// Writes `bytes` to `path`, relative to this crate's directory.
fn write(path: &str, bytes: &[u8]) -> io::Result<()> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

// Files.

/// Encodes RGBA8 pixels as a PNG: colour type 6, no filters, zlib with stored blocks.
fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks(width as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    // 0x78 0x01: deflate with a 32 KiB window, and a header check that divides by 31.
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xFFFF).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// CRC-32 with the reflected polynomial 0xEDB88320, as PNG's chunks use.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// Encodes 16-bit PCM mono at [`RATE`] as a WAV.
fn wav(samples: &[i16]) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&(RATE as u32 * 2).to_le_bytes()); // bytes a second
    out.extend_from_slice(&2u16.to_le_bytes()); // bytes a frame
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// SplitMix64: the only source of randomness, seeded per use so each asset is reproducible alone.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A number in `-1.0..1.0`, exact on every platform: 53 random bits over 2^52.
    fn signed(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

// Images.

type Rgba = [u8; 4];

const CLEAR: Rgba = [0; 4];

/// The palette. `.` in a template means transparent; `x` and `X` are partly transparent shadow.
fn pal(c: char) -> Rgba {
    match c {
        'K' => [22, 18, 30, 255], // outline
        'k' => [10, 8, 16, 255],  // void
        'd' => [50, 50, 66, 255], // cool stone, for walls and iron
        's' => [78, 80, 102, 255],
        'g' => [110, 114, 136, 255],
        'l' => [152, 156, 174, 255],
        'w' => [204, 206, 216, 255],
        'W' => [252, 250, 242, 255],
        'i' => [70, 60, 62, 255], // warm stone, for floors
        'H' => [102, 90, 88, 255],
        'h' => [126, 114, 108, 255],
        'j' => [158, 146, 134, 255],
        'b' => [68, 40, 30, 255], // wood and leather
        'n' => [112, 68, 42, 255],
        'o' => [160, 104, 60, 255],
        't' => [212, 160, 104, 255],
        'G' => [30, 82, 52, 255], // greens
        'e' => [58, 142, 66, 255],
        'E' => [138, 208, 92, 255],
        'B' => [32, 44, 110, 255], // blues
        'u' => [54, 96, 186, 255],
        'c' => [106, 162, 234, 255],
        'C' => [184, 226, 246, 255],
        'P' => [66, 34, 98, 255], // purples
        'p' => [128, 68, 182, 255],
        'v' => [190, 134, 246, 255],
        'V' => [238, 210, 255, 255],
        'R' => [112, 24, 36, 255], // reds and fire
        'r' => [200, 46, 54, 255],
        'q' => [246, 124, 106, 255],
        'a' => [242, 134, 42, 255],
        'Y' => [160, 102, 26, 255], // gold
        'y' => [236, 184, 46, 255],
        'Z' => [255, 238, 146, 255],
        'f' => [190, 122, 90, 255], // skin
        'F' => [240, 180, 138, 255],
        'x' => [12, 8, 20, 130],
        'X' => [12, 8, 20, 64],
        _ => panic!("no palette colour {c:?}"),
    }
}

#[derive(Clone)]
struct Img {
    w: i32,
    h: i32,
    px: Vec<Rgba>,
}

impl Img {
    fn new(w: i32, h: i32) -> Self {
        Self {
            w,
            h,
            px: vec![CLEAR; (w * h) as usize],
        }
    }

    fn inside(&self, x: i32, y: i32) -> bool {
        (0..self.w).contains(&x) && (0..self.h).contains(&y)
    }

    /// The pixel at `(x, y)`, or transparent outside the image.
    fn get(&self, x: i32, y: i32) -> Rgba {
        if self.inside(x, y) {
            self.px[(y * self.w + x) as usize]
        } else {
            CLEAR
        }
    }

    /// Sets the pixel at `(x, y)`; outside the image it does nothing.
    fn set(&mut self, x: i32, y: i32, c: Rgba) {
        if self.inside(x, y) {
            self.px[(y * self.w + x) as usize] = c;
        }
    }

    fn put(&mut self, x: i32, y: i32, c: char) {
        self.set(x, y, pal(c));
    }

    fn opaque(&self, x: i32, y: i32) -> bool {
        self.get(x, y)[3] == 255
    }

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: char) {
        for j in y..y + h {
            for i in x..x + w {
                self.put(i, j, c);
            }
        }
    }

    /// Draws an ASCII template with its top left at `(x, y)`; `.` leaves a pixel as it was.
    fn draw(&mut self, x: i32, y: i32, rows: &[&str]) {
        for (j, row) in rows.iter().enumerate() {
            for (i, c) in row.chars().enumerate() {
                if c != '.' {
                    self.put(x + i as i32, y + j as i32, c);
                }
            }
        }
    }

    /// Draws a one-pixel line, Bresenham's way.
    fn line(&mut self, (x0, y0): (i32, i32), (x1, y1): (i32, i32), c: char) {
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (sx, sy) = ((x1 - x0).signum(), (y1 - y0).signum());
        let (mut x, mut y, mut err) = (x0, y0, dx + dy);
        loop {
            self.put(x, y, c);
            if x == x1 && y == y1 {
                return;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// Paints `c` on each transparent pixel beside an opaque one, so a sprite reads on any floor.
    fn outline(&mut self, c: char) {
        let src = self.clone();
        for y in 0..self.h {
            for x in 0..self.w {
                let near = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .any(|&(dx, dy)| src.opaque(x + dx, y + dy));
                if src.get(x, y)[3] == 0 && near {
                    self.put(x, y, c);
                }
            }
        }
    }

    fn flipped(&self) -> Img {
        let mut out = Img::new(self.w, self.h);
        for y in 0..self.h {
            for x in 0..self.w {
                out.set(self.w - 1 - x, y, self.get(x, y));
            }
        }
        out
    }

    /// Copies `src`'s visible pixels with its top left at `(x, y)`.
    fn stamp(&mut self, src: &Img, x: i32, y: i32) {
        for j in 0..src.h {
            for i in 0..src.w {
                let c = src.get(i, j);
                if c[3] > 0 {
                    self.set(x + i, y + j, c);
                }
            }
        }
    }

    fn map(&self, f: impl Fn(Rgba) -> Rgba) -> Img {
        Img {
            w: self.w,
            h: self.h,
            px: self.px.iter().map(|&c| f(c)).collect(),
        }
    }

    /// Moves the pixel's colour `amount` 256ths of the way to `to`, keeping its alpha.
    fn tint(&mut self, x: i32, y: i32, to: Rgba, amount: i32) {
        let mut c = self.get(x, y);
        for k in 0..3 {
            let (from, to) = (i32::from(c[k]), i32::from(to[k]));
            c[k] = (from + (to - from) * amount / 256) as u8;
        }
        self.set(x, y, c);
    }

    fn png(&self) -> Vec<u8> {
        let bytes: Vec<u8> = self.px.iter().flatten().copied().collect();
        png(self.w as u32, self.h as u32, &bytes)
    }
}

/// Packs equal cells into a sheet `cols` wide and `rows` high; cells left over stay transparent.
fn sheet(cols: i32, rows: i32, cells: &[Img]) -> Img {
    let (w, h) = (cells[0].w, cells[0].h);
    let mut out = Img::new(cols * w, rows * h);
    for (n, cell) in cells.iter().enumerate() {
        let n = n as i32;
        out.stamp(cell, n % cols * w, n / cols * h);
    }
    out
}

/// Fills an ellipse lit from the top left, in `shades`: dark, base, light and highlight.
///
/// The centre and radii are in half pixels, so a centre of 16 lies between pixels 7 and 8.
fn ball(img: &mut Img, (cx, cy): (i32, i32), (rx, ry): (i32, i32), shades: &str) {
    let s: Vec<char> = shades.chars().collect();
    let (cx, cy, rx, ry) = (i64::from(cx), i64::from(cy), i64::from(rx), i64::from(ry));
    let area = rx * rx * ry * ry;
    for y in (cy - ry) / 2 - 1..=(cy + ry) / 2 + 1 {
        for x in (cx - rx) / 2 - 1..=(cx + rx) / 2 + 1 {
            let (dx, dy) = (2 * x + 1 - cx, 2 * y + 1 - cy);
            let d = dx * dx * ry * ry + dy * dy * rx * rx;
            if d > area {
                continue;
            }
            // `light` runs from about -141 on the bottom right edge to 141 on the top left one.
            let light = -(dx * ry + dy * rx) * 100 / (rx * ry);
            let depth = d * 100 / area;
            let shade = if light > 70 && depth < 50 {
                s[3]
            } else if light > 25 {
                s[2]
            } else if light < -55 || (depth > 80 && light < -20) {
                s[0]
            } else {
                s[1]
            };
            img.put(x as i32, y as i32, shade);
        }
    }
}

/// Darkens the pixels of an ellipse in half pixels, as a shadow cast on an opaque floor.
fn shadow(img: &mut Img, (cx, cy): (i32, i32), (rx, ry): (i32, i32), amount: i32) {
    let area = rx * rx * ry * ry;
    for y in 0..img.h {
        for x in 0..img.w {
            let (dx, dy) = (2 * x + 1 - cx, 2 * y + 1 - cy);
            if dx * dx * ry * ry + dy * dy * rx * rx <= area {
                img.tint(x, y, [0, 0, 0, 255], amount);
            }
        }
    }
}

/// Draws a [`ball`] outlined on its own, so it stays distinct from the parts drawn before it.
fn part(img: &mut Img, centre: (i32, i32), radii: (i32, i32), shades: &str) {
    let mut layer = Img::new(img.w, img.h);
    ball(&mut layer, centre, radii, shades);
    layer.outline('K');
    img.stamp(&layer, 0, 0);
}

// Tiles.

/// A flagstone's top left, width and height; its top row and left column are mortar.
type Stone = (i32, i32, i32, i32);

const FLOOR_A: [Stone; 4] = [(0, 0, 10, 8), (10, 0, 6, 8), (0, 8, 5, 8), (5, 8, 11, 8)];
const FLOOR_B: [Stone; 5] = [
    (0, 0, 6, 9),
    (6, 0, 10, 5),
    (6, 5, 10, 4),
    (0, 9, 9, 7),
    (9, 9, 7, 7),
];

/// The sheet `tiles.png`, 8 × 4 cells of 16 × 16.
///
/// - 0–3: floor, plain, plain with other joints, cracked, mossy.
/// - 4: wall top. 5: wall face. 6: pit. 7: water.
/// - 8: door closed. 9: door open. 10: door locked. 11: stairs down.
/// - 12: chest closed. 13: chest open. 14: spikes down. 15: spikes up.
/// - 16, 17: wall face with a torch, two flame frames.
/// - 18: pillar. 19: crate. 20: pot. 21: bones. 22: carpet. 23: pressure plate.
/// - 24–31: transparent.
fn tiles() -> Vec<Img> {
    vec![
        flagstones(&FLOOR_A, 1),
        flagstones(&FLOOR_B, 2),
        cracked(),
        mossy(),
        wall_top(),
        wall_face(),
        pit(),
        water(),
        door(Door::Closed),
        door(Door::Open),
        door(Door::Locked),
        stairs_down(),
        chest_tile(false),
        chest_tile(true),
        spikes(false),
        spikes(true),
        torch(0),
        torch(1),
        pillar(),
        crate_tile(),
        pot(),
        bones(),
        carpet(),
        pressure_plate(),
    ]
}

/// Floor stones in warm greys, lit from the top left, with mortar along each stone's top and left.
///
/// Every layout has mortar on the tile's top row and left column, so the variants tile together.
fn flagstones(stones: &[Stone], seed: u64) -> Img {
    let mut img = Img::new(16, 16);
    let mut rng = Rng(seed);
    img.rect(0, 0, 16, 16, 'i');
    for &(x, y, w, h) in stones {
        for py in y + 1..y + h {
            for px in x + 1..x + w {
                let c = if py == y + h - 1 || px == x + w - 1 {
                    'H'
                } else if py == y + 1 || px == x + 1 {
                    'j'
                } else {
                    match rng.below(100) {
                        0..=7 => 'H',
                        8..=10 => 'j',
                        _ => 'h',
                    }
                };
                img.put(px, py, c);
            }
        }
    }
    img
}

fn cracked() -> Img {
    let mut img = flagstones(&FLOOR_A, 3);
    let crack = [(6, 14), (8, 12), (10, 12), (12, 10), (14, 10)];
    for pair in crack.windows(2) {
        img.line(pair[0], pair[1], 'i');
    }
    img.put(9, 13, 'i');
    img.line((3, 2), (4, 4), 'i');
    img.line((4, 4), (3, 6), 'i');
    img
}

fn mossy() -> Img {
    let mut img = flagstones(&FLOOR_B, 4);
    // Patches of moss: centre and radius. Distances wrap, so a patch crossing an edge continues
    // on the next tile.
    for &(cx, cy, r) in &[(3, 12, 4), (12, 3, 3), (14, 13, 2)] {
        for y in 0..16i32 {
            for x in 0..16i32 {
                let dx = (x - cx + 24).rem_euclid(16) - 8;
                let dy = (y - cy + 24).rem_euclid(16) - 8;
                let d = dx * dx + dy * dy;
                // The rim is dithered, so the patch fades into the stone.
                if d > r * r || (d * 2 > r * r && (x + y) % 2 == 0) {
                    continue;
                }
                let light = -(dx + dy);
                let c = if img.get(x, y) == pal('i') || light < -r / 2 {
                    'G'
                } else if light > r / 2 {
                    'E'
                } else {
                    'e'
                };
                img.put(x, y, c);
            }
        }
    }
    img
}

/// The top of a wall: dark slabs, and a lit capstone lip along the bottom edge.
fn wall_top() -> Img {
    let mut img = Img::new(16, 16);
    let mut rng = Rng(6);
    img.rect(0, 0, 16, 16, 'k');
    for &(x, y, w, h) in &[(0, 0, 9, 7), (9, 0, 7, 7), (0, 7, 5, 6), (5, 7, 11, 6)] {
        for py in y + 1..y + h {
            for px in x + 1..x + w {
                let c = if py == y + h - 1 || px == x + w - 1 {
                    'd'
                } else if py == y + 1 || px == x + 1 {
                    'g'
                } else if rng.below(100) < 10 {
                    'd'
                } else {
                    's'
                };
                img.put(px, py, c);
            }
        }
    }
    img.rect(0, 13, 16, 1, 'l');
    img.rect(0, 14, 16, 1, 'g');
    img.rect(0, 15, 16, 1, 's');
    img
}

/// A wall's brick front, with a shadow line along its bottom two rows.
fn wall_face() -> Img {
    let mut img = Img::new(16, 16);
    let mut rng = Rng(7);
    img.rect(0, 0, 16, 16, 'd');
    // Each course's mortar is its top row; joints alternate by half a brick.
    let courses = [(0, 5, 0), (5, 5, 4), (10, 4, 0)];
    for &(y, h, offset) in &courses {
        for brick in -1..2 {
            let x = offset + brick * 8;
            for py in y + 1..y + h {
                for px in x + 1..x + 8 {
                    let c = if py == y + 1 {
                        'l'
                    } else if py == y + h - 1 || px == x + 7 || rng.below(100) < 12 {
                        's'
                    } else {
                        'g'
                    };
                    img.put(px, py, c);
                }
            }
        }
    }
    img.rect(0, 14, 16, 1, 'K');
    img.rect(0, 15, 16, 1, 'k');
    img
}

fn pit() -> Img {
    let mut img = Img::new(16, 16);
    let mut rng = Rng(8);
    img.rect(0, 0, 16, 16, 'k');
    img.rect(0, 0, 16, 1, 'j');
    img.rect(0, 1, 16, 2, 'H');
    img.rect(0, 3, 16, 1, 'i');
    for _ in 0..6 {
        let (x, y) = (rng.below(16) as i32, 5 + rng.below(10) as i32);
        img.put(x, y, 'K');
    }
    for x in (1..16).step_by(4) {
        img.put(x, 3, 'H');
    }
    img
}

fn water() -> Img {
    let mut img = Img::new(16, 16);
    let mut rng = Rng(9);
    img.rect(0, 0, 16, 16, 'u');
    for y in 0..16 {
        for x in 0..16 {
            if rng.below(100) < 8 {
                img.put(x, y, 'B');
            }
        }
    }
    // Ripples wrap at the edges so water tiles join.
    for &(x, y) in &[(1, 2), (9, 5), (4, 10), (12, 13)] {
        for i in 0..5 {
            let c = if i == 0 || i == 4 { 'c' } else { 'C' };
            img.put((x + i) % 16, y, c);
            img.put((x + i + 1) % 16, (y + 1) % 16, 'B');
        }
        img.put((x + 1) % 16, (y + 1) % 16, 'c');
    }
    img
}

#[derive(Clone, Copy, PartialEq)]
enum Door {
    Closed,
    Open,
    Locked,
}

/// A door in a wall face, with an arched stone frame that fills the cell.
fn door(kind: Door) -> Img {
    let mut img = wall_face();
    // The frame: rows of (first column, last column).
    let frame = |y: i32| match y {
        0 => (4, 11),
        1 => (3, 12),
        _ => (2, 13),
    };
    for y in 0..16 {
        let (a, b) = frame(y);
        for x in a..=b {
            let c = if x == a || y == 0 { 'l' } else { 'g' };
            img.put(x, y, c);
        }
    }
    let opening = |y: i32| match y {
        1 => (5, 10),
        2 => (4, 11),
        _ => (3, 12),
    };
    for y in 1..16 {
        let (a, b): (i32, i32) = opening(y);
        for x in a..=b {
            let c = match kind {
                Door::Open => {
                    if y > 12 {
                        'K'
                    } else {
                        'k'
                    }
                }
                _ => {
                    // Planks three wide, a dark gap between, lit on their left edge.
                    match (x - 3).rem_euclid(3) {
                        2 => 'b',
                        0 => 'o',
                        _ if y > 12 => 'n',
                        _ => 'o',
                    }
                }
            };
            img.put(x, y, c);
        }
        if kind != Door::Open && y > 1 {
            img.put(a, y, 't');
        }
    }
    match kind {
        Door::Open => {
            // The leaf, swung inward, shows as a sliver on the left.
            img.rect(3, 3, 1, 13, 'n');
            img.rect(4, 3, 1, 13, 'b');
        }
        Door::Closed => {
            img.rect(3, 5, 4, 1, 'd');
            img.rect(3, 11, 4, 1, 'd');
            img.draw(9, 8, &["yY", "YK"]);
        }
        Door::Locked => {
            for y in [4, 11] {
                img.rect(3, y, 10, 1, 'g');
                img.rect(3, y + 1, 10, 1, 'd');
                for x in [4, 11] {
                    img.put(x, y, 'w');
                }
            }
            img.draw(6, 6, &["Zyyy", "ykky", "ykky", "yyky", "YYYY"]);
        }
    }
    img
}

/// Stairs going down: steps between two side walls, darker as they descend.
fn stairs_down() -> Img {
    let mut img = Img::new(16, 16);
    img.rect(0, 0, 16, 16, 'd');
    img.rect(0, 0, 16, 2, 'j');
    img.rect(0, 1, 16, 1, 'h');
    let steps = [('j', 'H'), ('h', 'i'), ('H', 'K'), ('i', 'k')];
    for (i, &(tread, riser)) in steps.iter().enumerate() {
        let i = i as i32;
        let (y, inset) = (2 + i * 3, 1 + i);
        img.rect(inset, y, 16 - 2 * inset, 1, tread);
        img.rect(inset, y + 1, 16 - 2 * inset, 2, riser);
        img.put(inset, y, 's');
        img.put(15 - inset, y, 's');
    }
    img.rect(5, 14, 6, 2, 'k');
    img.rect(0, 2, 1, 14, 's');
    img.rect(15, 2, 1, 14, 'K');
    img
}

/// A chest, closed or open, on a transparent background.
fn chest_tile(open: bool) -> Img {
    let mut img = Img::new(16, 16);
    // The body.
    img.rect(2, 8, 12, 6, 'n');
    img.rect(2, 8, 12, 1, 'o');
    img.rect(2, 13, 12, 1, 'b');
    if open {
        // The lid stands open behind, showing its dark inside, with gold inside the chest.
        img.rect(3, 2, 10, 3, 'n');
        img.rect(3, 2, 10, 1, 'o');
        img.rect(2, 5, 12, 3, 'b');
        img.rect(3, 6, 10, 2, 'K');
        img.draw(4, 6, &["ZyYy.Zy", "yYyyYyY"]);
        for x in [4, 11] {
            img.rect(x, 2, 1, 3, 'y');
        }
    } else {
        img.rect(3, 3, 10, 1, 't');
        img.rect(2, 4, 12, 3, 'o');
        img.rect(2, 4, 1, 3, 't');
        img.rect(2, 7, 12, 1, 'b');
    }
    let top = if open { 8 } else { 3 };
    for x in [4, 11] {
        img.rect(x, top, 1, 14 - top, 'y');
        img.put(x, 13, 'Y');
    }
    if open {
        img.draw(7, 8, &["yy", "YY"]);
    } else {
        img.draw(6, 6, &["Zyyy", "ykKy", "YYYY"]);
    }
    img.outline('K');
    img
}

/// Spikes in a floor plate: down, they're holes; up, they're points.
fn spikes(up: bool) -> Img {
    let mut img = flagstones(&FLOOR_A, 1);
    img.rect(1, 1, 14, 14, 'K');
    img.rect(2, 2, 12, 12, 'g');
    img.rect(2, 2, 12, 1, 'l');
    img.rect(2, 2, 1, 12, 'l');
    img.rect(2, 13, 12, 1, 's');
    img.rect(13, 2, 1, 12, 's');
    for y in [4, 8, 12] {
        for x in [4, 8, 11] {
            if up {
                img.draw(x - 1, y - 3, &[".W.", ".wl", "wls", "lsd"]);
            } else {
                img.draw(x - 1, y - 1, &["kk", "kd"]);
            }
        }
    }
    img
}

/// A wall face with a torch, its light warming the bricks around it.
fn torch(frame: usize) -> Img {
    let mut img = wall_face();
    let glow = [96, 72][frame];
    for y in 0..14 {
        for x in 0..16 {
            let (dx, dy) = (2 * x + 1 - 16, 2 * y + 1 - 8);
            let d = dx * dx + dy * dy;
            let r = 18 * 18;
            if d < r {
                img.tint(x, y, [255, 172, 80, 255], glow * (r - d) / r);
            }
        }
    }
    img.draw(6, 7, &[".nb.", ".nb.", ".nb.", "dggd", ".dd."]);
    let flames = [
        ["..y.", ".yy.", ".yZa", "ayZa", "aZZa", "raar"],
        [".y..", ".yy.", "ayZ.", "aZya", "aZZa", "raar"],
    ];
    img.draw(6, 1, &flames[frame]);
    img
}

/// A round pillar seen from above, on the floor, casting a shadow to the bottom right.
fn pillar() -> Img {
    let mut img = flagstones(&FLOOR_A, 1);
    shadow(&mut img, (19, 19), (14, 14), 120);
    part(&mut img, (16, 16), (14, 14), "dsgl");
    let mut top = Img::new(16, 16);
    ball(&mut top, (15, 15), (9, 9), "sglw");
    top.outline('d');
    img.stamp(&top, 0, 0);
    img
}

fn crate_tile() -> Img {
    let mut img = Img::new(16, 16);
    img.rect(2, 2, 12, 12, 'o');
    for y in [5, 8, 11] {
        img.rect(3, y, 10, 1, 'n');
    }
    img.rect(2, 2, 12, 1, 't');
    img.rect(2, 2, 1, 12, 't');
    img.rect(13, 2, 1, 12, 'n');
    img.rect(2, 13, 12, 1, 'b');
    img.line((3, 12), (12, 3), 'n');
    img.line((4, 12), (12, 4), 'b');
    for &(x, y) in &[(3, 3), (12, 3), (3, 12), (12, 12)] {
        img.put(x, y, 'g');
    }
    img.outline('K');
    img
}

fn pot() -> Img {
    let mut img = Img::new(16, 16);
    ball(&mut img, (16, 20), (11, 10), "bnot");
    img.rect(6, 4, 4, 3, 'n');
    img.rect(6, 4, 1, 3, 'o');
    img.rect(5, 3, 6, 1, 'o');
    img.rect(5, 2, 6, 1, 't');
    img.rect(6, 2, 4, 1, 'b');
    for x in 4..12 {
        if img.opaque(x, 10) {
            img.put(x, 10, if x < 8 { 'o' } else { 'n' });
        }
    }
    img.outline('K');
    img
}

fn bones() -> Img {
    let mut img = Img::new(16, 16);
    // A skull and three bones, each bone knobbed at both ends.
    img.draw(2, 2, &[".www.", "wWwwl", "wKwKl", ".wlw."]);
    for &(a, b) in &[((9, 3), (13, 6)), ((3, 11), (8, 9)), ((9, 12), (13, 12))] {
        img.line(a, b, 'w');
        img.put(a.0, a.1, 'W');
        img.put(b.0, b.1, 'l');
    }
    img.put(10, 2, 'w');
    img.put(2, 10, 'w');
    img.put(9, 11, 'w');
    img.outline('K');
    img
}

/// A red carpet with a gold-dotted diamond lattice; its period of 8 tiles it seamlessly.
fn carpet() -> Img {
    let mut img = Img::new(16, 16);
    for y in 0..16i32 {
        for x in 0..16i32 {
            let lattice = (x + y) % 8 == 0 || (x - y).rem_euclid(8) == 0;
            let centre = (x % 8 == 4 && y % 8 == 0) || (x % 8 == 0 && y % 8 == 4);
            let c = if centre {
                'y'
            } else if lattice {
                'R'
            } else {
                'r'
            };
            img.put(x, y, c);
        }
    }
    img
}

fn pressure_plate() -> Img {
    let mut img = flagstones(&FLOOR_A, 1);
    img.rect(3, 3, 10, 10, 'i');
    img.rect(4, 4, 8, 8, 'h');
    img.rect(4, 4, 8, 1, 'j');
    img.rect(4, 4, 1, 8, 'j');
    img.rect(4, 11, 8, 1, 'H');
    img.rect(11, 4, 1, 8, 'H');
    img.draw(6, 6, &["H..H", "....", "....", "H..H"]);
    img
}

// Hero.

#[derive(Clone, Copy, PartialEq)]
enum Facing {
    Down,
    Up,
    Right,
}

const HERO_DOWN: [&str; 14] = [
    "................",
    "......uuuu......",
    ".....uccccu.....",
    "....uccuuuuu....",
    "....ucBBBBuB....",
    "....uFFFFFfB....",
    "....uFKFFKfB....",
    "....uBfFFfBB....",
    "....cuBBBBuB....",
    "...ccuottnuuB...",
    "...cuuoonnuuB...",
    "...FuuYyyYuuf...",
    "....uuonnnuB....",
    "....BuonnnuB....",
];

const HERO_UP: [&str; 14] = [
    "................",
    "......uuuu......",
    ".....uccccu.....",
    "....uccuuuuu....",
    "....ucuuuuuB....",
    "....ucuuuuBB....",
    "....uuuuuuBB....",
    ".....BuuuuB.....",
    "....cuunuuuB....",
    "...ccuuunuuuB...",
    "...cuuuuunuuB...",
    "...FuuuuuuBuf...",
    "....uuuuuuuB....",
    "....BuuuBuuB....",
];

const HERO_RIGHT: [&str; 14] = [
    "................",
    ".....uuuu.......",
    "....uccccu......",
    "...uccuuuuu.....",
    "...ucuuuBBB.....",
    "...uuuuBFFF.....",
    "...uuuuBFKF.....",
    "...BuuuBFFf.....",
    "..cuuuuuBfB.....",
    "..cuuuuoonu.....",
    "..cuuuuoonu.....",
    "..cuuuuYyFu.....",
    "...uuuuoonB.....",
    "...BuuuonnB.....",
];

/// The sheet `hero.png`, 6 × 4 cells of 16 × 16.
///
/// Rows face down, up, right and left. Columns 0–3 walk (0 stands), 4 draws the sword back and
/// 5 thrusts it toward the facing.
fn hero_cells() -> Vec<Img> {
    let mut cells = Vec::new();
    for facing in [Facing::Down, Facing::Up, Facing::Right] {
        for frame in 0..6 {
            cells.push(hero(facing, frame));
        }
    }
    let right = cells[12..18].to_vec();
    cells.extend(right.iter().map(Img::flipped));
    cells
}

/// Draws a short sword held at `hand`, pointing along `dir`, with `blade` pixels of blade.
fn sword(img: &mut Img, (x, y): (i32, i32), (dx, dy): (i32, i32), blade: i32) {
    let (gx, gy) = (x + dx, y + dy);
    img.put(gx, gy, 'y');
    img.put(gx - dy, gy + dx, 'Y');
    img.put(gx + dy, gy - dx, 'y');
    for i in 1..=blade {
        let c = if i == blade { 'W' } else { 'w' };
        img.put(gx + dx * i, gy + dy * i, c);
    }
    img.put(x, y, 'F');
}

fn hero(facing: Facing, frame: i32) -> Img {
    let mut img = Img::new(16, 16);
    let step: i32 = match frame {
        1 => 1,
        3 => -1,
        _ => 0,
    };
    let bob = -step.abs();
    match facing {
        Facing::Down | Facing::Up => {
            let (left, right) = match step {
                1 => (14, 13),
                -1 => (13, 14),
                _ => (14, 14),
            };
            img.rect(5, left - 1, 2, 2, 'b');
            img.rect(9, right - 1, 2, 2, 'b');
            let rows: &[&str] = if facing == Facing::Down {
                &HERO_DOWN
            } else {
                &HERO_UP
            };
            img.draw(0, bob, rows);
            // The sword hand is the hero's right: the viewer's left facing down.
            let hand = if facing == Facing::Down { 3 } else { 12 };
            match (facing, frame) {
                (_, 0..=3) => sword(&mut img, (hand, 11 + bob), (0, 1), 2),
                (Facing::Down, 4) => {
                    img.put(3, 11, 'c');
                    sword(&mut img, (2, 9), (0, -1), 4);
                }
                (Facing::Down, _) => {
                    img.put(3, 11, 'c');
                    sword(&mut img, (7, 10), (0, 1), 4);
                }
                (Facing::Up, 4) => {
                    img.put(12, 11, 'B');
                    sword(&mut img, (13, 10), (0, 1), 3);
                }
                (Facing::Up, _) => {
                    img.put(12, 11, 'B');
                    sword(&mut img, (11, 5), (0, -1), 4);
                }
                (Facing::Right, _) => unreachable!(),
            }
        }
        Facing::Right => {
            let lunge = if frame == 5 { -1 } else { 0 };
            let (back, front) = match (step, frame) {
                (0, 0..=4) => (('b', 5), ('n', 7)),
                (1, _) | (0, _) => (('b', 4), ('n', 8)),
                _ => (('n', 4), ('b', 8)),
            };
            img.rect(back.1 + 1 + lunge, 13, 2, 2, back.0);
            img.rect(front.1 + 1 + lunge, 13, 3, 2, front.0);
            img.draw(1 + lunge, bob, &HERO_RIGHT);
            match frame {
                0..=3 => sword(&mut img, (10, 11 + bob), (1, 1), 2),
                4 => {
                    img.put(10, 11, 'o');
                    sword(&mut img, (5, 8), (-1, -1), 4);
                }
                _ => {
                    img.put(9, 11, 'o');
                    sword(&mut img, (10, 9), (1, 0), 4);
                }
            }
        }
    }
    img.outline('K');
    img
}

// Enemies.

/// The sheet `enemies.png`, 4 × 6 cells of 16 × 16, each row a 4-frame loop.
///
/// Rows: slime, bat, skeleton walking down, wisp, spider, and a death puff for any enemy.
fn enemy_cells() -> Vec<Img> {
    let mut cells = Vec::new();
    let makers: [fn(usize) -> Img; 6] = [slime, bat, skeleton, wisp, spider, puff];
    for make in makers {
        cells.extend((0..4).map(make));
    }
    cells
}

/// A green slime that squashes and stretches; its flat bottom sits on row 14.
fn slime(frame: usize) -> Img {
    let mut img = Img::new(16, 16);
    // Half width and height, in pixels.
    let (rx, h) = [(6, 8), (7, 6), (6, 8), (5, 10)][frame];
    ball(&mut img, (16, 29), (rx * 2, h * 2), "GeEW");
    for x in 0..16 {
        if img.opaque(x, 14) {
            img.put(x, 14, 'G');
        }
    }
    let eye = 14 - h / 2;
    for x in [6, 9] {
        img.rect(x, eye - 1, 1, 2, 'K');
    }
    img.put(7, eye + 1, 'G');
    img.put(8, eye + 1, 'G');
    img.outline('K');
    img
}

const BAT_UP: [&str; 12] = [
    "........", ".v......", ".pv.....", ".ppv....", ".pppv...", "..pppvP.", "..ppppPP", "...ppprP",
    "....ppPP", "......PW", ".......P", "........",
];
const BAT_MID: [&str; 12] = [
    "........", "........", "........", "........", "........", "......P.", "......PP", ".vvvvprP",
    "vpppppPP", "pp.pp.PW", ".......P", "........",
];
const BAT_DOWN: [&str; 14] = [
    "........", "........", "........", "........", "........", "......P.", "......PP", ".....vrP",
    "....vpPP", "...vppPW", "..vppp.P", ".vppp...", ".pp.....", ".p......",
];

/// A bat flapping: wings up, level, down, level. Each frame is a left half, mirrored.
fn bat(frame: usize) -> Img {
    let half: &[&str] = match frame {
        0 => &BAT_UP,
        2 => &BAT_DOWN,
        _ => &BAT_MID,
    };
    let bob = [1, 0, -1, 0][frame];
    let mut left = Img::new(16, 16);
    left.draw(0, 1 + bob, half);
    let mut img = left.flipped();
    img.stamp(&left, 0, 0);
    img.outline('K');
    img
}

const SKELETON: [&str; 13] = [
    "................",
    "......wwww......",
    ".....wWwwwl.....",
    ".....wKwwKl.....",
    ".....wKwwKl.....",
    "......wlwl......",
    ".......ll.......",
    "....wwwwwwww....",
    "......wKKw......",
    "......lwwl......",
    "......wKKw......",
    "......lwwl......",
    "......wwwl......",
];

/// A skeleton walking toward the viewer, its arms swinging against its legs.
fn skeleton(frame: usize) -> Img {
    let mut img = Img::new(16, 16);
    let step = [0, 1, 0, -1][frame];
    img.draw(0, 0, &SKELETON);
    let (left_foot, right_foot) = match step {
        1 => (14, 13),
        -1 => (13, 14),
        _ => (14, 14),
    };
    img.rect(6, 13, 1, left_foot - 13, 'w');
    img.rect(9, 13, 1, right_foot - 13, 'l');
    img.rect(5, left_foot, 2, 1, 'w');
    img.rect(9, right_foot, 2, 1, 'l');
    // Arms hang from the shoulders; each swings opposite its own side's leg.
    let (left_hand, right_hand) = (11 - step, 11 + step);
    img.rect(4, 8, 1, left_hand - 8, 'w');
    img.put(4, left_hand, 'W');
    img.rect(11, 8, 1, right_hand - 8, 'l');
    img.put(11, right_hand, 'w');
    img.outline('K');
    img
}

/// A floating violet flame with eyes, its tip swaying.
fn wisp(frame: usize) -> Img {
    let mut img = Img::new(16, 16);
    let sway = [0, 1, 0, -1][frame];
    let top = [2, 1, 2, 3][frame];
    // Half widths from the tip down.
    let widths = [1, 1, 2, 2, 3, 4, 4, 5, 5, 5, 4, 3];
    for (i, &w) in widths.iter().enumerate() {
        let y = top + i as i32;
        let lean = sway * (6 - i as i32).max(0) / 3;
        for x in 8 - w..8 + w {
            let dx = (2 * (x - lean) + 1 - 16).abs();
            let c = if dx * 2 < w && i > 3 {
                'V'
            } else if dx < w * 2 - 2 || i < 2 {
                'v'
            } else {
                'p'
            };
            img.put(x + lean, y, c);
        }
    }
    let eye = top + 7;
    for x in [6, 9] {
        img.rect(x, eye, 1, 2, 'P');
    }
    img.outline('P');
    img
}

/// A spider scuttling: its legs on each side step in turn, the two sides opposite.
fn spider(frame: usize) -> Img {
    let mut img = Img::new(16, 16);
    // Each left leg: where it joins the body, its knee and its foot.
    let legs = [
        ((6, 6), (3, 3), (2, 1)),
        ((6, 7), (2, 5), (1, 7)),
        ((6, 9), (2, 9), (1, 11)),
        ((6, 10), (3, 12), (2, 14)),
    ];
    // Legs stay one pixel thin: only the body gets an outline.
    for side in 0..2 {
        let phase = (frame + side * 2) % 4;
        let lift = [0, 1, 0, -1][phase];
        for (i, &(hip, knee, foot)) in legs.iter().enumerate() {
            let dy = if i % 2 == 0 { lift } else { -lift };
            let mirror = |(x, y): (i32, i32)| if side == 0 { (x, y) } else { (15 - x, y) };
            let knee = mirror((knee.0, knee.1 + dy));
            img.line(mirror(hip), knee, 'n');
            img.line(knee, mirror((foot.0, foot.1 + dy)), 'b');
            img.put(knee.0, knee.1, 'o');
        }
    }
    part(&mut img, (16, 21), (9, 8), "Kbno");
    part(&mut img, (16, 11), (6, 5), "Kbno");
    img.draw(7, 10, &["rr", "Rr"]);
    img.draw(6, 4, &["r..r", ".rr."]);
    img
}

/// Smoke growing then fading, for any enemy's death.
fn puff(frame: usize) -> Img {
    let mut img = Img::new(16, 16);
    let (puffs, shades, alpha): (&[(i32, i32, i32)], &str, u8) = match frame {
        0 => (&[(16, 18, 6), (12, 14, 3), (21, 13, 3)], "lwWW", 255),
        1 => (
            &[(11, 18, 7), (21, 16, 7), (16, 23, 7), (16, 11, 6)],
            "glwW",
            255,
        ),
        2 => (
            &[
                (8, 16, 7),
                (23, 14, 7),
                (16, 23, 8),
                (14, 9, 6),
                (25, 24, 5),
            ],
            "sglw",
            200,
        ),
        _ => (
            &[(6, 11, 4), (25, 9, 4), (8, 25, 4), (26, 25, 4), (16, 17, 4)],
            "dsgl",
            110,
        ),
    };
    for &(x, y, r) in puffs {
        ball(&mut img, (x, y), (r, r), shades);
    }
    img.map(|c| {
        if c[3] == 0 {
            c
        } else {
            [c[0], c[1], c[2], alpha]
        }
    })
}

// Boss.

/// The sheet `boss.png`, 4 × 2 cells of 32 × 32: a stone golem.
///
/// Row 0 walks. Row 1: 0 winds up a slam, 1 slams, 2 is hurt, 3 lies crumbled.
fn boss_cells() -> Vec<Img> {
    let mut cells: Vec<Img> = (0..4).map(|f| golem(Pose::Walk(f))).collect();
    cells.push(golem(Pose::WindUp));
    cells.push(golem(Pose::Slam));
    cells.push(golem(Pose::Walk(0)).map(|c| {
        if c[3] == 0 {
            c
        } else {
            [c[0] / 2 + 128, c[1] / 2 + 112, c[2] / 2 + 112, c[3]]
        }
    }));
    cells.push(crumbled());
    cells
}

#[derive(Clone, Copy)]
enum Pose {
    Walk(i32),
    WindUp,
    Slam,
}

const STONE: &str = "sglw";

fn golem(pose: Pose) -> Img {
    let mut img = Img::new(32, 32);
    // Positions in half pixels. `lift` raises each leg; `drop` lowers the body.
    let (lift, drop, fists) = match pose {
        Pose::Walk(f) => {
            let step: i32 = [0, 1, 0, -1][f as usize];
            (
                (step.max(0) * 4, (-step).max(0) * 4),
                -step.abs() * 2,
                [(9, 42 + step * 4), (55, 42 - step * 4)],
            )
        }
        Pose::WindUp => ((0, 0), -2, [(22, 8), (42, 8)]),
        Pose::Slam => ((0, 0), 8, [(20, 54), (44, 54)]),
    };
    part(&mut img, (22, 53 - lift.0), (9, 8), STONE);
    part(&mut img, (42, 53 - lift.1), (9, 8), STONE);
    part(&mut img, (32, 34 + drop), (19, 16), STONE);
    for sx in [14, 50] {
        part(&mut img, (sx, 26 + drop), (9, 9), STONE);
    }
    part(&mut img, (32, 17 + drop), (11, 10), STONE);
    for (side, &(fx, fy)) in fists.iter().enumerate() {
        let sx = if side == 0 { 14 } else { 50 };
        part(
            &mut img,
            ((sx + fx) / 2, (26 + drop + fy) / 2),
            (6, 6),
            STONE,
        );
        part(&mut img, (fx, fy), (10, 9), STONE);
    }
    let y = (17 + drop) / 2;
    // A heavy brow over glowing eyes, and a glowing rune in the chest.
    img.rect(12, y - 2, 8, 1, 'd');
    img.draw(12, y - 1, &["aZa..aZa", ".a....a."]);
    let chest = (34 + drop) / 2;
    if !matches!(pose, Pose::Slam) {
        img.draw(14, chest - 1, &[".a..", "aZya", ".ya.", "..a."]);
    }
    if let Pose::Walk(_) = pose {
        // Cracks, and moss on the crown.
        img.line((9, chest + 2), (11, chest + 4), 'd');
        img.line((22, chest - 1), (23, chest + 2), 'd');
        for &(x, dy) in &[(13, -5), (14, -5), (18, -5), (19, -4)] {
            img.put(x, y + dy, 'e');
        }
    }
    if let Pose::Slam = pose {
        // Dust thrown up where the fists land.
        for &(x, y, r) in &[
            (4, 58, 4),
            (60, 58, 4),
            (10, 61, 3),
            (54, 61, 3),
            (32, 61, 3),
        ] {
            ball(&mut img, (x, y), (r, r), "glww");
        }
        for &(x, y) in &[(1, 24), (3, 21), (29, 23), (30, 20), (6, 22), (26, 21)] {
            img.put(x, y, 'l');
        }
    }
    img
}

fn crumbled() -> Img {
    let mut img = Img::new(32, 32);
    for &(x, y, r) in &[
        (14, 52, 9),
        (48, 52, 9),
        (32, 50, 11),
        (22, 42, 7),
        (42, 42, 7),
        (5, 57, 4),
        (59, 57, 4),
    ] {
        ball(&mut img, (x, y), (r, r * 4 / 5), STONE);
    }
    img.outline('K');
    part(&mut img, (32, 35), (10, 8), STONE);
    img.draw(12, 17, &["Yn..nY"]);
    img.line((24, 24), (26, 26), 'd');
    img
}

// Items.

const HEART: [&str; 13] = [
    "................",
    "................",
    "................",
    "...rrr....rrr...",
    "..rqqrr..rrrrr..",
    "..rqWqrrrrrrrr..",
    "..rqqrrrrrrrrR..",
    "..rrrrrrrrrrrR..",
    "...rrrrrrrrrR...",
    "....rrrrrrRR....",
    ".....rrrRR......",
    "......rrRR......",
    ".......rR.......",
];

const BIG_HEART: [&str; 14] = [
    "................",
    "................",
    "..rrrr....rrrr..",
    ".rrrrrr..rrrrrr.",
    ".rrrrrrrrrrrrrr.",
    ".rrrrrrrrrrrrrr.",
    ".rrrrrrrrrrrrrr.",
    ".rrrrrrrrrrrrrr.",
    "..rrrrrrrrrrrr..",
    "...rrrrrrrrrr...",
    "....rrrrrrrr....",
    ".....rrrrrr.....",
    "......rrrr......",
    ".......rr.......",
];

/// The sheet `items.png`, 8 × 2 cells of 16 × 16.
///
/// - 0 heart full, 1 heart half, 2 heart empty, 3 key, 4 coin, 5 potion, 6 boss key, 7 sword.
/// - 8 arrow, 9 magic bolt, 10 slash A, 11 slash B, 12 hit spark, 13 shadow, 14 bomb,
///   15 heart container.
fn items() -> Vec<Img> {
    vec![
        heart_icon(16),
        heart_icon(8),
        heart_icon(0),
        small_key(),
        coin_icon(),
        potion(),
        boss_key(),
        sword_item(),
        arrow(),
        bolt(),
        slash(false),
        slash(true),
        spark(),
        shadow_blob(),
        bomb(),
        heart_container(),
    ]
}

/// A heart filled up to column `fill`; the rest is an empty outline with a grey rim inside.
fn heart_icon(fill: i32) -> Img {
    let mut img = Img::new(16, 16);
    img.draw(0, 0, &HEART);
    let full = img.clone();
    img.outline('K');
    for y in 0..16 {
        for x in fill..16 {
            if !full.opaque(x, y) {
                continue;
            }
            let rim = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .iter()
                .any(|&(dx, dy)| !full.opaque(x + dx, y + dy));
            img.set(x, y, if rim { pal('l') } else { CLEAR });
        }
    }
    if (1..16).contains(&fill) {
        for y in 0..16 {
            if full.opaque(fill, y) && full.opaque(fill - 1, y) {
                img.put(fill, y, 'K');
            }
        }
    }
    img
}

fn small_key() -> Img {
    let mut img = Img::new(16, 16);
    ball(&mut img, (9, 16), (7, 7), "YyZZ");
    img.rect(4, 7, 1, 2, 'K');
    img.rect(7, 7, 7, 2, 'y');
    img.rect(7, 7, 7, 1, 'Z');
    img.rect(11, 9, 1, 2, 'Y');
    img.rect(13, 9, 1, 3, 'Y');
    img.outline('K');
    img.put(4, 7, 'K');
    img.put(4, 8, 'K');
    img
}

fn coin_icon() -> Img {
    let mut img = Img::new(16, 16);
    ball(&mut img, (16, 16), (11, 12), "YyZW");
    img.rect(7, 5, 2, 6, 'Y');
    img.rect(7, 5, 1, 6, 'y');
    img.outline('K');
    img
}

fn potion() -> Img {
    let mut img = Img::new(16, 16);
    ball(&mut img, (16, 21), (10, 10), "RrqW");
    for y in 6..9 {
        for x in 0..16 {
            if img.opaque(x, y) {
                img.put(x, y, if x < 8 { 'C' } else { 'c' });
            }
        }
    }
    img.rect(6, 3, 4, 3, 'C');
    img.rect(9, 3, 1, 3, 'c');
    img.rect(6, 1, 4, 2, 'o');
    img.rect(6, 1, 4, 1, 't');
    img.put(5, 8, 'W');
    img.put(5, 9, 'W');
    img.outline('K');
    img
}

/// A large gold key with a violet gem in its bow, lying diagonally.
fn boss_key() -> Img {
    let mut img = Img::new(16, 16);
    for i in 0..2 {
        img.line((6 + i, 7), (13, 14 - i), 'y');
    }
    img.line((7, 6), (13, 12), 'Z');
    img.draw(8, 11, &["YY.", "Y..", "..."]);
    img.draw(10, 13, &["Y", "Y"]);
    img.draw(12, 10, &["Y", "."]);
    ball(&mut img, (11, 11), (10, 10), "YyZZ");
    ball(&mut img, (11, 11), (4, 4), "Ppvv");
    img.put(1, 5, 'y');
    img.put(5, 1, 'y');
    img.outline('K');
    img
}

fn sword_item() -> Img {
    let mut img = Img::new(16, 16);
    img.line((6, 9), (13, 2), 'w');
    img.line((5, 9), (12, 2), 'W');
    img.line((7, 10), (13, 4), 'l');
    img.put(13, 2, 'W');
    img.line((3, 8), (7, 12), 'y');
    img.put(7, 12, 'Y');
    img.line((3, 12), (4, 11), 'b');
    img.put(2, 13, 'y');
    img.outline('K');
    img
}

fn arrow() -> Img {
    let mut img = Img::new(16, 16);
    img.rect(3, 8, 9, 1, 'o');
    img.rect(3, 7, 9, 1, 't');
    img.draw(11, 5, &["w..", "lw.", "llW", "ls.", "s.."]);
    img.draw(1, 5, &["rr..", ".rr.", "....", "....", ".rr.", "rr.."]);
    img.outline('K');
    img
}

fn bolt() -> Img {
    let mut img = Img::new(16, 16);
    for (i, x) in (1..8).enumerate() {
        let c = if i < 3 { 'P' } else { 'p' };
        img.put(x, 8, c);
        if i > 2 {
            img.put(x, 7, c);
            img.put(x + 1, 9, 'P');
        }
    }
    ball(&mut img, (22, 16), (9, 9), "pvVW");
    img.outline('P');
    img
}

/// A sword slash: a crescent bulging right. The second is wider and partly transparent.
fn slash(faint: bool) -> Img {
    let mut img = Img::new(16, 16);
    // The outer and inner circles' centres and their radius, in half pixels.
    let (outer, inner, r) = if faint { (12, 4, 16) } else { (14, 8, 14) };
    for y in 0..16 {
        for x in 0..16 {
            let dy: i32 = 2 * y + 1 - 16;
            let (ox, ix) = (2 * x + 1 - outer, 2 * x + 1 - inner);
            if ox * ox + dy * dy > r * r || ix * ix + dy * dy <= r * r {
                continue;
            }
            let c = match (faint, dy.abs() < 9) {
                (false, true) => [252, 250, 242, 255],
                (false, false) => [184, 226, 246, 230],
                (true, true) => [184, 226, 246, 150],
                (true, false) => [184, 226, 246, 80],
            };
            img.set(x, y, c);
        }
    }
    img
}

fn spark() -> Img {
    let mut img = Img::new(16, 16);
    for &(dx, dy, len) in &[
        (1, 0, 6),
        (-1, 0, 6),
        (0, 1, 6),
        (0, -1, 6),
        (1, 1, 4),
        (-1, 1, 4),
        (1, -1, 4),
        (-1, -1, 4),
    ] {
        for i in 1..=len {
            let c = if i < 3 {
                'Z'
            } else if i < len {
                'y'
            } else {
                'a'
            };
            img.put(
                8 + dx * i - i32::from(dx < 0),
                8 + dy * i - i32::from(dy < 0),
                c,
            );
        }
    }
    img.rect(7, 7, 2, 2, 'W');
    img
}

/// A soft dark ellipse for under sprites: darker in the middle, fading at the rim.
fn shadow_blob() -> Img {
    let mut img = Img::new(16, 16);
    let (rx, ry) = (13, 6);
    let area = rx * rx * ry * ry;
    for y in 0..16 {
        for x in 0..16 {
            let (dx, dy) = (2 * x + 1 - 16, 2 * y + 1 - 16);
            let d = (dx * dx * ry * ry + dy * dy * rx * rx) * 100 / area;
            let alpha = match d {
                0..=39 => 120,
                40..=74 => 88,
                75..=100 => 50,
                _ => 0,
            };
            if alpha > 0 {
                img.set(x, y, [12, 8, 20, alpha]);
            }
        }
    }
    img
}

fn bomb() -> Img {
    let mut img = Img::new(16, 16);
    ball(&mut img, (15, 20), (11, 11), "kdsl");
    img.rect(9, 4, 3, 2, 'g');
    img.rect(9, 4, 1, 2, 'l');
    img.line((11, 3), (12, 2), 'n');
    img.put(13, 2, 'n');
    img.outline('K');
    img.draw(12, 0, &["Z.a", "yZy", "a.."]);
    img
}

/// A large heart with a gold rim, a container that raises the hero's health.
fn heart_container() -> Img {
    let mut img = Img::new(16, 16);
    img.draw(0, 0, &BIG_HEART);
    let full = img.clone();
    for y in 0..16 {
        for x in 0..16 {
            if !full.opaque(x, y) {
                continue;
            }
            let rim = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .iter()
                .any(|&(dx, dy)| !full.opaque(x + dx, y + dy));
            let c = if rim {
                if x + y < 15 { 'Z' } else { 'Y' }
            } else if x + y < 9 {
                'q'
            } else if x + y > 19 {
                'R'
            } else {
                'r'
            };
            img.put(x, y, c);
        }
    }
    img.put(4, 4, 'W');
    img.put(3, 5, 'W');
    img.outline('K');
    img
}

// Sound.

const RATE: usize = 22_050;

/// About −3 dBFS.
const PEAK: f64 = 0.708;

fn samples(seconds: f64) -> usize {
    (seconds * RATE as f64) as usize
}

/// A phase in `0.0..1.0` that advances by a frequency each sample.
#[derive(Default)]
struct Osc(f64);

impl Osc {
    /// Returns the phase, then advances it by `hz`.
    fn step(&mut self, hz: f64) -> f64 {
        let phase = self.0;
        self.0 += hz / RATE as f64;
        self.0 -= self.0.floor();
        phase
    }
}

fn square(phase: f64, duty: f64) -> f64 {
    if phase < duty { 1.0 } else { -1.0 }
}

fn triangle(phase: f64) -> f64 {
    1.0 - 4.0 * (phase - 0.5).abs()
}

/// Bhaskara I's sine, within 0.2% of the real one, from arithmetic alone.
fn sine(phase: f64) -> f64 {
    let (t, sign) = if phase < 0.5 {
        (phase * 2.0, 1.0)
    } else {
        (phase * 2.0 - 1.0, -1.0)
    };
    let p = t * (1.0 - t);
    sign * 16.0 * p / (5.0 - 4.0 * p)
}

/// Falls from 1 at `t = 0` to 0 at `t = 1`, as a square curve; 0 after.
fn fall(t: f64) -> f64 {
    let u = (1.0 - t).clamp(0.0, 1.0);
    u * u
}

/// Rises linearly from 0 to 1 over `attack` seconds.
fn rise(t: f64, attack: f64) -> f64 {
    (t / attack).min(1.0)
}

/// Calls `f` with each sample's time in seconds.
fn render(seconds: f64, mut f: impl FnMut(f64) -> f64) -> Vec<f64> {
    (0..samples(seconds))
        .map(|i| f(i as f64 / RATE as f64))
        .collect()
}

/// Fades samples' first and last 3 ms, scales them to `peak`, and quantizes them.
fn finish(mut sound: Vec<f64>, peak: f64) -> Vec<i16> {
    let (n, fade) = (sound.len(), samples(0.003));
    for (i, s) in sound.iter_mut().enumerate() {
        let edge = i.min(n - 1 - i);
        if edge < fade {
            *s *= edge as f64 / fade as f64;
        }
    }
    let max = sound.iter().fold(0.0f64, |m, s| m.max(s.abs()));
    let gain = if max > 0.0 { peak / max } else { 0.0 };
    sound
        .iter()
        .map(|s| (s * gain * 32_767.0).round() as i16)
        .collect()
}

/// A sword's whoosh: noise through a band that sweeps up and back.
fn swing() -> Vec<f64> {
    let mut rng = Rng(11);
    let (mut low, mut slow) = (0.0, 0.0);
    render(0.2, |t| {
        let u = t / 0.2;
        let a = 0.06 + 0.5 * 4.0 * u * (1.0 - u);
        low += a * (rng.signed() - low);
        slow += 0.04 * (low - slow);
        let env = if u < 0.3 {
            u / 0.3
        } else {
            fall((u - 0.3) / 0.7)
        };
        (low - slow) * env
    })
}

fn hit() -> Vec<f64> {
    let mut rng = Rng(12);
    let (mut low, mut osc) = (0.0, Osc::default());
    render(0.16, |t| {
        low += 0.5 * (rng.signed() - low);
        let blip = square(osc.step(180.0 - 700.0 * t), 0.5);
        low * 1.4 * fall(t / 0.05) + blip * 0.6 * fall(t / 0.16)
    })
}

fn hurt() -> Vec<f64> {
    let (mut osc, mut vib) = (Osc::default(), Osc::default());
    render(0.32, |t| {
        let hz = (660.0 - 1400.0 * t) * (1.0 + 0.05 * triangle(vib.step(28.0)));
        square(osc.step(hz), 0.5) * rise(t, 0.004) * (1.0 - t / 0.32)
    })
}

/// An enemy's death: noise held at a falling rate, so it sinks in pitch.
fn die() -> Vec<f64> {
    let mut rng = Rng(13);
    let (mut clock, mut held, mut low) = (Osc::default(), 0.0, 0.0);
    let mut osc = Osc::default();
    render(0.45, |t| {
        let u = t / 0.45;
        let before = clock.0;
        clock.step(150.0 + 3000.0 * fall(u));
        if clock.0 < before {
            held = rng.signed();
        }
        low += 0.6 * (held - low);
        let tone = square(osc.step(400.0 - 320.0 * u), 0.5) * 0.25;
        (low + tone) * fall(u)
    })
}

fn coin() -> Vec<f64> {
    let mut osc = Osc::default();
    render(0.34, |t| {
        if t < 0.07 {
            square(osc.step(987.77), 0.5)
        } else {
            square(osc.step(1318.51), 0.5) * fall((t - 0.07) / 0.27)
        }
    })
}

/// Plays `notes` in turn, each `each` seconds, holding the last for `tail` seconds.
fn arpeggio(notes: &[f64], each: f64, tail: f64, voice: impl Fn(f64) -> f64) -> Vec<f64> {
    let mut osc = Osc::default();
    let last = notes.len() - 1;
    render(each * last as f64 + tail, |t| {
        let n = ((t / each) as usize).min(last);
        let local = t - n as f64 * each;
        let env = if n == last {
            fall(local / tail)
        } else {
            1.0 - 0.5 * local / each
        };
        voice(osc.step(notes[n])) * env
    })
}

fn key() -> Vec<f64> {
    let dry = arpeggio(&[1046.5, 1318.51, 1567.98, 2093.0], 0.055, 0.32, |p| {
        square(p, 0.25)
    });
    let delay = samples(0.09);
    let mut out = dry.clone();
    out.resize(dry.len() + delay, 0.0);
    for (i, s) in dry.iter().enumerate() {
        out[i + delay] += s * 0.35;
    }
    out
}

fn heart() -> Vec<f64> {
    let (mut osc, mut vib) = (Osc::default(), Osc::default());
    render(0.5, |t| {
        let glide = (t / 0.3).min(1.0);
        let hz = (523.25 + 523.25 * glide) * (1.0 + 0.01 * triangle(vib.step(6.0)));
        let env = rise(t, 0.03) * (1.0 - 0.8 * ((t - 0.03).max(0.0) / 0.47));
        triangle(osc.step(hz)) * env
    })
}

/// A door: a low thunk, then a creak of quick, fading clicks.
fn door_sound() -> Vec<f64> {
    let mut rng = Rng(14);
    let (mut thunk, mut low) = (Osc::default(), 0.0);
    let (mut clicks, mut lfo, mut tone, mut ping) =
        (Osc::default(), Osc::default(), Osc::default(), 0.0);
    render(0.55, |t| {
        low += 0.15 * (rng.signed() - low);
        let body = triangle(thunk.step(95.0 - 300.0 * t.min(0.15))) * fall(t / 0.18);
        let knock = low * 2.5 * fall(t / 0.06);
        let mut creak = 0.0;
        if t > 0.12 {
            let u = (t - 0.12) / 0.43;
            let before = clicks.0;
            clicks.step(30.0 + 12.0 * triangle(lfo.step(4.0)));
            if clicks.0 < before {
                ping = 1.0;
            }
            ping *= 0.993;
            creak = square(tone.step(250.0 - 70.0 * u), 0.5) * ping * 4.0 * u * (1.0 - u) * 0.5;
        }
        body + knock + creak
    })
}

/// A lock: two metallic clicks, then a chime with an inharmonic partial.
fn unlock() -> Vec<f64> {
    let mut rng = Rng(15);
    let mut low = 0.0;
    let (mut tick, mut a, mut b, mut c) = (
        Osc::default(),
        Osc::default(),
        Osc::default(),
        Osc::default(),
    );
    render(0.5, |t| {
        let noise = rng.signed();
        low += 0.2 * (noise - low);
        let click = |at: f64| {
            if t >= at { fall((t - at) / 0.012) } else { 0.0 }
        };
        let clicks = click(0.0) + click(0.04);
        let metal = ((noise - low) * 0.8 + square(tick.step(2400.0), 0.5) * 0.4) * clicks;
        let (fa, fb, fc) = (a.step(1318.51), b.step(1975.53), c.step(1318.51 * 2.76));
        let chime = if t >= 0.08 {
            let local = t - 0.08;
            (sine(fa) + 0.6 * sine(fb) + 0.15 * sine(fc)) * rise(local, 0.003) * fall(local / 0.42)
        } else {
            0.0
        };
        metal + chime * 0.6
    })
}

fn stairs() -> Vec<f64> {
    arpeggio(
        &[880.0, 659.26, 523.25, 440.0, 329.63, 261.63],
        0.075,
        0.125,
        |p| square(p, 0.5),
    )
}

fn shoot() -> Vec<f64> {
    let (mut osc, mut vib) = (Osc::default(), Osc::default());
    render(0.22, |t| {
        let u = t / 0.22;
        let hz = (220.0 + 1400.0 * fall(u)) * (1.0 + 0.1 * triangle(vib.step(45.0)));
        square(osc.step(hz), 0.25) * rise(t, 0.003) * (1.0 - u)
    })
}

/// The boss's slam: a cracking burst, a low noise boom and a falling sub tone.
fn slam() -> Vec<f64> {
    let mut rng = Rng(16);
    let (mut boom, mut boom2, mut osc) = (0.0, 0.0, Osc::default());
    render(0.8, |t| {
        let noise = rng.signed();
        boom += 0.03 * (noise - boom);
        boom2 += 0.05 * (boom - boom2);
        let crack = noise * 0.5 * fall(t / 0.04);
        let sub = triangle(osc.step(70.0 - 40.0 * (t / 0.8))) * fall(t / 0.6);
        crack + boom2 * 9.0 * rise(t, 0.005) * fall(t / 0.8) + sub
    })
}

fn chest() -> Vec<f64> {
    arpeggio(
        &[440.0, 523.25, 659.26, 880.0, 1046.5, 1318.51],
        0.05,
        0.3,
        |p| square(p, 0.25),
    )
}

// Music.

/// Sixteenth notes are 2,600 samples, so a bar is 41,600 and the 16-bar loop 30.2 s.
const STEP: usize = 2_600;
const BARS: usize = 16;

/// The lead, a bar a line, in eighth notes: a note, `-` to hold the one before, `.` to rest.
const MELODY: [&str; BARS] = [
    "a4 . c5 . e5 - - .",
    "d5 - c5 - b4 - a4 .",
    "c5 - - . a4 . c5 .",
    "b4 - - - g4 - - .",
    "a4 . c5 . e5 - a5 -",
    "g5 - e5 - d5 - e5 .",
    "f5 - - . e5 . d5 .",
    "e5 - - - g#4 - - .",
    "c5 . a4 . c5 - f5 -",
    "e5 - d5 - b4 - g4 .",
    "b4 . e5 . g5 - e5 .",
    "a5 - - - - - . .",
    "f5 - e5 - d5 - a4 .",
    "b4 - - . g#4 - b4 .",
    "c5 - b4 - a4 - - .",
    "e4 - - - g#4 - b4 .",
];

/// Each bar's chord root, for the bass: Am, F, G, Dm, E and Em in A minor.
const ROOTS: [&str; BARS] = [
    "a2", "a2", "f2", "g2", "a2", "a2", "d2", "e2", "f2", "g2", "e2", "a2", "d2", "e2", "a2", "e2",
];

/// A note name such as `g#4` as a MIDI number.
fn midi(name: &str) -> i32 {
    let mut chars = name.chars();
    let letter = chars.next().expect("a note letter");
    let semitone = match letter {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => panic!("no note {name:?}"),
    };
    let rest: String = chars.collect();
    let (sharp, octave) = match rest.strip_prefix('#') {
        Some(octave) => (1, octave),
        None => (0, rest.as_str()),
    };
    let octave: i32 = octave.parse().expect("an octave");
    12 * (octave + 1) + semitone + sharp
}

/// A MIDI note's frequency, in equal temperament from A4 at 440 Hz.
fn hz(note: i32) -> f64 {
    const SEMITONE: f64 = 1.059_463_094_359_295_3;
    let mut f = 440.0;
    for _ in 0..(note - 69).abs() {
        if note > 69 {
            f *= SEMITONE;
        } else {
            f /= SEMITONE;
        }
    }
    f
}

/// Adds a note to a looping buffer: what runs past its end wraps to its start.
fn add_note(out: &mut [f64], start: usize, len: usize, voice: impl FnMut(usize) -> f64) {
    let n = out.len();
    let mut voice = voice;
    for i in 0..len {
        out[(start + i) % n] += voice(i);
    }
}

/// An envelope over `len` samples: a 6 ms attack, a fall to `sustain`, and a 25 ms release.
fn note_env(i: usize, len: usize, sustain: f64) -> f64 {
    let t = i as f64 / RATE as f64;
    let left = (len - i) as f64 / RATE as f64;
    let body = sustain + (1.0 - sustain) * fall(t / 0.08);
    rise(t, 0.006) * body * (left / 0.025).min(1.0)
}

/// The dungeon loop: A minor, triangle bass, a soft square lead and sparse noise percussion.
///
/// Notes ring past the loop's end into its start, so it loops without a seam.
fn music() -> Vec<i16> {
    let bar = STEP * 16;
    let mut out = vec![0.0; bar * BARS];
    let mut rng = Rng(17);
    for (b, (line, root)) in MELODY.iter().zip(ROOTS).enumerate() {
        let start = b * bar;
        // Bass: root, root, fifth, octave, fifth, root, in sixteenth-note steps.
        let root = midi(root);
        let pattern = [
            (0, 3, 0),
            (4, 2, 0),
            (6, 2, 7),
            (8, 3, 12),
            (12, 2, 7),
            (14, 2, 0),
        ];
        for &(step, steps, interval) in &pattern {
            let (f, len) = (hz(root + interval), steps * STEP - 200);
            let mut osc = Osc::default();
            add_note(&mut out, start + step * STEP, len, |i| {
                triangle(osc.step(f)) * 0.36 * note_env(i, len, 0.7)
            });
        }
        // Lead.
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for (k, &token) in tokens.iter().enumerate() {
            if token == "-" || token == "." {
                continue;
            }
            let held = tokens[k + 1..].iter().take_while(|&&t| t == "-").count();
            let (f, len) = (hz(midi(token)), (held + 1) * 2 * STEP - 300);
            let (mut osc, mut vib, mut low) = (Osc::default(), Osc::default(), 0.0);
            add_note(&mut out, start + k * 2 * STEP, len, |i| {
                let wobble = if i > 6_000 {
                    0.006 * triangle(vib.step(5.0))
                } else {
                    0.0
                };
                low += 0.3 * (square(osc.step(f * (1.0 + wobble)), 0.25) - low);
                low * 0.2 * note_env(i, len, 0.6)
            });
        }
        // Percussion: a soft kick on the bar, quiet hats on the off beats, a snare every other
        // bar.
        // The kick starts where its triangle crosses zero, so the loop's first sample is silent.
        let mut kick = Osc(0.25);
        add_note(&mut out, start, 1_800, |i| {
            let t = i as f64 / RATE as f64;
            let env = rise(t, 0.002) * fall(i as f64 / 1_800.0);
            triangle(kick.step(110.0 - 900.0 * t)) * 0.4 * env
        });
        for step in [2, 6, 10, 14] {
            let mut low = 0.0;
            add_note(&mut out, start + step * STEP, 700, |i| {
                let n = rng.signed();
                low += 0.5 * (n - low);
                (n - low) * 0.07 * fall(i as f64 / 700.0) * rise(i as f64 / RATE as f64, 0.001)
            });
        }
        if b % 2 == 1 {
            let mut low = 0.0;
            add_note(&mut out, start + 8 * STEP, 2_400, |i| {
                low += 0.35 * (rng.signed() - low);
                low * 0.22 * fall(i as f64 / 2_400.0) * rise(i as f64 / RATE as f64, 0.002)
            });
        }
    }
    // About −9 dBFS: quiet under the effects. No fades: the loop's ends meet.
    let max = out.iter().fold(0.0f64, |m, s| m.max(s.abs()));
    out.iter()
        .map(|s| (s * 0.35 / max * 32_767.0).round() as i16)
        .collect()
}
