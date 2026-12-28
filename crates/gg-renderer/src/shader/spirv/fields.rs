//! Comparing the fields of a shader's structs with those of the Rust types it reads, which the
//! contract's check compares only by size.

use std::collections::HashMap;
use std::fmt;
use std::mem::offset_of;

use super::check::Laid;
use super::{Module, OFFSET, PHYSICAL_STORAGE_BUFFER, PUSH_CONSTANT, Type};
use crate::mesh::Push;
use crate::shader::{DataLayout, Types};

/// The most fields a warning lists of a struct.
const MOST_LISTED: usize = 8;

/// Names of fields that only fill space, as [`Field::said`] gives them.
const FILLERS: [&str; 5] = ["pad", "padding", "unused", "reserved", "spare"];

/// A field that isn't itself fields, or a whole type without any.
struct Field {
    /// Its name after those of the structs and arrays it's in, such as `lamps[2].color`. Empty for
    /// a whole type.
    path: String,
    ty: String,
    /// In bytes, from the outermost struct's start.
    at: usize,
    bytes: usize,
}

impl Field {
    /// Its own name, without those of what it's in.
    fn name(&self) -> &str {
        self.path.rsplit('.').next().unwrap_or_default()
    }

    /// What its own name says, in lowercase without underscores and the digits at its end. Empty
    /// for a whole type, and for a field of a tuple.
    fn said(&self) -> String {
        let name = self.name().to_ascii_lowercase().replace('_', "");
        (name.trim_end_matches(|c: char| c.is_ascii_digit())).to_owned()
    }

    /// Whether its name says that it only fills space, as `_pad1` and `_` do.
    fn is_filler(&self) -> bool {
        match &*self.said() {
            "" => self.name().starts_with('_'),
            said => FILLERS.contains(&said),
        }
    }

    /// Its path in the case and with the underscores that neither language's style adds, so that
    /// `base_color` is `baseColor`. `None` where a name says nothing.
    fn key(&self) -> Option<String> {
        let named = !self.said().is_empty() && !self.is_filler();
        named.then(|| self.path.to_ascii_lowercase().replace('_', ""))
    }
}

/// Its name, type and place, such as "`speed`, float at byte 20".
impl fmt::Display for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.path.is_empty() {
            write!(f, "`{}`, ", self.path)?;
        }
        write!(f, "{} at byte {}", self.ty, self.at)
    }
}

/// What's wrong with each struct through which `spirv`, which keeps to the contract for `types`,
/// reads other fields than Rust writes. A text each, for a warning, that follows the shader's name.
///
/// A field is wrong if one side has a float where the other has none, or if the other side has the
/// field of its name elsewhere. The rest draws as meant, so nothing is said of it:
///
/// - a field named otherwise at its place;
/// - an `int` for a `uint`, because their bits are the same;
/// - a `uint` for bytes or halves that Rust packs, or for a `Texture`;
/// - fields joined or split, such as a `float4` for a `Vec3` and an `f32`;
/// - fillers ([`FILLERS`]), wherever they are;
/// - a whole type of integers without fields, such as `[u32; 3]`, which is raw words.
pub(in crate::shader) fn misread(spirv: &[u8], types: &Types) -> Vec<String> {
    let Some(module) = Module::read(spirv) else {
        return Vec::new();
    };
    let vertex = (types.vertex_name, &types.vertex_layout);
    let params = (types.params_name, &types.params_layout);
    [
        (offset_of!(Push, vertices), vertex),
        (offset_of!(Push, params), params),
    ]
    .into_iter()
    .filter_map(|(at, (rust, layout))| {
        let ty = module.pushed_pointee(at as u32)?;
        module.misread_struct(ty, rust, layout)
    })
    .collect()
}

impl Module {
    /// What the push constant at byte `at` is the address of, if the shader has that one.
    fn pushed_pointee(&self, at: u32) -> Option<u32> {
        let block = (self.variables.iter()).find(|variable| variable.storage == PUSH_CONSTANT)?;
        let block = self.pointee(block.ty, PUSH_CONSTANT)?;
        let Some(Type::Struct { members }) = self.types.get(&block) else {
            return None;
        };
        let (_, &pointer) = (0..)
            .zip(members)
            .find(|&(member, _)| self.member_decoration(block, member, OFFSET) == Some(at))?;
        self.pointee(pointer, PHYSICAL_STORAGE_BUFFER)
    }

    /// What's wrong with `ty`'s fields for reading the type `rust`, laid out as `layout`, if
    /// anything is.
    fn misread_struct(&self, ty: u32, rust: &str, layout: &DataLayout) -> Option<String> {
        // Whether each word is a float: the contract has them back to back.
        let mut laid = Laid::new(false);
        self.scalars(ty, 0, None, 0, &mut laid).ok()?;
        let read_floats: Vec<bool> = laid.scalars.iter().map(|scalar| scalar.float).collect();
        let mut floats = vec![false; read_floats.len()];
        mark_floats(layout, 0, &mut floats);

        let mut fields = Vec::new();
        written_fields(layout, rust, String::new(), 0, &mut fields);
        let mut read_fields = Vec::new();
        self.read_fields(ty, String::new(), 0, &mut read_fields);
        // By name, or `None` for a name that two share.
        let mut named = HashMap::new();
        for field in &read_fields {
            if let Some(key) = field.key() {
                (named.entry(key))
                    .and_modify(|field| *field = None)
                    .or_insert(Some(field));
            }
        }

        let shader = match self.types.get(&ty) {
            Some(Type::Struct { .. }) if !self.is_matrix(ty) => self.name(ty),
            // As from a `float3*`, which has no name of its own.
            _ => self.slang_type(ty).0,
        };
        // Without its module, which the first line gives.
        let short = match rust.rsplit_once("::") {
            Some((module, name)) if !module.contains(['[', '(', '<']) => name,
            _ => rust,
        };
        let read_at = |byte: usize| {
            (read_fields.iter()).find(|read| (read.at..read.at + read.bytes).contains(&byte))
        };
        let mut wrong = Vec::new();
        for field in &fields {
            // Bytes and halves are read as the whole word they're packed in.
            let moved = (field.key())
                .and_then(|key| *named.get(&key)?)
                .filter(|read| read.at != field.at / 4 * 4);
            if let Some(moved) = moved {
                let mut line = format!(
                    "{field} of `{short}`, is {} at byte {} of `{shader}`",
                    moved.ty, moved.at
                );
                // Itself, if it's wide and moved by less.
                if let Some(there) = read_at(field.at).filter(|there| there.at != moved.at) {
                    line += &format!(", which has {there}");
                }
                wrong.push(line);
                continue;
            }
            if field.is_filler() || field.path.is_empty() && !floats.contains(&true) {
                continue;
            }
            let retyped = (field.at / 4..(field.at + field.bytes).div_ceil(4))
                .filter(|&word| floats.get(word) != read_floats.get(word))
                .find_map(|word| read_at(4 * word).filter(|there| !there.is_filler()));
            if let Some(there) = retyped {
                wrong.push(format!(
                    "{field} of `{short}`, is read as {there} of `{shader}`"
                ));
            }
        }
        if wrong.is_empty() {
            return None;
        }
        if wrong.len() > MOST_LISTED {
            let more = wrong.len() - MOST_LISTED;
            wrong.truncate(MOST_LISTED);
            wrong.push(format!("and {more} more"));
        }
        Some(format!(
            "has other fields in `{shader}` than Rust has in `{rust}`, so it draws with wrong \
             values:\n{}\nDeclare the same fields in the same order in both, `float` for `f32` and \
             `uint` for `u32` and `Texture`",
            wrong.join("\n")
        ))
    }

    /// Adds to `fields` those of `ty`, which starts at byte `at` and is named `path`. Gives its
    /// size.
    ///
    /// `ty` is of 32-bit scalars back to back, which [`scalars`](Self::scalars) found, so it's
    /// neither endless nor too deep.
    fn read_fields(&self, ty: u32, path: String, at: usize, fields: &mut Vec<Field>) -> usize {
        match self.types.get(&ty) {
            // A field that's a struct of one field, in which slangc also wraps arrays, is that
            // field, as `written_fields` has it.
            Some(Type::Struct { members })
                if members.len() == 1 && !path.is_empty() && !self.is_matrix(ty) =>
            {
                self.read_fields(members[0], path, at, fields)
            }
            Some(Type::Struct { members }) if !self.is_matrix(ty) => {
                let mut size = 0;
                for (member, &member_type) in (0..).zip(members) {
                    let path = joined(&path, &self.member_name(ty, member));
                    size += self.read_fields(member_type, path, at + size, fields);
                }
                size
            }
            Some(Type::Array { element, length }) if self.holds_fields(*element) => {
                let mut size = 0;
                for i in 0..self.constants.get(length).copied().unwrap_or_default() {
                    size += self.read_fields(*element, format!("{path}[{i}]"), at + size, fields);
                }
                size
            }
            _ => {
                let (ty, words) = self.slang_type(ty);
                let bytes = 4 * words;
                fields.push(Field {
                    path,
                    ty,
                    at,
                    bytes,
                });
                bytes
            }
        }
    }

    /// Whether `ty` is a struct of several fields, or one or an array of such.
    fn holds_fields(&self, ty: u32) -> bool {
        match self.types.get(&ty) {
            Some(Type::Struct { .. }) if self.is_matrix(ty) => false,
            Some(Type::Struct { members }) => match members[..] {
                [member] => self.holds_fields(member),
                _ => true,
            },
            Some(&Type::Array { element, .. }) => self.holds_fields(element),
            _ => false,
        }
    }

    /// The matrix type that `ty` is slangc's wrapper of, as Slang writes it.
    fn matrix(&self, ty: u32) -> Option<&str> {
        let name = self.names.get(&ty)?.strip_prefix("_MatrixStorage_")?;
        name.split('_').next()
    }

    fn is_matrix(&self, ty: u32) -> bool {
        self.matrix(ty).is_some()
    }

    /// `ty`, of 32-bit scalars, as Slang writes it, and how many of them it is.
    fn slang_type(&self, ty: u32) -> (String, usize) {
        match self.types.get(&ty) {
            Some(Type::Float { .. }) => ("float".to_owned(), 1),
            Some(Type::Int { signed: true, .. }) => ("int".to_owned(), 1),
            Some(Type::Int { .. }) => ("uint".to_owned(), 1),
            Some(&Type::Vector { component, count }) => {
                let (component, _) = self.slang_type(component);
                (format!("{component}{count}"), count as usize)
            }
            Some(&Type::Matrix { column, count }) => {
                let (_, rows) = self.slang_type(column);
                (format!("float{rows}x{count}"), rows * count as usize)
            }
            Some(Type::Array { element, length }) => {
                let length = self.constants.get(length).copied().unwrap_or_default();
                let (element, words) = self.slang_type(*element);
                (format!("{element}[{length}]"), words * length as usize)
            }
            Some(Type::Struct { members }) if members.len() == 1 => {
                let (inner, words) = self.slang_type(members[0]);
                (self.matrix(ty).map_or(inner, str::to_owned), words)
            }
            _ => (self.name(ty), 0),
        }
    }
}

/// Adds to `fields` those of a Rust type `ty`, laid out as `layout`, which starts at byte `at` and
/// is named `path`.
fn written_fields(layout: &DataLayout, ty: &str, path: String, at: usize, fields: &mut Vec<Field>) {
    fn holds_fields(layout: &DataLayout) -> bool {
        match layout {
            DataLayout::Struct([member]) => holds_fields(&member.layout),
            DataLayout::Struct(_) => true,
            DataLayout::Array(element, _) => holds_fields(element),
            DataLayout::Float | DataLayout::Bits(_) => false,
        }
    }
    match layout {
        DataLayout::Struct([member]) if !path.is_empty() => {
            written_fields(&member.layout, ty, path, at, fields);
        }
        DataLayout::Struct(members) => {
            for member in *members {
                let path = joined(&path, member.name);
                written_fields(&member.layout, member.ty, path, at + member.offset, fields);
            }
        }
        DataLayout::Array(element, count) if holds_fields(element) => {
            for i in 0..*count {
                let at = at + i * element.size();
                written_fields(element, ty, format!("{path}[{i}]"), at, fields);
            }
        }
        _ => fields.push(Field {
            path,
            ty: ty.to_owned(),
            at,
            bytes: layout.size(),
        }),
    }
}

/// Sets each word of `floats` where a type laid out as `layout`, which starts at byte `at`, has an
/// `f32`.
fn mark_floats(layout: &DataLayout, at: usize, floats: &mut [bool]) {
    match layout {
        DataLayout::Float => {
            if let Some(float) = floats.get_mut(at / 4).filter(|_| at.is_multiple_of(4)) {
                *float = true;
            }
        }
        DataLayout::Bits(_) => {}
        DataLayout::Array(element, count) => {
            for i in 0..*count {
                mark_floats(element, at + i * element.size(), floats);
            }
        }
        DataLayout::Struct(members) => {
            for member in *members {
                mark_floats(&member.layout, at + member.offset, floats);
            }
        }
    }
}

/// `name` in what `path` names, or by itself if that's a whole type.
fn joined(path: &str, name: &str) -> String {
    match path {
        "" => name.to_owned(),
        _ => format!("{path}.{name}"),
    }
}
